//! The questions of `ssh`: a password, the passphrase of a key, a code, or
//! whether a machine seen for the first time is the right one. `ssh` runs
//! this very program to ask them (`SSH_ASKPASS`); it hands the question to
//! the plugin through a socket in a folder only the user can enter, and
//! prints the answer. A password is never in a command line, in a variable
//! nor in a file.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The socket of the plugin, then the key of the machine.
const SOCKET: &str = "ARDOISE_ASKPASS_SOCKET";
const MACHINE: &str = "ARDOISE_ASKPASS_MACHINE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A machine that is not known yet: yes or no.
    NewMachine,
    /// Yes or no, to anything else.
    Confirm,
    Password,
    Passphrase,
    /// A code, or what else the machine asks: never kept.
    Other,
    /// Nothing to answer: a key to touch.
    Notice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub machine: String,
    pub prompt: String,
    /// What `ssh` says of the question (`SSH_ASKPASS_PROMPT`).
    pub hint: String,
}

impl Question {
    pub fn kind(&self) -> Kind {
        let prompt = self.prompt.trim();
        // What a machine asks begins with its name in brackets: it cannot
        // pass for a question of ssh about a key.
        let own = !prompt.starts_with('(');
        let end = prompt.trim_end_matches(':').to_lowercase();
        if self.hint == "none" {
            Kind::Notice
        } else if own && prompt.contains("(yes/no") {
            Kind::NewMachine
        } else if self.hint == "confirm" {
            Kind::Confirm
        } else if own && prompt.starts_with("Enter passphrase for ") {
            Kind::Passphrase
        } else if end.ends_with("password") {
            Kind::Password
        } else {
            Kind::Other
        }
    }

    /// The name its answer is kept under: for this machine only, whoever
    /// asks.
    pub fn account(&self) -> Option<String> {
        matches!(self.kind(), Kind::Password | Kind::Passphrase)
            .then(|| format!("{} | {}", self.machine, self.prompt.trim()))
    }
}

/// What `ssh` is told so that it asks here.
pub fn variables(socket: &Path, machine: &str) -> Vec<(&'static str, String)> {
    let program = std::env::current_exe().unwrap_or_default();
    let mut variables = vec![
        ("SSH_ASKPASS", program.to_string_lossy().into_owned()),
        ("SSH_ASKPASS_REQUIRE", "force".to_string()),
        (SOCKET, socket.to_string_lossy().into_owned()),
        (MACHINE, machine.to_string()),
    ];
    // Before 8.4, ssh asks this way only where there is a screen.
    if std::env::var_os("DISPLAY").is_none() {
        variables.push(("DISPLAY", ":0".to_string()));
    }
    variables
}

/// When `ssh` runs this program to ask something: asks it, and says with
/// which code to end.
pub fn asked() -> Option<i32> {
    let socket = PathBuf::from(std::env::var_os(SOCKET)?);
    let question = Question {
        machine: std::env::var(MACHINE).unwrap_or_default(),
        prompt: std::env::args().nth(1).unwrap_or_default(),
        hint: std::env::var("SSH_ASKPASS_PROMPT").unwrap_or_default(),
    };
    let answer = ask(&socket, &question).ok().flatten();
    Some(match answer {
        Some(answer) => {
            println!("{answer}");
            0
        }
        None => 1,
    })
}

fn ask(socket: &Path, question: &Question) -> std::io::Result<Option<String>> {
    let mut stream = UnixStream::connect(socket)?;
    let json = serde_json::to_string(question)?;
    writeln!(stream, "{json}")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

/// Listens to the questions: `answer` says what to answer to each, on a
/// thread of its own.
pub fn listen(
    socket: &Path,
    answer: impl Fn(Question) -> Option<String> + Clone + Send + 'static,
) -> std::io::Result<()> {
    let listener = UnixListener::bind(socket)?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answer = answer.clone();
            std::thread::spawn(move || {
                let mut line = String::new();
                let mut reader = BufReader::new(&stream);
                if reader.read_line(&mut line).is_err() {
                    return;
                }
                if let Ok(question) = serde_json::from_str(&line) {
                    let said = serde_json::to_string(&answer(question)).unwrap_or_default();
                    let _ = writeln!(&stream, "{said}");
                }
            });
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(prompt: &str, hint: &str) -> Question {
        Question {
            machine: "box".into(),
            prompt: prompt.into(),
            hint: hint.into(),
        }
    }

    #[test]
    fn each_question_is_known_for_what_it_is() {
        let is = |prompt: &str, hint: &str, kind| {
            assert_eq!(question(prompt, hint).kind(), kind, "{prompt}");
        };
        is(
            "The authenticity of host 'box (10.0.0.1)' can't be established.\nED25519 key fingerprint is SHA256:abc.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ",
            "",
            Kind::NewMachine,
        );
        is("me@box's password: ", "", Kind::Password);
        is("(me@box) Password: ", "", Kind::Password);
        is(
            "Enter passphrase for key '/home/me/.ssh/id': ",
            "",
            Kind::Passphrase,
        );
        is("(me@box) Verification code: ", "", Kind::Other);
        is("Allow use of key id?", "confirm", Kind::Confirm);
        is("Confirm user presence for key", "none", Kind::Notice);
        // A machine that asks for the passphrase of a key gets no kept one.
        let trap = question("(me@box) Enter passphrase for key '/home/me/.ssh/id': ", "");
        assert_eq!((trap.kind(), trap.account()), (Kind::Other, None));
        assert_eq!(
            question("me@box's password: ", "").account().as_deref(),
            Some("box | me@box's password:")
        );
    }

    #[test]
    fn a_question_goes_through_the_socket_and_its_answer_back() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("ask");
        listen(&socket, |q| {
            (q.prompt == "Password: ").then(|| format!("secret \"of\" {}", q.machine))
        })
        .unwrap();
        let answer = |prompt: &str| ask(&socket, &question(prompt, "")).unwrap();
        assert_eq!(answer("Password: ").as_deref(), Some("secret \"of\" box"));
        assert_eq!(answer("Code: "), None);
    }
}
