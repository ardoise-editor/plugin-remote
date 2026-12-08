//! The files of a machine, through its shell: short scripts for `sh`, which
//! any machine has. (Those that let nobody in their shell: [`crate::sftp`].)

use std::cell::Cell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::conn::{program, Conn, Job};

/// A file on a machine: `host` is the key of the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub host: String,
    pub path: String,
}

/// An entry of a remote folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: Option<u64>,
    /// When it was last changed, in seconds.
    pub date: Option<u64>,
}

impl Entry {
    /// From the mode of the system (`st_mode`).
    pub fn new(name: &str, mode: u32, size: u64, date: u64) -> Entry {
        Entry {
            name: name.to_string(),
            is_dir: mode & 0o170_000 == 0o040_000,
            is_link: mode & 0o170_000 == 0o120_000,
            size: Some(size),
            date: Some(date),
        }
    }
}

/// Something found by a search: a path from the folder searched, with the
/// line and its text when it is in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: String,
    pub is_dir: bool,
    pub line: Option<(usize, String)>,
}

/// The most a search finds.
pub const MOST_FOUND: usize = 500;
/// The folders a search does not go in.
pub const NOT_SEARCHED: [&str; 2] = [".git", "node_modules"];

/// What the file was on the machine when it was last the same here: how its
/// bytes add up (as `cksum` says it), and its date where there is no `cksum`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    pub sum: Option<String>,
    pub date: Option<u64>,
}

/// What a file is written over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Over {
    Anything,
    /// Nothing: there must be no such file.
    Nothing,
    /// The file that was read.
    This(Known),
}

/// Why something was not done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// The path is a folder.
    Folder,
    /// The path is no file that can be copied (a device, a socket).
    NotAFile,
    Missing,
    TooLarge,
    /// The file is not the one that was read.
    Changed,
    /// Not all the bytes arrived: the file was left as it was.
    Cut,
    /// The file was opened, and not written to its end.
    Partial,
    Exists,
    Denied,
    Timeout,
    BadHost,
    /// The machine wanted none of the keys and passwords.
    Refused,
    /// The user did not say yes to a machine that is not known.
    NotTrusted,
    /// The machine is not the one that was known.
    HostChanged,
    /// The user gave it up.
    Stopped,
    /// It cannot be done on a machine without a shell.
    NoShell,
    /// What `ssh` or the machine said.
    Said(String),
}

impl Fail {
    /// The words the remote scripts say it with.
    const WORDS: [(&'static str, Fail); 9] = [
        ("ardoise-folder", Fail::Folder),
        ("ardoise-not-a-file", Fail::NotAFile),
        ("ardoise-missing", Fail::Missing),
        ("ardoise-too-large", Fail::TooLarge),
        ("ardoise-changed", Fail::Changed),
        ("ardoise-cut", Fail::Cut),
        ("ardoise-partial", Fail::Partial),
        ("ardoise-exists", Fail::Exists),
        ("ardoise-denied", Fail::Denied),
    ];

    fn read(said: &str) -> Fail {
        let said = said.trim();
        let last = said.lines().last().unwrap_or_default();
        Fail::WORDS
            .into_iter()
            .find(|(word, _)| *word == last)
            .map_or_else(|| Fail::Said(said.to_string()), |(_, fail)| fail)
    }

    /// Why `ssh` did not connect, from what it said.
    pub fn of_ssh(said: &str) -> Fail {
        if said.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
            Fail::HostChanged
        } else if said.contains("Host key verification failed") {
            Fail::NotTrusted
        } else if said.contains("Permission denied (") || said.contains("Too many authentication") {
            Fail::Refused
        } else {
            Fail::Said(said.trim().to_string())
        }
    }

    pub fn text(&self) -> String {
        let key = match self {
            Fail::Said(said) => return said.clone(),
            Fail::Folder => "is_folder",
            Fail::NotAFile => "not_a_file",
            Fail::Missing => "missing",
            Fail::TooLarge => "too_large",
            Fail::Changed => "changed",
            Fail::Cut => "cut",
            Fail::Partial => "partial",
            Fail::Timeout => "timeout",
            Fail::BadHost => "bad_host",
            Fail::Exists => "exists",
            Fail::Denied => "denied",
            Fail::Refused => "refused",
            Fail::NotTrusted => "not_trusted",
            Fail::HostChanged => "host_changed",
            Fail::Stopped => "stopped",
            Fail::NoShell => "no_shell",
        };
        crate::text::t(key).to_string()
    }
}

/// Whether `host` can be given to `ssh` without being taken for an option.
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && !host.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A machine and the path after it: `host`, `user@host:path`, `host:2222`,
/// `host:2222/path`, `[::1]:path`, `ssh://user@host:port/path`. The machine
/// comes back as `ssh` takes it.
pub fn split(spec: &str) -> Option<(String, Option<String>)> {
    let spec = spec.trim();
    let (url, rest) = match spec.strip_prefix("ssh://") {
        Some(rest) => (true, rest),
        None => (false, spec),
    };
    // The colons between brackets are those of an IPv6 address.
    let name_end = match (rest.find('['), rest.find(']')) {
        (Some(open), Some(close)) if open < close && !rest[..open].contains([':', '/']) => {
            close + 1
        }
        _ => rest.find([':', '/']).unwrap_or(rest.len()),
    };
    let (name, mut after) = rest.split_at(name_end);
    let bare = name.rsplit('@').next().unwrap_or(name);
    if bare.is_empty() {
        return None;
    }
    let mut port = None;
    if let Some(text) = after.strip_prefix(':') {
        let digits = text.find(|c: char| !c.is_ascii_digit());
        let end = digits.unwrap_or(text.len());
        if end > 0 && text[end..].chars().next().is_none_or(|c| c == '/') {
            port = Some(text[..end].parse::<u16>().ok().filter(|p| *p > 0)?);
            after = &text[end..];
        } else if url {
            return None;
        } else {
            after = text;
        }
    } else if !url && !after.is_empty() {
        // `host/path` is no machine.
        return None;
    }
    let path = match after {
        "" => None,
        // From the home folder, as Git writes it.
        home if home == "/~" || home.starts_with("/~/") => Some(home[1..].to_string()),
        path => Some(path.to_string()),
    };
    let host = match port {
        Some(port) => format!("ssh://{name}:{port}"),
        // ssh takes the brackets in an address of this form only.
        None if bare.starts_with('[') => format!("ssh://{name}"),
        None => name.to_string(),
    };
    valid_host(&host).then_some((host, path))
}

/// A word for a shell: between quotes, the quotes inside escaped.
pub fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The folder above a path, `/` at the top.
pub fn parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

/// `dir` and `name` joined with one slash.
pub fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// Where the copy of a remote file is kept.
pub fn local_copy(base: &Path, file: &RemoteFile) -> PathBuf {
    let mut path = base.join(file.host.replace(['/', '\\', ':'], "_"));
    for part in file.path.split('/').filter(|p| !p.is_empty() && *p != "..") {
        path.push(part);
    }
    path
}

/// What `cksum` prints for these bytes: their CRC and their number.
pub fn sum(bytes: &[u8]) -> String {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = (i as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                c = (c << 1) ^ if c >> 31 == 1 { 0x04c1_1db7 } else { 0 };
                bit += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    let step = |crc: u32, byte: u8| (crc << 8) ^ TABLE[((crc >> 24) as u8 ^ byte) as usize];
    let mut crc = bytes.iter().fold(0, |crc, b| step(crc, *b));
    let mut len = bytes.len();
    while len > 0 {
        crc = step(crc, len as u8);
        len >>= 8;
    }
    format!("{} {}", !crc, bytes.len())
}

/// `script`, for `sh`, as a command that any shell of the machine (bash,
/// fish, tcsh…) hands to it whole: what one of them may read its own way is
/// written as an octal code.
fn for_any_shell(script: &str) -> String {
    let mut safe = String::with_capacity(script.len() * 2);
    for b in script.bytes() {
        if b.is_ascii_alphanumeric() || b" /._-=:;,+@".contains(&b) {
            safe.push(b as char);
        } else {
            safe.push_str(&format!("\\{b:03o}"));
        }
    }
    format!("exec sh -c 'eval \"$(printf \"{safe}\")\"'")
}

/// A line nothing else prints: what the machine says before it (a greeting
/// in `.bashrc`) is not an answer.
fn mark() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("ardoise-{now:x}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// What follows the line `mark`.
fn after_mark<'a>(bytes: &'a [u8], mark: &str) -> Option<&'a [u8]> {
    let line = format!("{mark}\n");
    let at = bytes
        .windows(line.len())
        .position(|w| w == line.as_bytes())?;
    Some(&bytes[at + line.len()..])
}

/// The command that runs `script` through a connection.
fn command(conn: &Conn, script: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program());
    command
        .args(conn.args())
        .args(conn.machine.args())
        .arg(for_any_shell(script));
    command
}

/// Waits until nothing moved for as long as the settings say.
pub async fn idle(moved: &Cell<Instant>) {
    let most = Duration::from_secs(crate::settings::value(2));
    loop {
        let left = most.saturating_sub(moved.get().elapsed());
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left).await;
    }
}

/// What a script takes and how long it may be silent.
enum Input<'a> {
    None,
    /// The same, for what may search long before it says anything.
    Patient,
    Bytes(&'a mut (dyn Read + Send)),
}

/// Runs `script` on the machine; `take` is given what it prints.
async fn run(
    conn: &Conn,
    job: &Job,
    script: &str,
    input: Input<'_>,
    mut take: impl FnMut(&[u8]) -> Result<(), Fail>,
) -> Result<(), Fail> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    /// What a machine may print before the answer.
    const GREETING: usize = 64 * 1024;
    let mark = mark();
    let script = format!("echo {mark}; echo {mark} >&2; {script}");
    let said = |e: std::io::Error| Fail::Said(format!("ssh: {e}"));
    let patient = matches!(input, Input::Patient);
    let bytes = match input {
        Input::Bytes(bytes) => Some(bytes),
        _ => None,
    };
    let mut child = command(conn, &script)
        .stdin(if bytes.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(said)?;
    let nothing = || Fail::Said("ssh: no output".into());
    let mut stdout = child.stdout.take().ok_or_else(nothing)?;
    let mut stderr = child.stderr.take().ok_or_else(nothing)?;
    let mut stdin = child.stdin.take();
    let moved = Cell::new(Instant::now());
    let went = |n: usize| {
        moved.set(Instant::now());
        job.moved(n);
    };
    let write_in = async {
        let mut sent = Ok(());
        if let (Some(bytes), Some(stdin)) = (bytes, stdin.as_mut()) {
            let mut chunk = vec![0; 64 * 1024];
            loop {
                let n = bytes.read(&mut chunk).map_err(said)?;
                if n == 0 {
                    break;
                }
                sent = stdin.write_all(&chunk[..n]).await;
                if sent.is_err() {
                    break;
                }
                went(n);
            }
        }
        drop(stdin.take());
        // The script may have ended first: what it said tells more.
        Ok(sent)
    };
    let read_out = async {
        let mut before = Some(Vec::new());
        let mut chunk = vec![0; 64 * 1024];
        loop {
            let n = stdout.read(&mut chunk).await.map_err(said)?;
            if n == 0 {
                return Ok(before.is_none());
            }
            went(n);
            let Some(greeting) = &mut before else {
                take(&chunk[..n])?;
                continue;
            };
            greeting.extend_from_slice(&chunk[..n]);
            if let Some(rest) = after_mark(greeting, &mark) {
                take(rest)?;
                before = None;
            } else if greeting.len() > GREETING {
                return Err(nothing());
            }
        }
    };
    let read_err = async {
        let mut err = Vec::new();
        stderr.read_to_end(&mut err).await.map_err(said)?;
        Ok(err)
    };
    let (sent, answered, err) = tokio::select! {
        done = async { tokio::try_join!(write_in, read_out, read_err) } => done?,
        () = idle(&moved), if !patient => return Err(Fail::Timeout),
        () = job.until_stopped() => return Err(Fail::Stopped),
    };
    let status = child.wait().await.map_err(said)?;
    if !status.success() {
        let words = after_mark(&err, &mark).unwrap_or(&err);
        return Err(match Fail::read(&String::from_utf8_lossy(words)) {
            Fail::Said(s) if s.is_empty() => Fail::Said(format!("ssh: {status}")),
            fail => fail,
        });
    }
    sent.map_err(said)?;
    answered.then_some(()).ok_or_else(nothing)
}

/// What `script` prints, `limit` bytes at most.
async fn output(
    conn: &Conn,
    job: &Job,
    script: &str,
    input: Input<'_>,
    limit: usize,
) -> Result<Vec<u8>, Fail> {
    let mut out = Vec::new();
    run(conn, job, script, input, |bytes| {
        out.extend_from_slice(bytes);
        if out.len() > limit {
            return Err(Fail::TooLarge);
        }
        Ok(())
    })
    .await?;
    Ok(out)
}

/// Whether the machine lets the user in its shell.
pub async fn has_shell(conn: &Conn, job: &Job) -> Result<(), Fail> {
    output(conn, job, "true", Input::None, 64).await.map(|_| ())
}

/// The shell code that puts a path in `$p`, `~` being the home folder.
fn set_path(path: &str) -> String {
    match path.strip_prefix('~') {
        Some("") => "p=$HOME; ".to_string(),
        Some(rest) if rest.starts_with('/') => format!("p=$HOME{}; ", quote(rest)),
        _ => format!("p={}; case $p in /*) ;; *) p=$PWD/$p;; esac; ", quote(path)),
    }
}

/// Folders first, then by name.
pub fn sort(entries: &mut [Entry]) {
    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
}

/// The folder (as the machine spells it: `.` becomes the full path) and its
/// entries.
pub async fn list(conn: &Conn, job: &Job, dir: &str) -> Result<(String, Vec<Entry>), Fail> {
    // `s mode size date name`, the mode in hexadecimal or in octal as `stat`
    // gives it here; `l name` where there is no `stat`; `d name` for the
    // links to folders.
    let script = format!(
        "{}cd -- \"$p\" || exit 1; if [ ! -r . ]; then echo ardoise-denied >&2; exit 1; fi; pwd; \
         all() {{ find . ! -name . -prune -exec \"$@\" {{}} + 2>/dev/null; }}; \
         if stat -c %f . >/dev/null 2>&1; then all stat -c 'x %f %s %Y %n'; \
         elif stat -f %p . >/dev/null 2>&1; then all stat -f 'o %p %z %m %N'; \
         else ls -1Ap | sed 's/^/l /'; fi; \
         find . ! -name . -prune -type l -exec sh -c 'for f; do if [ -d \"$f\" ]; then printf \"d %s\\n\" \"$f\"; fi; done' sh {{}} + 2>/dev/null; true",
        set_path(dir)
    );
    let out = output(conn, job, &script, Input::None, 64 << 20).await?;
    let text = String::from_utf8_lossy(&out).into_owned();
    let (resolved, rest) = text.split_once('\n').unwrap_or((&text, ""));
    Ok((resolved.to_string(), entries(rest)))
}

fn entries(text: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut folders = std::collections::HashSet::new();
    let own = |name: &str| name.strip_prefix("./").unwrap_or(name).to_string();
    for line in text.lines() {
        let Some((what, rest)) = line.split_once(' ') else {
            continue;
        };
        let radix = match what {
            "x" => 16,
            "o" => 8,
            "d" => {
                folders.insert(own(rest));
                continue;
            }
            "l" => {
                entries.push(Entry {
                    name: rest.trim_end_matches('/').to_string(),
                    is_dir: rest.ends_with('/'),
                    is_link: false,
                    size: None,
                    date: None,
                });
                continue;
            }
            // The rest of a name on two lines.
            _ => continue,
        };
        let mut parts = rest.splitn(4, ' ');
        let mode = parts
            .next()
            .and_then(|m| u32::from_str_radix(m, radix).ok());
        let size = parts.next().and_then(|n| n.parse().ok());
        let date = parts.next().and_then(|n| n.parse().ok());
        if let (Some(mode), Some(size), Some(date), Some(name)) = (mode, size, date, parts.next()) {
            entries.push(Entry::new(&own(name), mode, size, date));
        }
    }
    for entry in &mut entries {
        entry.is_dir |= folders.contains(&entry.name);
    }
    sort(&mut entries);
    entries
}

/// The shell code that prints the date of `$p` (seconds), on a GNU or a BSD
/// system.
const DATE: &str = "stat -L -c %Y -- \"$p\" 2>/dev/null || stat -L -f %m -- \"$p\" 2>/dev/null";

/// The shell code that leaves unless `$p` is a file.
const IS_FILE: &str = "if [ -d \"$p\" ]; then echo ardoise-folder >&2; exit 1; fi; \
     if [ ! -e \"$p\" ]; then echo ardoise-missing >&2; exit 1; fi; \
     if [ ! -f \"$p\" ]; then echo ardoise-not-a-file >&2; exit 1; fi; ";

/// The bytes of a file, its whole path, and what it is now.
pub async fn read(
    conn: &Conn,
    job: &Job,
    path: &str,
    limit: usize,
) -> Result<(String, Vec<u8>, Known), Fail> {
    /// The path and the date do not count in the limit.
    const HEAD: usize = 8 * 1024;
    let script = format!(
        "{}{IS_FILE}d=$(cd -- \"${{p%/*}}/\" && pwd) || exit 1; p=${{d%/}}/${{p##*/}}; \
         n=$(wc -c < \"$p\") || exit 1; \
         if [ $n -gt {limit} ]; then echo ardoise-too-large >&2; exit 1; fi; \
         printf '%s\\n' \"$p\"; d=$({DATE}); echo $d; cat -- \"$p\"",
        set_path(path)
    );
    let out = output(conn, job, &script, Input::None, limit + HEAD).await?;
    let mut parts = out.splitn(3, |b| *b == b'\n');
    let mut line = || {
        parts
            .next()
            .ok_or_else(|| Fail::Said("ssh: no output".into()))
    };
    let path = String::from_utf8_lossy(line()?).into_owned();
    let date = String::from_utf8_lossy(line()?).trim().parse().ok();
    let bytes = line()?.to_vec();
    if bytes.len() > limit {
        return Err(Fail::TooLarge);
    }
    let known = Known {
        sum: Some(sum(&bytes)),
        date,
    };
    Ok((path, bytes, known))
}

/// The bytes of a file of any size, as they come.
pub async fn fetch(
    conn: &Conn,
    job: &Job,
    path: &str,
    take: impl FnMut(&[u8]) -> Result<(), Fail>,
) -> Result<(), Fail> {
    let script = format!("{}{IS_FILE}cat -- \"$p\"", set_path(path));
    run(conn, job, &script, Input::None, take).await
}

/// Writes the `len` bytes of `from` to the file, if it is what is expected.
/// Returns its date. The bytes go to a file of their own first, private, and
/// to the file once they are all there: a line that is cut leaves the file as
/// it was. It is written in place, so that it keeps its owner, its rights and
/// its links.
pub async fn write(
    conn: &Conn,
    job: &Job,
    path: &str,
    (from, len): (&mut (dyn Read + Send), u64),
    over: &Over,
) -> Result<Option<u64>, Fail> {
    let changed = "echo ardoise-changed >&2; exit 1";
    let check = match over {
        Over::Anything => String::new(),
        Over::Nothing => {
            "if [ -e \"$p\" ] || [ -L \"$p\" ]; then echo ardoise-exists >&2; exit 1; fi; ".into()
        }
        Over::This(known) => {
            let there = format!("if [ ! -e \"$p\" ]; then {changed}; fi; ");
            let by_date = known.date.map_or(String::new(), |date| {
                format!(
                    "d=$({DATE}); if [ -n \"$d\" ] && [ \"$d\" != {date} ]; then {changed}; fi; "
                )
            });
            match &known.sum {
                Some(sum) => format!(
                    "{there}set -- $(cksum < \"$p\" 2>/dev/null); if [ -n \"$1\" ]; then \
                     if [ \"$1 $2\" != {} ]; then {changed}; fi; else {by_date}:; fi; ",
                    quote(sum)
                ),
                None => format!("{there}{by_date}"),
            }
        }
    };
    // A big one goes beside the file: there is room for it there if anywhere.
    let (first, second) = ("\"${TMPDIR:-/tmp}/ardoise.XXXXXX\"", "\"$p.XXXXXX\"");
    let (first, second) = if len > 16 << 20 {
        (second, first)
    } else {
        (first, second)
    };
    let early = if *over == Over::Nothing { &check } else { "" };
    let script = format!(
        "{}if [ -d \"$p\" ]; then echo ardoise-folder >&2; exit 1; fi; {early}\
         t=$(mktemp {first} 2>/dev/null) || t=$(mktemp {second}) || exit 1; \
         trap 'rm -f \"$t\"' EXIT; trap 'exit 1' HUP INT TERM PIPE; \
         cat > \"$t\" || exit 1; \
         if [ $(wc -c < \"$t\") -ne {len} ]; then rm -f \"$t\"; echo ardoise-cut >&2; exit 1; fi; \
         {check}trap '' HUP INT TERM PIPE; \
         ( : >> \"$p\" ) || exit 1; \
         cat \"$t\" > \"$p\" || {{ echo ardoise-partial >&2; exit 1; }}; \
         {DATE}; true",
        set_path(path),
    );
    let out = output(conn, job, &script, Input::Bytes(from), 64).await?;
    Ok(String::from_utf8_lossy(&out).trim().parse().ok())
}

/// The shell code that leaves if there is something at `$p`.
const IS_FREE: &str =
    "if [ -e \"$p\" ] || [ -L \"$p\" ]; then echo ardoise-exists >&2; exit 1; fi; ";

pub async fn make_folder(conn: &Conn, job: &Job, path: &str) -> Result<(), Fail> {
    let script = format!("{}{IS_FREE}mkdir -- \"$p\"", set_path(path));
    output(conn, job, &script, Input::None, 64)
        .await
        .map(|_| ())
}

/// Moves a file or a folder, never over another.
pub async fn rename(conn: &Conn, job: &Job, from: &str, to: &str) -> Result<(), Fail> {
    let script = format!(
        "{}f=$p; {}{IS_FREE}mv -- \"$f\" \"$p\"",
        set_path(from),
        set_path(to)
    );
    output(conn, job, &script, Input::None, 64)
        .await
        .map(|_| ())
}

/// Deletes a file, or a folder with what it holds. A link goes, not what it
/// leads to.
pub async fn remove(conn: &Conn, job: &Job, path: &str) -> Result<(), Fail> {
    let script = format!("{}rm -rf -- \"$p\"", set_path(path));
    output(conn, job, &script, Input::Patient, 64)
        .await
        .map(|_| ())
}

/// The shell code that goes through what is under `$p`, short of the
/// folders that are not searched.
fn under(dir: &str) -> String {
    let names = NOT_SEARCHED.map(|n| format!("-name {n}")).join(" -o ");
    format!(
        "{}cd -- \"$p\" || exit 1; find . -type d \\( {names} \\) -prune -o ",
        set_path(dir)
    )
}

/// The files and the folders whose name holds `text` (or is what it says,
/// with `*` and `?`), whatever the case.
pub async fn find(conn: &Conn, job: &Job, dir: &str, text: &str) -> Result<Vec<Found>, Fail> {
    let script = format!(
        "{}! -name . -iname {} -exec sh -c 'for f; do if [ -d \"$f\" ]; then printf \"%s/\\n\" \"$f\"; else printf \"%s\\n\" \"$f\"; fi; done' sh {{}} + 2>/dev/null | head -n {MOST_FOUND}",
        under(dir),
        quote(&pattern(text)),
    );
    let out = output(conn, job, &script, Input::Patient, 16 << 20).await?;
    let found = String::from_utf8_lossy(&out);
    Ok(found
        .lines()
        .filter_map(|l| l.strip_prefix("./"))
        .map(|l| Found {
            path: l.trim_end_matches('/').to_string(),
            is_dir: l.ends_with('/'),
            line: None,
        })
        .collect())
}

/// The pattern of a name: what was typed if it is one, else anything around.
pub fn pattern(text: &str) -> String {
    if text.contains(['*', '?']) {
        return text.to_string();
    }
    let text = text.replace('\\', "\\\\").replace('[', "\\[");
    format!("*{text}*")
}

/// The lines that hold `text`, whatever the case, in the files of text.
pub async fn grep(conn: &Conn, job: &Job, dir: &str, text: &str) -> Result<Vec<Found>, Fail> {
    let script = format!(
        "i=; if echo a | grep -I a >/dev/null 2>&1; then i=-I; fi; \
         {}-type f -size -20480 -exec grep -nHFi $i -e {} {{}} + 2>/dev/null | cut -c1-400 | head -n {MOST_FOUND}",
        under(dir),
        quote(text),
    );
    let out = output(conn, job, &script, Input::Patient, 16 << 20).await?;
    let found = String::from_utf8_lossy(&out);
    Ok(found.lines().filter_map(line_found).collect())
}

/// `./path:12:text`, the path being as long as it must.
fn line_found(line: &str) -> Option<Found> {
    let rest = line.strip_prefix("./")?;
    rest.match_indices(':').find_map(|(at, _)| {
        let (number, text) = rest[at + 1..].split_once(':')?;
        Some(Found {
            path: rest[..at].to_string(),
            is_dir: false,
            line: Some((number.parse().ok()?, text.trim().to_string())),
        })
    })
}

/// The arguments of `ssh` for a terminal in a folder.
pub fn terminal(conn: &Conn, dir: &str) -> Vec<String> {
    let script = format!("{}cd -- \"$p\"; exec \"${{SHELL:-sh}}\" -l", set_path(dir));
    let mut args = conn.args();
    args.push("-tt".to_string());
    args.extend(conn.machine.args());
    args.push(for_any_shell(&script));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_and_a_path_are_named_in_the_ways_ssh_git_and_people_do() {
        let is = |spec: &str, host: &str, path: Option<&str>| {
            let wanted = Some((host.to_string(), path.map(str::to_string)));
            assert_eq!(split(spec), wanted, "{spec}");
        };
        is("box", "box", None);
        is(" me@box ", "me@box", None);
        is("me@box:", "me@box", None);
        is("me@box:/srv/a.txt", "me@box", Some("/srv/a.txt"));
        is("box:rel/a.txt", "box", Some("rel/a.txt"));
        is("box:~/a.txt", "box", Some("~/a.txt"));
        is("ssh://me@box/srv/a.txt", "me@box", Some("/srv/a.txt"));
        is("ssh://me@box/~/a.txt", "me@box", Some("~/a.txt"));
        is("ssh://me@box/~old/a", "me@box", Some("/~old/a"));
        is("ssh://me@box", "me@box", None);
        is("me@box:2222", "ssh://me@box:2222", None);
        is("me@box:2222/srv", "ssh://me@box:2222", Some("/srv"));
        is("me@box:2222a", "me@box", Some("2222a"));
        is("ssh://me@box:2222/srv", "ssh://me@box:2222", Some("/srv"));
        is("me@[::1]:/etc/hosts", "ssh://me@[::1]", Some("/etc/hosts"));
        is("[::1]:22", "ssh://[::1]:22", None);
        is("ssh://me@[::1]:22/a", "ssh://me@[::1]:22", Some("/a"));
        for no in [
            "",
            "two words",
            "box/path",
            ":/path",
            "box:99999",
            "-oProxyCommand=x",
            "-oProxyCommand=x:/a",
            // A password has no place here.
            "ssh://me:secret@box/a",
        ] {
            assert_eq!(split(no), None, "{no}");
        }
    }

    #[test]
    fn paths_are_quoted_joined_and_climbed() {
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(parent("/srv/app/a.txt"), "/srv/app");
        assert_eq!(parent("/srv"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(join("/srv/", "a"), "/srv/a");
        let file = RemoteFile {
            host: "me@box".into(),
            path: "/srv/../../../etc/a.txt".into(),
        };
        let copy = local_copy(Path::new("/base"), &file);
        assert_eq!(copy, Path::new("/base/me@box/srv/etc/a.txt"));
    }

    #[test]
    fn bytes_add_up_as_cksum_says() {
        assert_eq!(sum(b""), "4294967295 0");
        assert_eq!(sum(b"bee\n"), {
            let out = std::process::Command::new("sh")
                .args(["-c", "printf 'bee\\n' | cksum"])
                .output()
                .unwrap();
            let said = String::from_utf8(out.stdout).unwrap();
            said.split_whitespace().collect::<Vec<_>>().join(" ")
        });
    }

    #[cfg(unix)]
    #[test]
    fn any_shell_hands_the_script_over_whole() {
        let script = "a='it'\\''s \"é\" 100% !x $HOME `no` \\ * ~'\nprintf '%s|' \"$a\" 'b\\n'";
        let mut tried = 0;
        for shell in ["sh", "bash", "dash", "zsh", "fish", "tcsh", "ksh"] {
            let Ok(out) = std::process::Command::new(shell)
                .args(["-c", &for_any_shell(script)])
                .output()
            else {
                continue;
            };
            let said = String::from_utf8_lossy(&out.stdout).into_owned();
            let wanted = "it's \"é\" 100% !x $HOME `no` \\ * ~|b\\n|";
            assert_eq!(said, wanted, "{shell}: {out:?}");
            tried += 1;
        }
        assert!(tried > 0);
    }

    #[test]
    fn entries_are_read_as_each_stat_gives_them() {
        let names = |text: &str| -> Vec<(String, bool, bool, Option<u64>)> {
            entries(text)
                .into_iter()
                .map(|e| (e.name, e.is_dir, e.is_link, e.size))
                .collect()
        };
        let wanted = vec![
            ("a dir".to_string(), true, false, Some(4096)),
            ("link".to_string(), true, true, Some(5)),
            ("b.txt".to_string(), false, false, Some(12)),
        ];
        let gnu =
            "x 81a4 12 1700000000 ./b.txt\nx a1ff 5 1 ./link\nx 41ed 4096 1 ./a dir\nd ./link\n";
        let bsd = "o 100644 12 1700000000 ./b.txt\no 120755 5 1 ./link\no 40755 4096 1 ./a dir\nd ./link\nrest of a name\n";
        assert_eq!(names(gnu), wanted);
        assert_eq!(names(bsd), wanted);
        let plain = names("l sub/\nl f\n");
        assert_eq!(plain[0], ("sub".to_string(), true, false, None));
        assert_eq!(plain[1], ("f".to_string(), false, false, None));
    }

    #[test]
    fn what_is_found_is_read_whatever_the_path() {
        let line = |text: &str| line_found(text).map(|f| (f.path, f.line));
        let found = |path: &str, n, text: &str| Some((path.into(), Some((n, text.into()))));
        assert_eq!(
            line("./a/b.rs:12:  let x: u8;"),
            found("a/b.rs", 12, "let x: u8;")
        );
        assert_eq!(line("./a:b:3:c"), found("a:b", 3, "c"));
        assert_eq!(line("Binary file"), None);
        assert_eq!(pattern("a[1]"), "*a\\[1]*");
        assert_eq!(pattern("*.rs"), "*.rs");
    }
}
