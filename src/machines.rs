//! The machines: those the user wrote down, those of `~/.ssh/config`, those
//! typed. Each has a key: the number of one written down, what `ssh` takes
//! for the others.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Machine {
    /// Its key.
    pub id: String,
    pub name: String,
    /// The address, or a name of `~/.ssh/config`.
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// The file of a private key.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// The machine it is reached through (`user@host:port`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub jump: String,
    /// The folder shown first.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dir: String,
}

/// A word given to `ssh` that it cannot take for an option or for two.
fn plain(word: &str) -> bool {
    !word.starts_with('-') && !word.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl Machine {
    /// The machine of what was typed, as [`crate::ssh::split`] gives it.
    pub fn typed(spec: &str) -> Machine {
        Machine {
            id: spec.to_string(),
            host: spec.to_string(),
            ..Machine::default()
        }
    }

    /// The machine `user@host:port` names, its parts in their fields.
    pub fn parse(address: &str) -> Option<Machine> {
        let (host, path) = crate::ssh::split(address)?;
        let rest = host.strip_prefix("ssh://").unwrap_or(&host);
        let (user, rest) = rest.rsplit_once('@').unwrap_or(("", rest));
        let (name, port) = match rest.rsplit_once(':') {
            // The colons of an IPv6 address are not followed by a port.
            Some((name, port)) if !port.ends_with(']') => (name, port.parse().ok()),
            _ => (rest, None),
        };
        Some(Machine {
            host: name.trim_matches(['[', ']']).to_string(),
            user: user.to_string(),
            port,
            dir: path.unwrap_or_default(),
            ..Machine::default()
        })
    }

    /// What it is called.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            self.host.strip_prefix("ssh://").unwrap_or(&self.host)
        } else {
            &self.name
        }
    }

    /// `user@host:port`.
    pub fn address(&self) -> String {
        let host = self.host.strip_prefix("ssh://").unwrap_or(&self.host);
        let mut address = String::new();
        if !self.user.is_empty() {
            address.push_str(&format!("{}@", self.user));
        }
        match self.port {
            Some(port) if host.contains(':') => address.push_str(&format!("[{host}]:{port}")),
            Some(port) => address.push_str(&format!("{host}:{port}")),
            None => address.push_str(host),
        }
        address
    }

    /// Whether `ssh` can be given its fields.
    pub fn valid(&self) -> bool {
        let words = [&self.host, &self.user, &self.jump];
        !self.host.is_empty() && words.iter().all(|w| plain(w)) && !self.key.starts_with('-')
    }

    /// What says it to `ssh`: its options, then its address.
    pub fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(port) = self.port {
            args.extend(["-p".to_string(), port.to_string()]);
        }
        if !self.user.is_empty() {
            args.extend(["-l".to_string(), self.user.clone()]);
        }
        if !self.key.is_empty() {
            // That key, not all those of the agent before it.
            args.extend(["-i".to_string(), from_home(&self.key)]);
            args.extend(["-o".to_string(), "IdentitiesOnly=yes".to_string()]);
        }
        if !self.jump.is_empty() {
            args.extend(["-J".to_string(), self.jump.clone()]);
        }
        args.push(self.host.clone());
        args
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// `~/` as the home folder.
fn from_home(path: &str) -> String {
    match (path.strip_prefix("~/"), home()) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => path.to_string(),
    }
}

/// A key no machine has.
pub fn new_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("machine-{now:x}")
}

/// The names of `~/.ssh/config`: what follows `Host`, without the patterns.
pub fn of_config() -> Vec<String> {
    let mut names = Vec::new();
    if let Some(home) = home() {
        let dir = home.join(".ssh");
        read_config(&dir.join("config"), &dir, 0, &mut names);
    }
    names
}

fn read_config(file: &Path, dir: &Path, depth: usize, names: &mut Vec<String>) {
    // As deep as ssh goes.
    if depth > 16 {
        return;
    }
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    for line in text.lines() {
        let line = line.trim();
        let end = line.find(|c: char| c.is_whitespace() || c == '=');
        let (word, rest) = line.split_at(end.unwrap_or(line.len()));
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        // A comment may end the line.
        let rest = rest.split(" #").next().unwrap_or_default();
        let values = rest.split_whitespace().map(|v| v.trim_matches('"'));
        if word.eq_ignore_ascii_case("host") {
            for name in values {
                let known = names.iter().any(|n| n == name);
                if !known && plain(name) && !name.is_empty() && !name.contains(['*', '?', '!']) {
                    names.push(name.to_string());
                }
            }
        } else if word.eq_ignore_ascii_case("include") {
            for pattern in values {
                for file in matching(&dir.join(from_home(pattern))) {
                    read_config(&file, dir, depth + 1, names);
                }
            }
        }
    }
}

/// The files a pattern of `Include` names: `*` and `?` in the last part.
fn matching(pattern: &Path) -> Vec<PathBuf> {
    let (Some(folder), Some(name)) = (pattern.parent(), pattern.file_name()) else {
        return Vec::new();
    };
    let name = name.to_string_lossy();
    if !name.contains(['*', '?']) {
        return vec![pattern.to_path_buf()];
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| {
            let file = f.file_name().to_string_lossy().into_owned();
            !file.starts_with('.') && wild(name.as_bytes(), file.as_bytes())
        })
        .map(|f| f.path())
        .collect();
    files.sort();
    files
}

/// Whether `text` is what `pattern` says, `*` being anything and `?` a byte.
fn wild(pattern: &[u8], text: &[u8]) -> bool {
    match (pattern.first(), text.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            wild(&pattern[1..], text) || (!text.is_empty() && wild(pattern, &text[1..]))
        }
        (Some(b'?'), Some(_)) => wild(&pattern[1..], &text[1..]),
        (Some(a), Some(b)) if a == b => wild(&pattern[1..], &text[1..]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_fills_the_fields_and_they_make_it_again() {
        let parts = |s: &str| {
            let m = Machine::parse(s).unwrap();
            (m.user.clone(), m.host.clone(), m.port, m.address())
        };
        let is = |s: &str, user: &str, host: &str, port, address: &str| {
            let wanted = (user.into(), host.into(), port, address.to_string());
            assert_eq!(parts(s), wanted, "{s}");
        };
        is("box", "", "box", None, "box");
        is("me@box:2222", "me", "box", Some(2222), "me@box:2222");
        is("me@[::1]:22", "me", "::1", Some(22), "me@[::1]:22");
        is("[fe80::1]", "", "fe80::1", None, "fe80::1");
        assert_eq!(Machine::parse("box:/srv").unwrap().dir, "/srv");
        assert_eq!(Machine::parse("two words"), None);
    }

    #[test]
    fn what_is_written_down_is_said_to_ssh_and_never_as_an_option() {
        let m = Machine {
            host: "box".into(),
            user: "me".into(),
            port: Some(2222),
            key: "/keys/id".into(),
            jump: "bastion".into(),
            ..Machine::default()
        };
        assert!(m.valid());
        assert_eq!(
            m.args().join(" "),
            "-p 2222 -l me -i /keys/id -o IdentitiesOnly=yes -J bastion box"
        );
        for bad in ["-oProxyCommand=x", "a b", ""] {
            let host = bad.to_string();
            assert!(!Machine { host, ..m.clone() }.valid(), "{bad}");
        }
        let jump = "-oProxyCommand=x".to_string();
        assert!(!Machine { jump, ..m.clone() }.valid());
        assert_eq!(Machine::typed("ssh://me@box:22").label(), "me@box:22");
    }

    #[test]
    fn the_names_of_the_configuration_come_without_the_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write(
            "config",
            "# Host no\nHost web  db # old\n  HostName 10.0.0.1\nhost=\"git\"\nHost * !x 10.?\nInclude conf.*\nMatch host y\n",
        );
        write("conf.a", "Host web inside\n");
        let mut names = Vec::new();
        read_config(&dir.path().join("config"), dir.path(), 0, &mut names);
        assert_eq!(names, ["web", "db", "git", "inside"]);
    }
}
