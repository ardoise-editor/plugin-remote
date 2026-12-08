//! The files of a machine that lets nobody in its shell (a web host, a
//! Windows server): the SFTP protocol, version 3, spoken through `ssh`.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::conn::{program, Conn, Job};
use crate::ssh::{self, Entry, Fail, Found, Known, Over, MOST_FOUND, NOT_SEARCHED};

const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const SETSTAT: u8 = 9;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const STAT: u8 = 17;
const RENAME: u8 = 18;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;
const EXTENDED: u8 = 200;

/// How `OPEN` opens.
const TO_READ: u32 = 1;
const TO_WRITE: u32 = 2;
const CREATE: u32 = 8;
const EMPTY: u32 = 16;
const ONLY_NEW: u32 = 32;

/// The bytes of a request, and how many are sent before the answers: the
/// machine is never waited for after each one.
const CHUNK: usize = 32 * 1024;
const AHEAD: usize = 32;

/// Renames over a file, in one go (an extension of OpenSSH).
const POSIX_RENAME: &str = "posix-rename@openssh.com";

/// What is known of a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Attrs {
    size: u64,
    owner: Option<(u32, u32)>,
    mode: u32,
    date: u64,
}

impl Attrs {
    fn entry(&self, name: &str) -> Entry {
        Entry::new(name, self.mode, self.size, self.date)
    }
}

fn garbled() -> Fail {
    Fail::Said("sftp: the server does not speak it".into())
}

/// Reads the parts of an answer.
struct Parts<'a>(&'a [u8]);

impl<'a> Parts<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Fail> {
        if self.0.len() < n {
            return Err(garbled());
        }
        let (first, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(first)
    }

    fn number(&mut self) -> Result<u32, Fail> {
        let bytes = self.take(4)?.try_into().map_err(|_| garbled())?;
        Ok(u32::from_be_bytes(bytes))
    }

    fn bytes(&mut self) -> Result<&'a [u8], Fail> {
        let len = self.number()? as usize;
        self.take(len)
    }

    fn text(&mut self) -> Result<String, Fail> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }

    fn attrs(&mut self) -> Result<Attrs, Fail> {
        let flags = self.number()?;
        let mut attrs = Attrs::default();
        if flags & 1 != 0 {
            attrs.size = (self.number()? as u64) << 32 | self.number()? as u64;
        }
        if flags & 2 != 0 {
            attrs.owner = Some((self.number()?, self.number()?));
        }
        if flags & 4 != 0 {
            attrs.mode = self.number()?;
        }
        if flags & 8 != 0 {
            self.number()?;
            attrs.date = self.number()? as u64;
        }
        if flags & 0x8000_0000 != 0 {
            for _ in 0..self.number()? {
                self.bytes()?;
                self.bytes()?;
            }
        }
        Ok(attrs)
    }
}

/// Writes the parts of a request.
#[derive(Default)]
struct Request(Vec<u8>);

impl Request {
    fn number(mut self, n: u32) -> Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }

    fn long(mut self, n: u64) -> Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }

    fn bytes(mut self, bytes: &[u8]) -> Self {
        self = self.number(bytes.len() as u32);
        self.0.extend_from_slice(bytes);
        self
    }

    fn text(self, text: &str) -> Self {
        self.bytes(text.as_bytes())
    }
}

/// A session: it ends with it.
pub struct Sftp<'a> {
    job: &'a Job,
    _child: Child,
    to: ChildStdin,
    from: ChildStdout,
    next: u32,
    posix_rename: bool,
    home: String,
}

impl<'a> Sftp<'a> {
    pub async fn open(conn: &Conn, job: &'a Job) -> Result<Sftp<'a>, Fail> {
        let said = |e: std::io::Error| Fail::Said(format!("ssh: {e}"));
        let mut child = tokio::process::Command::new(program())
            .args(conn.args())
            .arg("-s")
            .args(conn.machine.args())
            .arg("sftp")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(said)?;
        let (Some(to), Some(from)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(garbled());
        };
        let mut sftp = Sftp {
            job,
            _child: child,
            to,
            from,
            next: 0,
            posix_rename: false,
            home: String::new(),
        };
        sftp.send(INIT, &Request::default().number(3).0).await?;
        let (kind, answer) = sftp.receive().await?;
        if kind != VERSION {
            return Err(garbled());
        }
        let mut parts = Parts(&answer);
        parts.number()?;
        while !parts.0.is_empty() {
            let name = parts.text()?;
            parts.bytes()?;
            sftp.posix_rename |= name == POSIX_RENAME;
        }
        sftp.home = sftp.real_path(".").await?;
        Ok(sftp)
    }

    /// Waits for `work`, not for ever, and as long as it is wanted.
    async fn wait<T>(
        job: &Job,
        work: impl std::future::Future<Output = std::io::Result<T>>,
    ) -> Result<T, Fail> {
        let most = Duration::from_secs(crate::settings::value(2));
        tokio::select! {
            done = tokio::time::timeout(most, work) => match done {
                Ok(done) => done.map_err(|e| Fail::Said(format!("sftp: {e}"))),
                Err(_) => Err(Fail::Timeout),
            },
            () = job.until_stopped() => Err(Fail::Stopped),
        }
    }

    async fn send(&mut self, kind: u8, body: &[u8]) -> Result<(), Fail> {
        let mut packet = Vec::with_capacity(body.len() + 5);
        packet.extend_from_slice(&(body.len() as u32 + 1).to_be_bytes());
        packet.push(kind);
        packet.extend_from_slice(body);
        Self::wait(self.job, async {
            self.to.write_all(&packet).await?;
            self.to.flush().await
        })
        .await
    }

    async fn receive(&mut self) -> Result<(u8, Vec<u8>), Fail> {
        Self::wait(self.job, async {
            let len = self.from.read_u32().await? as usize;
            // What is not the protocol (a greeting) reads as a huge length.
            if len == 0 || len > 1 << 20 {
                return Err(std::io::Error::other("the server does not speak it"));
            }
            let mut packet = vec![0; len];
            self.from.read_exact(&mut packet).await?;
            let body = packet.split_off(1);
            Ok((packet[0], body))
        })
        .await
    }

    /// Sends a request and returns its number.
    async fn ask(&mut self, kind: u8, request: Request) -> Result<u32, Fail> {
        self.next = self.next.wrapping_add(1);
        let mut body = self.next.to_be_bytes().to_vec();
        body.extend_from_slice(&request.0);
        self.send(kind, &body).await?;
        Ok(self.next)
    }

    /// The next answer: the number of its request, its kind, its parts.
    async fn answer(&mut self) -> Result<(u32, u8, Vec<u8>), Fail> {
        let (kind, mut body) = self.receive().await?;
        if body.len() < 4 {
            return Err(garbled());
        }
        let rest = body.split_off(4);
        Ok((Parts(&body).number()?, kind, rest))
    }

    /// A request and its answer, of the kind expected.
    async fn call(&mut self, kind: u8, request: Request, wanted: u8) -> Result<Vec<u8>, Fail> {
        let id = self.ask(kind, request).await?;
        let (of, kind, body) = self.answer().await?;
        if of != id {
            return Err(garbled());
        }
        if kind == STATUS {
            status(&body)?;
        }
        if kind == wanted {
            Ok(body)
        } else {
            Err(garbled())
        }
    }

    /// A request that is done or not.
    async fn done(&mut self, kind: u8, request: Request) -> Result<(), Fail> {
        self.call(kind, request, STATUS).await.map(|_| ())
    }

    async fn handle(&mut self, kind: u8, request: Request) -> Result<Vec<u8>, Fail> {
        let body = self.call(kind, request, HANDLE).await?;
        Ok(Parts(&body).bytes()?.to_vec())
    }

    async fn open_file(
        &mut self,
        path: &str,
        how: u32,
        mode: Option<u32>,
    ) -> Result<Vec<u8>, Fail> {
        let mut request = Request::default().text(path).number(how);
        request = match mode {
            Some(mode) => request.number(4).number(mode),
            None => request.number(0),
        };
        self.handle(OPEN, request).await
    }

    async fn close(&mut self, handle: &[u8]) -> Result<(), Fail> {
        self.done(CLOSE, Request::default().bytes(handle)).await
    }

    async fn real_path(&mut self, path: &str) -> Result<String, Fail> {
        let body = self
            .call(REALPATH, Request::default().text(path), NAME)
            .await?;
        let mut parts = Parts(&body);
        parts.number()?;
        parts.text()
    }

    async fn stat(&mut self, kind: u8, path: &str) -> Result<Attrs, Fail> {
        let body = self
            .call(kind, Request::default().text(path), ATTRS)
            .await?;
        Parts(&body).attrs()
    }

    /// `path` from `/`, `~` being the home folder.
    fn whole(&self, path: &str) -> String {
        let path = match path.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.trim_start_matches('/'),
            _ if path.starts_with('/') => return path.to_string(),
            _ => path,
        };
        if path.is_empty() || path == "." {
            self.home.clone()
        } else {
            ssh::join(&self.home, path)
        }
    }

    /// The same, its folder as the machine spells it.
    async fn spelled(&mut self, path: &str) -> Result<String, Fail> {
        let whole = self.whole(path);
        let name = whole.rsplit('/').next().unwrap_or_default();
        let folder = self.real_path(&ssh::parent(&whole)).await?;
        Ok(ssh::join(&folder, name))
    }

    pub async fn list(&mut self, dir: &str) -> Result<(String, Vec<Entry>), Fail> {
        let dir = self.whole(dir);
        let dir = self.real_path(&dir).await?;
        let handle = self.handle(OPENDIR, Request::default().text(&dir)).await?;
        let mut entries = Vec::new();
        loop {
            let request = Request::default().bytes(&handle);
            let body = match self.call(READDIR, request, NAME).await {
                Ok(body) => body,
                Err(Fail::Said(said)) if said == END => break,
                Err(e) => return Err(e),
            };
            let mut parts = Parts(&body);
            for _ in 0..parts.number()? {
                let name = parts.text()?;
                parts.bytes()?;
                let attrs = parts.attrs()?;
                if name != "." && name != ".." {
                    entries.push(attrs.entry(&name));
                }
            }
        }
        self.close(&handle).await?;
        // Where the links lead.
        for entry in entries.iter_mut().filter(|e| e.is_link) {
            if let Ok(attrs) = self.stat(STAT, &ssh::join(&dir, &entry.name)).await {
                entry.is_dir = attrs.entry("").is_dir;
            }
        }
        ssh::sort(&mut entries);
        Ok((dir, entries))
    }

    /// What a path is, if it is a file.
    async fn file(&mut self, path: &str) -> Result<Attrs, Fail> {
        let attrs = self.stat(STAT, path).await?;
        match attrs.mode & 0o170_000 {
            0o040_000 => Err(Fail::Folder),
            0o100_000 | 0 => Ok(attrs),
            _ => Err(Fail::NotAFile),
        }
    }

    pub async fn read(
        &mut self,
        path: &str,
        limit: usize,
    ) -> Result<(String, Vec<u8>, Known), Fail> {
        let whole = self.whole(path);
        let attrs = self.file(&whole).await?;
        if attrs.size > limit as u64 {
            return Err(Fail::TooLarge);
        }
        let mut bytes = Vec::new();
        self.fetch(&whole, |chunk| {
            bytes.extend_from_slice(chunk);
            if bytes.len() > limit {
                return Err(Fail::TooLarge);
            }
            Ok(())
        })
        .await?;
        let known = Known {
            sum: Some(ssh::sum(&bytes)),
            date: Some(attrs.date),
        };
        Ok((self.spelled(&whole).await?, bytes, known))
    }

    pub async fn fetch(
        &mut self,
        path: &str,
        mut take: impl FnMut(&[u8]) -> Result<(), Fail>,
    ) -> Result<(), Fail> {
        let path = self.whole(path);
        self.file(&path).await?;
        let handle = self.open_file(&path, TO_READ, None).await?;
        // The requests under way: what each asked for.
        let mut asked: HashMap<u32, (u64, usize)> = HashMap::new();
        // What came before what precedes it.
        let mut early: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        let (mut next, mut given, mut end) = (0u64, 0u64, u64::MAX);
        loop {
            while asked.len() < AHEAD && next < end {
                let id = self.ask(READ, part(&handle, next, CHUNK)).await?;
                asked.insert(id, (next, CHUNK));
                next += CHUNK as u64;
            }
            if asked.is_empty() {
                break;
            }
            let (id, kind, body) = self.answer().await?;
            let (at, wanted) = asked.remove(&id).ok_or_else(garbled)?;
            if kind == DATA {
                let data = Parts(&body).bytes()?;
                if data.is_empty() || data.len() > wanted {
                    return Err(garbled());
                }
                self.job.moved(data.len());
                early.insert(at, data.to_vec());
                // A short answer: the rest is asked again.
                if data.len() < wanted {
                    let (at, left) = (at + data.len() as u64, wanted - data.len());
                    let id = self.ask(READ, part(&handle, at, left)).await?;
                    asked.insert(id, (at, left));
                }
            } else {
                match status(&body) {
                    Err(Fail::Said(said)) if said == END => end = end.min(at),
                    Err(e) => return Err(e),
                    Ok(()) => return Err(garbled()),
                }
            }
            while let Some(data) = early.remove(&given) {
                take(&data)?;
                given += data.len() as u64;
            }
        }
        self.close(&handle).await
    }

    /// Writes all the bytes of `from` to an open file, and says how many.
    async fn fill(&mut self, handle: &[u8], from: &mut dyn Read) -> Result<u64, Fail> {
        let said = |e: std::io::Error| Fail::Said(e.to_string());
        let (mut at, mut ahead, mut over) = (0u64, 0, false);
        let mut chunk = vec![0; CHUNK];
        loop {
            while ahead < AHEAD && !over {
                let n = from.read(&mut chunk).map_err(said)?;
                over = n == 0;
                if !over {
                    let request = Request::default().bytes(handle).long(at);
                    self.ask(WRITE, request.bytes(&chunk[..n])).await?;
                    self.job.moved(n);
                    at += n as u64;
                    ahead += 1;
                }
            }
            if ahead == 0 {
                return Ok(at);
            }
            let (_, kind, body) = self.answer().await?;
            if kind != STATUS {
                return Err(garbled());
            }
            status(&body)?;
            ahead -= 1;
        }
    }

    /// As [`ssh::write`]: all the bytes go to a file beside first, private;
    /// it then takes the place of the file where that changes nothing else
    /// (same owner, same rights), else the file is written in place.
    pub async fn write(
        &mut self,
        path: &str,
        (from, len): (&mut (dyn Read + Send), u64),
        over: &Over,
    ) -> Result<Option<u64>, Fail> {
        let path = self.whole(path);
        // Where the links lead: they stay.
        let there = match self.file(&path).await {
            Ok(attrs) => Some(attrs),
            Err(Fail::Missing) => None,
            Err(e) => return Err(e),
        };
        let path = match there {
            Some(_) => self.real_path(&path).await?,
            None => path,
        };
        match (over, there) {
            (Over::Nothing, Some(_)) => return Err(Fail::Exists),
            (Over::This(_), None) => return Err(Fail::Changed),
            _ => {}
        }
        let beside = format!("{path}.{}", crate::machines::new_id());
        let how = TO_WRITE | CREATE | ONLY_NEW;
        let handle = match self.open_file(&beside, how, Some(0o600)).await {
            Ok(handle) => handle,
            // A folder closed to writing, with a file that is not.
            Err(Fail::Denied) if there.is_some() => {
                if let Over::This(known) = over {
                    self.same(&path, known).await?;
                }
                self.in_place(&path, from).await?;
                return Ok(Some(self.stat(STAT, &path).await?.date));
            }
            Err(e) => return Err(e),
        };
        let written = self.place(&path, &beside, &handle, (from, len), there, over);
        let written = written.await;
        if written.is_err() && !self.job.stopped() {
            let _ = self.done(REMOVE, Request::default().text(&beside)).await;
        }
        written?;
        Ok(Some(self.stat(STAT, &path).await?.date))
    }

    async fn place(
        &mut self,
        path: &str,
        beside: &str,
        handle: &[u8],
        (from, len): (&mut (dyn Read + Send), u64),
        there: Option<Attrs>,
        over: &Over,
    ) -> Result<(), Fail> {
        let sent = self.fill(handle, from).await?;
        self.close(handle).await?;
        if sent != len {
            return Err(Fail::Cut);
        }
        if let Over::This(known) = over {
            self.same(path, known).await?;
        }
        let names = |r: Request| r.text(beside).text(path);
        let Some(there) = there else {
            let rights = Request::default().text(beside).number(4).number(0o644);
            let _ = self.done(SETSTAT, rights).await;
            return self.done(RENAME, names(Request::default())).await;
        };
        let mine = self.stat(LSTAT, beside).await?;
        if self.posix_rename && mine.owner == there.owner {
            let rights = there.mode & 0o7777;
            let rights = Request::default().text(beside).number(4).number(rights);
            self.done(SETSTAT, rights).await?;
            let request = names(Request::default().text(POSIX_RENAME));
            return self.done(EXTENDED, request).await;
        }
        // Another's file: written in place, from what arrived whole.
        let mut whole = Vec::new();
        self.fetch(beside, |chunk| {
            whole.extend_from_slice(chunk);
            Ok(())
        })
        .await?;
        self.in_place(path, &mut whole.as_slice()).await?;
        self.done(REMOVE, Request::default().text(beside)).await
    }

    async fn in_place(&mut self, path: &str, from: &mut dyn Read) -> Result<(), Fail> {
        let handle = self.open_file(path, TO_WRITE | EMPTY, None).await?;
        self.fill(&handle, from).await.map_err(|e| match e {
            Fail::Stopped => Fail::Stopped,
            _ => Fail::Partial,
        })?;
        self.close(&handle).await
    }

    /// Whether the file is what it was.
    async fn same(&mut self, path: &str, known: &Known) -> Result<(), Fail> {
        let now = self.file(path).await.map_err(|e| match e {
            Fail::Missing => Fail::Changed,
            e => e,
        })?;
        let same = match &known.sum {
            Some(sum) => {
                let size = sum.split(' ').nth(1).and_then(|n| n.parse().ok());
                size == Some(now.size) && {
                    let mut bytes = Vec::new();
                    self.fetch(path, |chunk| {
                        bytes.extend_from_slice(chunk);
                        Ok(())
                    })
                    .await?;
                    ssh::sum(&bytes) == *sum
                }
            }
            None => known.date.is_none_or(|date| date == now.date),
        };
        same.then_some(()).ok_or(Fail::Changed)
    }

    /// Whether nothing is at a path.
    async fn free(&mut self, path: &str) -> Result<(), Fail> {
        match self.stat(LSTAT, path).await {
            Ok(_) => Err(Fail::Exists),
            Err(Fail::Missing) => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub async fn make_folder(&mut self, path: &str) -> Result<(), Fail> {
        let path = self.whole(path);
        self.free(&path).await?;
        self.done(MKDIR, Request::default().text(&path).number(0))
            .await
    }

    pub async fn rename(&mut self, from: &str, to: &str) -> Result<(), Fail> {
        let (from, to) = (self.whole(from), self.whole(to));
        self.free(&to).await?;
        self.done(RENAME, Request::default().text(&from).text(&to))
            .await
    }

    pub async fn remove(&mut self, path: &str) -> Result<(), Fail> {
        let path = self.whole(path);
        // The folders, each after the one it is in: they go last first.
        let mut folders = Vec::new();
        let mut left = vec![path];
        while let Some(path) = left.pop() {
            if !self.stat(LSTAT, &path).await?.entry("").is_dir {
                self.done(REMOVE, Request::default().text(&path)).await?;
                continue;
            }
            for entry in self.list(&path).await?.1 {
                left.push(ssh::join(&path, &entry.name));
            }
            folders.push(path);
        }
        for folder in folders.iter().rev() {
            self.done(RMDIR, Request::default().text(folder)).await?;
        }
        Ok(())
    }

    /// As [`ssh::find`], folder by folder.
    pub async fn find(&mut self, dir: &str, text: &str) -> Result<Vec<Found>, Fail> {
        let pattern = ssh::pattern(text).to_lowercase();
        let (top, _) = self.list(dir).await?;
        let mut found = Vec::new();
        let mut left = std::collections::VecDeque::from([String::new()]);
        while let Some(folder) = left.pop_front() {
            // A folder that is closed is passed over.
            let Ok((_, entries)) = self.list(&ssh::join(&top, &folder)).await else {
                if self.job.stopped() {
                    return Err(Fail::Stopped);
                }
                continue;
            };
            for entry in entries {
                let path = match folder.as_str() {
                    "" => entry.name.clone(),
                    _ => ssh::join(&folder, &entry.name),
                };
                if named(pattern.as_bytes(), entry.name.to_lowercase().as_bytes()) {
                    found.push(Found {
                        path: path.clone(),
                        is_dir: entry.is_dir,
                        line: None,
                    });
                    if found.len() == MOST_FOUND {
                        return Ok(found);
                    }
                }
                if entry.is_dir && !entry.is_link && !NOT_SEARCHED.contains(&entry.name.as_str()) {
                    left.push_back(path);
                }
            }
        }
        Ok(found)
    }
}

fn part(handle: &[u8], at: u64, len: usize) -> Request {
    Request::default().bytes(handle).long(at).number(len as u32)
}

/// Whether a name is what a pattern of `find` says: `*`, `?`, and `\` before
/// what stands for itself.
fn named(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern, name) {
        ([], []) => true,
        ([b'*', rest @ ..], _) => {
            named(rest, name) || (!name.is_empty() && named(pattern, &name[1..]))
        }
        ([b'?', rest @ ..], [_, name @ ..]) => named(rest, name),
        ([b'\\', c, rest @ ..], [n, name @ ..]) | ([c, rest @ ..], [n, name @ ..]) if c == n => {
            named(rest, name)
        }
        _ => false,
    }
}

/// What the end of a file or of a folder is said as.
const END: &str = "sftp: end";

fn status(body: &[u8]) -> Result<(), Fail> {
    let mut parts = Parts(body);
    let code = parts.number()?;
    let said = parts.text().unwrap_or_default();
    match code {
        0 => Ok(()),
        1 => Err(Fail::Said(END.into())),
        2 => Err(Fail::Missing),
        3 => Err(Fail::Denied),
        _ => Err(Fail::Said(format!("sftp: {said}"))),
    }
}
