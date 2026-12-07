//! Files on another machine, over SSH: the system's `ssh` does the work (so
//! keys, the agent and `~/.ssh/config` apply). A remote file is copied to a
//! local folder, edited there, and sent back each time it is saved.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A file on a machine: `host` is what `ssh` accepts (`user@host`, a name of
/// `~/.ssh/config`, `ssh://user@host:port`).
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
}

/// What the file was on the machine when it was last the same here: how its
/// bytes add up (as `cksum` says it), and its date where there is no `cksum`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    pub sum: Option<String>,
    pub date: Option<u64>,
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
    Timeout,
    BadHost,
    /// What `ssh` or the machine said.
    Said(String),
}

impl Fail {
    /// The words the remote scripts say it with.
    const WORDS: [(&'static str, Fail); 7] = [
        ("ardoise-folder", Fail::Folder),
        ("ardoise-not-a-file", Fail::NotAFile),
        ("ardoise-missing", Fail::Missing),
        ("ardoise-too-large", Fail::TooLarge),
        ("ardoise-changed", Fail::Changed),
        ("ardoise-cut", Fail::Cut),
        ("ardoise-partial", Fail::Partial),
    ];

    fn read(said: &str) -> Fail {
        let said = said.trim();
        let last = said.lines().last().unwrap_or_default();
        Fail::WORDS
            .into_iter()
            .find(|(word, _)| *word == last)
            .map_or_else(|| Fail::Said(said.to_string()), |(_, fail)| fail)
    }

    pub fn text(&self, french: bool) -> String {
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
        };
        crate::text::t(french, key).to_string()
    }
}

/// What `ssh` is run as (`ARDOISE_SSH` says another program, for tests).
fn program() -> String {
    std::env::var("ARDOISE_SSH").unwrap_or_else(|_| "ssh".to_string())
}

/// Whether `host` can be given to `ssh` without being taken for an option.
pub fn valid_host(host: &str) -> bool {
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

/// Runs `script` on the machine and returns what it printed, `limit` bytes
/// at most. It is given up when nothing goes one way or the other for as
/// long as the settings say.
async fn run(
    host: &str,
    script: &str,
    input: Option<Vec<u8>>,
    limit: usize,
) -> Result<Vec<u8>, Fail> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    /// What a machine may print before the answer.
    const GREETING: usize = 64 * 1024;
    if !valid_host(host) {
        return Err(Fail::BadHost);
    }
    let mark = mark();
    let script = format!("echo {mark}; echo {mark} >&2; {script}");
    let said = |e: std::io::Error| Fail::Said(format!("ssh: {e}"));
    let mut child = tokio::process::Command::new(program())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            &format!("ConnectTimeout={}", crate::settings::value(1)),
            "-o",
            "ServerAliveInterval=15",
            host,
            &for_any_shell(&script),
        ])
        .stdin(if input.is_some() {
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
    let write_in = async {
        let mut sent = Ok(());
        if let (Some(bytes), Some(stdin)) = (input, stdin.as_mut()) {
            for chunk in bytes.chunks(64 * 1024) {
                sent = stdin.write_all(chunk).await;
                if sent.is_err() {
                    break;
                }
                moved.set(Instant::now());
            }
        }
        drop(stdin.take());
        // The script may have ended first: what it said tells more.
        Ok(sent)
    };
    let read_out = async {
        let mut out = Vec::new();
        let mut chunk = vec![0; 64 * 1024];
        loop {
            match stdout.read(&mut chunk).await.map_err(said)? {
                0 => return Ok(out),
                n => out.extend_from_slice(&chunk[..n]),
            }
            moved.set(Instant::now());
            if out.len() > limit + GREETING {
                return Err(Fail::TooLarge);
            }
        }
    };
    let read_err = async {
        let mut err = Vec::new();
        stderr.read_to_end(&mut err).await.map_err(said)?;
        Ok(err)
    };
    let idle = async {
        let most = Duration::from_secs(crate::settings::value(2));
        loop {
            let left = most.saturating_sub(moved.get().elapsed());
            if left.is_zero() {
                return;
            }
            tokio::time::sleep(left).await;
        }
    };
    let (sent, out, err) = tokio::select! {
        done = async { tokio::try_join!(write_in, read_out, read_err) } => done?,
        () = idle => return Err(Fail::Timeout),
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
    let out = after_mark(&out, &mark).ok_or_else(nothing)?;
    if out.len() > limit {
        return Err(Fail::TooLarge);
    }
    Ok(out.to_vec())
}

/// The shell code that puts a path in `$p`, `~` being the home folder.
fn set_path(path: &str) -> String {
    match path.strip_prefix('~') {
        Some("") => "p=$HOME; ".to_string(),
        Some(rest) if rest.starts_with('/') => format!("p=$HOME{}; ", quote(rest)),
        _ => format!("p={}; case $p in /*) ;; *) p=$PWD/$p;; esac; ", quote(path)),
    }
}

/// The folder (as the machine spells it: `.` becomes the full path) and its
/// entries, folders first.
pub async fn list(host: &str, dir: &str) -> Result<(String, Vec<Entry>), Fail> {
    let script = format!("{}cd -- \"$p\" && pwd && ls -1Ap", set_path(dir));
    let out = run(host, &script, None, 8 << 20).await?;
    let text = String::from_utf8_lossy(&out).into_owned();
    let mut lines = text.lines();
    let resolved = lines.next().unwrap_or("/").to_string();
    let mut entries: Vec<Entry> = lines
        .filter(|l| !l.is_empty())
        .map(|l| match l.strip_suffix('/') {
            Some(name) => Entry {
                name: name.to_string(),
                is_dir: true,
            },
            None => Entry {
                name: l.to_string(),
                is_dir: false,
            },
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok((resolved, entries))
}

/// The shell code that prints the date of `$p` (seconds), on a GNU or a BSD
/// system.
const DATE: &str = "stat -L -c %Y -- \"$p\" 2>/dev/null || stat -L -f %m -- \"$p\" 2>/dev/null";

/// The bytes of a file, its whole path, and what it is now.
pub async fn download(
    file: &RemoteFile,
    limit: usize,
) -> Result<(RemoteFile, Vec<u8>, Known), Fail> {
    /// The path and the date do not count in the limit.
    const HEAD: usize = 8 * 1024;
    let script = format!(
        "{}if [ -d \"$p\" ]; then echo ardoise-folder >&2; exit 1; fi; \
         if [ ! -e \"$p\" ]; then echo ardoise-missing >&2; exit 1; fi; \
         if [ ! -f \"$p\" ]; then echo ardoise-not-a-file >&2; exit 1; fi; \
         d=$(cd -- \"${{p%/*}}/\" && pwd) || exit 1; p=${{d%/}}/${{p##*/}}; \
         n=$(wc -c < \"$p\") || exit 1; \
         if [ $n -gt {limit} ]; then echo ardoise-too-large >&2; exit 1; fi; \
         printf '%s\\n' \"$p\"; d=$({DATE}); echo $d; cat -- \"$p\"",
        set_path(&file.path)
    );
    let out = run(&file.host, &script, None, limit + HEAD).await?;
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
    let host = file.host.clone();
    Ok((RemoteFile { host, path }, bytes, known))
}

/// Sends the bytes to the file, unless it is not what it was (`known`; none:
/// whatever it is). Returns what it is now. The bytes go to a file of their
/// own first, private, and to the file once they are all there: a line that
/// is cut leaves the file as it was. It is written in place, so that it
/// keeps its owner, its rights and its links.
pub async fn upload(file: &RemoteFile, bytes: Vec<u8>, known: &Known) -> Result<Known, Fail> {
    let changed = "echo ardoise-changed >&2; exit 1";
    let there = format!("if [ ! -e \"$p\" ]; then {changed}; fi; ");
    let by_date = known.date.map_or(String::new(), |date| {
        format!("d=$({DATE}); if [ -n \"$d\" ] && [ \"$d\" != {date} ]; then {changed}; fi; ")
    });
    let check = match &known.sum {
        Some(sum) => format!(
            "{there}set -- $(cksum < \"$p\" 2>/dev/null); if [ -n \"$1\" ]; then \
             if [ \"$1 $2\" != {} ]; then {changed}; fi; else {by_date}:; fi; ",
            quote(sum)
        ),
        None if known.date.is_some() => format!("{there}{by_date}"),
        None => String::new(),
    };
    let script = format!(
        "{}t=$(mktemp \"${{TMPDIR:-/tmp}}/ardoise.XXXXXX\" 2>/dev/null) || t=$(mktemp \"$p.XXXXXX\") || exit 1; \
         trap 'rm -f \"$t\"' EXIT; trap 'exit 1' HUP INT TERM PIPE; \
         cat > \"$t\" || exit 1; \
         if [ $(wc -c < \"$t\") -ne {} ]; then rm -f \"$t\"; echo ardoise-cut >&2; exit 1; fi; \
         {check}trap '' HUP INT TERM PIPE; \
         ( : >> \"$p\" ) || exit 1; \
         cat \"$t\" > \"$p\" || {{ echo ardoise-partial >&2; exit 1; }}; \
         {DATE}; true",
        set_path(&file.path),
        bytes.len(),
    );
    let sum = sum(&bytes);
    let out = run(&file.host, &script, Some(bytes), 64).await?;
    Ok(Known {
        sum: Some(sum),
        date: String::from_utf8_lossy(&out).trim().parse().ok(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The tests that stand in for `ssh` share the variable that says which.
    pub(crate) static SSH: Mutex<()> = Mutex::new(());

    /// A program that runs the command it is given on this machine, as an
    /// `ssh` would on the other. `$HOME` is its folder; the machine `talks`
    /// greets first, the machine `cuts` hangs up after 100 000 bytes.
    pub(crate) fn fake_ssh(dir: &std::path::Path) -> PathBuf {
        let script = dir.join("fake-ssh");
        std::fs::write(
            &script,
            "#!/bin/sh\n# ssh -o a -o b -o c host command\nshift 6\nhost=\"$1\"\nshift\nHOME=$(dirname \"$0\")\nexport HOME\ncd \"$HOME\"\ncase $host in\ndown) echo 'no route' >&2; exit 255;;\ntalks) echo Welcome; echo Welcome >&2;;\ncuts) head -c 100000 | sh -c \"$1\"; exit 255;;\nesac\nexec sh -c \"$1\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        script
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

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

    #[cfg(unix)]
    #[test]
    fn folders_are_listed_and_files_read_whatever_the_machine_says_first() {
        let _guard = SSH.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ARDOISE_SSH", fake_ssh(dir.path()));
        let site = dir.path().join("site");
        std::fs::create_dir_all(site.join("sub dir")).unwrap();
        std::fs::write(site.join("b.txt"), "bee\n").unwrap();
        std::fs::write(site.join(".hidden"), "").unwrap();
        std::fs::write(site.join("it's.txt"), "quote\n").unwrap();
        let on = |host: &str, path: &str| RemoteFile {
            host: host.into(),
            path: path.into(),
        };
        runtime().block_on(async {
            for (host, path) in [
                ("me@box", site.to_str().unwrap()),
                ("talks", "~/site"),
                ("talks", "site/sub dir/.."),
            ] {
                let (resolved, entries) = list(host, path).await.unwrap();
                assert_eq!(
                    std::fs::canonicalize(&resolved).unwrap(),
                    std::fs::canonicalize(&site).unwrap()
                );
                let names: Vec<(&str, bool)> = entries
                    .iter()
                    .map(|e| (e.name.as_str(), e.is_dir))
                    .collect();
                assert_eq!(
                    names,
                    vec![
                        ("sub dir", true),
                        (".hidden", false),
                        ("b.txt", false),
                        ("it's.txt", false)
                    ]
                );
            }
            // However it is named, a file has one whole path.
            let (first, bytes, known) = download(&on("talks", "~/site/b.txt"), 99).await.unwrap();
            assert_eq!(bytes, b"bee\n");
            assert_eq!(known.sum, Some(sum(b"bee\n")));
            assert!(known.date.is_some());
            for same in ["site/b.txt", "site/sub dir/../b.txt"] {
                let (file, ..) = download(&on("talks", same), 99).await.unwrap();
                assert_eq!(file, first, "{same}");
            }
            let (_, bytes, _) = download(&on("me@box", "site/it's.txt"), 99).await.unwrap();
            assert_eq!(bytes, b"quote\n");
            // What is not a file that can be read says so.
            let no = |path: &'static str, limit| async move {
                download(&on("talks", path), limit).await.unwrap_err()
            };
            assert_eq!(no("site/b.txt", 2).await, Fail::TooLarge);
            assert_eq!(no("site", 99).await, Fail::Folder);
            assert_eq!(no("site/none", 99).await, Fail::Missing);
            assert_eq!(no("/dev/null", 99).await, Fail::NotAFile);
            let down = list("down", "/").await.unwrap_err();
            assert_eq!(down, Fail::Said("no route".into()));
        });
        std::env::remove_var("ARDOISE_SSH");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_written_in_place_whole_or_not_at_all() {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
        let _guard = SSH.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ARDOISE_SSH", fake_ssh(dir.path()));
        let real = dir.path().join("real.txt");
        std::fs::write(&real, "one\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink("real.txt", dir.path().join("link.txt")).unwrap();
        let inode = std::fs::metadata(&real).unwrap().ino();
        let on = |host: &str| RemoteFile {
            host: host.into(),
            path: "~/link.txt".into(),
        };
        let text = || std::fs::read_to_string(&real).unwrap();
        runtime().block_on(async {
            let (_, _, known) = download(&on("talks"), 99).await.unwrap();
            let newer = upload(&on("talks"), b"two\n".to_vec(), &known)
                .await
                .unwrap();
            assert_eq!(text(), "two\n");
            assert_eq!(newer.sum, Some(sum(b"two\n")));
            // The link is one still, the file has its inode and its rights.
            assert!(dir.path().join("link.txt").is_symlink());
            let meta = std::fs::metadata(&real).unwrap();
            assert_eq!((meta.ino(), meta.mode() & 0o777), (inode, 0o640));
            // The line is cut on the way.
            let cut = upload(&on("cuts"), vec![b'z'; 1 << 20], &newer).await;
            assert!(cut.is_err(), "{cut:?}");
            assert_eq!(text(), "two\n");
            // Someone changed it, in the same second: nothing is overwritten.
            std::fs::write(&real, "TWO\n").unwrap();
            let mine = || b"mine\n".to_vec();
            let refused = upload(&on("talks"), mine(), &newer).await;
            assert_eq!(refused, Err(Fail::Changed));
            assert_eq!(text(), "TWO\n");
            // The date alone (a copy made before 1.2.1).
            let old = Known {
                sum: None,
                date: Some(5),
            };
            let refused = upload(&on("talks"), mine(), &old).await;
            assert_eq!(refused, Err(Fail::Changed));
            // Deleted there: a change too. Sent anyway, it is there again.
            std::fs::remove_file(&real).unwrap();
            let refused = upload(&on("talks"), mine(), &newer).await;
            assert_eq!(refused, Err(Fail::Changed));
            upload(&on("talks"), mine(), &Known::default())
                .await
                .unwrap();
            assert_eq!(text(), "mine\n");
            // A folder closed to writing, with a file that is not.
            let closed = dir.path().join("closed");
            std::fs::create_dir(&closed).unwrap();
            std::fs::write(closed.join("f"), "old").unwrap();
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o555)).unwrap();
            let file = RemoteFile {
                host: "box".into(),
                path: "~/closed/f".into(),
            };
            let sent = upload(&file, mine(), &Known::default()).await;
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(sent.is_ok(), "{sent:?}");
            assert_eq!(std::fs::read_to_string(closed.join("f")).unwrap(), "mine\n");
        });
        std::env::remove_var("ARDOISE_SSH");
    }
}
