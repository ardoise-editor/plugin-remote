//! The program of the plugin as the editor runs it, with an `ssh` that
//! stands in for machines (see `fake-ssh.sh`).

use std::io::BufReader;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ardoise_plugin::protocol::methods::*;
use ardoise_plugin::protocol::{read_message, write_message, Message};
use serde_json::{json, Value};

/// An editor the plugin runs in: it says yes to what it is asked, picks
/// `picks` when asked for a file, and remembers what it was told.
struct Editor {
    dir: tempfile::TempDir,
    child: Child,
    to: Arc<Mutex<ChildStdin>>,
    heard: Receiver<(String, Value)>,
    picks: Arc<Mutex<PathBuf>>,
}

impl Editor {
    fn new() -> Editor {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["data", "run", "home/.ssh"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        let script = dir.path().join("fake-ssh");
        std::fs::write(&script, include_str!("fake-ssh.sh")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("home/.ssh/config"), "Host talks\n").unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_remote"))
            .env("ARDOISE_SSH", &script)
            .env("HOME", dir.path().join("home"))
            .env("XDG_RUNTIME_DIR", dir.path().join("run"))
            // The keychain of the person running the tests is not theirs.
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let to = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let mut from = BufReader::new(child.stdout.take().unwrap());
        let picks = Arc::new(Mutex::new(PathBuf::new()));
        let (say, heard) = channel();
        let (answers, picked) = (to.clone(), picks.clone());
        std::thread::spawn(move || {
            while let Ok(Some(message)) = read_message(&mut from) {
                let (method, params) = match message {
                    Message::Request { id, method, params } => {
                        let result = Ok(match method.as_str() {
                            CONFIRM => json!(true),
                            PICK_FILE => json!(*picked.lock().unwrap()),
                            _ => Value::Null,
                        });
                        let answer = Message::Response { id, result };
                        let _ = write_message(&mut *answers.lock().unwrap(), &answer);
                        (method, params)
                    }
                    Message::Notification { method, params } => (method, params),
                    Message::Response { .. } => continue,
                };
                if say.send((method, params)).is_err() {
                    return;
                }
            }
        });
        let data = dir.path().join("data");
        let editor = Editor {
            dir,
            child,
            to,
            heard,
            picks,
        };
        let hello = json!({
            "api": 1, "app_version": "1", "settings": {"locale": "en", "dark": false},
            "workspace": [], "plugin_dir": data, "data_dir": data
        });
        let message = Message::request(1, "initialize", hello);
        write_message(&mut *editor.to.lock().unwrap(), &message).unwrap();
        editor.say(PANEL_OPENED, json!({"panel": "remote"}));
        editor
    }

    /// A file of the machines.
    fn there(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn say(&self, method: &str, params: Value) {
        let message = Message::notification(method, params);
        write_message(&mut *self.to.lock().unwrap(), &message).unwrap();
    }

    fn does(&self, panel: &str, action: &str, value: Value) {
        let event = json!({"panel": panel, "action": action, "value": value});
        self.say(UI_EVENT, event);
    }

    /// Waits until the plugin says `method` with `text` in it.
    fn hears(&self, method: &str, text: &str) -> Value {
        let mut said = Vec::new();
        loop {
            match self.heard.recv_timeout(Duration::from_secs(20)) {
                Ok((m, params)) if m == method && params.to_string().contains(text) => {
                    return params
                }
                Ok((m, params)) => said.push(format!("{m} {params}")),
                Err(_) => panic!("no {method} with {text} in {said:#?}"),
            }
        }
    }

    /// Opens a file of a machine and returns its copy.
    fn opens(&self, spec: &str) -> PathBuf {
        self.does("remote", "typed_go", json!(spec));
        let opened = self.hears(OPEN_FILE, "path");
        let copy = PathBuf::from(opened["path"].as_str().unwrap());
        self.say(FILE_OPENED, json!({"path": copy}));
        copy
    }

    fn kept(&self) -> String {
        std::fs::read_to_string(self.there("data/remote.json")).unwrap_or_default()
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn what_changed_here_and_there_is_asked_about_and_nothing_is_lost() {
    let editor = Editor::new();
    let there = editor.there("f.txt");
    write(&there, "a\nb\n");
    let copy = editor.opens("me@box:~/f.txt");
    assert_eq!(read(&copy), "a\nb\n");
    // Saved here, changed there: the question, and nothing written.
    write(&copy, "a\nmine\n");
    write(&there, "a\ntheirs\n");
    editor.say(FILE_SAVED, json!({"path": copy}));
    editor.hears(OPEN_TAB, "conflict");
    assert_eq!(read(&there), "a\ntheirs\n");
    // Left for later, closed, then opened again: what is here is still here.
    editor.does("conflict", "cancel", Value::Null);
    editor.say(FILE_CLOSED, json!({"path": copy}));
    editor.does("remote", "typed_go", json!("me@box:~/f.txt"));
    editor.hears(OPEN_TAB, "conflict");
    assert_eq!(read(&copy), "a\nmine\n");
    editor.say(FILE_OPENED, json!({"path": copy}));
    // Merged: it goes back over what it was merged with.
    editor.does("conflict", "merge", Value::Null);
    let merge = editor.hears(OPEN_MERGE, "<<<<<<< Mine");
    assert!(merge["text"].as_str().unwrap().contains("theirs"));
    write(&copy, "a\nboth\n");
    let resolved = json!({"tab": merge["tab"], "path": copy, "text": "a\nboth\n"});
    editor.say(MERGE_RESOLVED, resolved);
    editor.hears(NOTIFY, "Sent to");
    assert_eq!(read(&there), "a\nboth\n");
    // The server's, then mine.
    for (answer, text) in [("theirs", "there\n"), ("mine", "here\n")] {
        write(&copy, "here\n");
        write(&there, if answer == "mine" { "again\n" } else { text });
        editor.say(FILE_SAVED, json!({"path": copy}));
        editor.hears(OPEN_TAB, "conflict");
        editor.does("conflict", answer, Value::Null);
        editor.hears(OPEN_FILE, "f.txt");
        if answer == "mine" {
            editor.hears(NOTIFY, "Sent to");
        }
        assert_eq!((read(&copy), read(&there)), (text.into(), text.into()));
    }
    // Nothing changed here: opened again, it is what the server has. Closed,
    // its copy goes.
    write(&there, "newer\n");
    assert_eq!(read(&editor.opens("me@box:~/f.txt")), "newer\n");
    editor.say(FILE_CLOSED, json!({"path": copy}));
    editor.does("remote", "home", Value::Null);
    editor.hears(RENDER, "Machines");
    for _ in 0..100 {
        if !copy.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!copy.exists());
    // All that went through one connection.
    assert_eq!(read(&editor.there("connections")), "me@box\n");
}

#[test]
fn a_password_is_asked_hidden_and_written_nowhere() {
    let editor = Editor::new();
    write(&editor.there("password"), "se cret\"'$\n");
    editor.does("remote", "typed_go", json!("asks"));
    let dialog = editor.hears(OPEN_TAB, "Password");
    assert_eq!(dialog["subtitle"], "asks");
    editor.hears(RENDER, "\"secret\":true");
    // Wrong, then right.
    editor.does("ask", "yes", json!("wrong"));
    editor.hears(OPEN_TAB, "Password");
    editor.does("ask", "remember", json!(true));
    editor.does("ask", "answer", json!("se cret\"'$"));
    editor.does("ask", "yes", Value::Null);
    // No keychain here: it is said, and kept nowhere else.
    editor.hears(NOTIFY, "not kept");
    editor.hears(RENDER, "fake-ssh");
    assert!(editor.kept().contains("asks"));
    for file in ["data", "run"] {
        let grep = Command::new("grep")
            .args(["-r", "se cret"])
            .arg(editor.there(file))
            .output()
            .unwrap();
        assert!(grep.stdout.is_empty());
    }
    // The connection serves again without a question.
    editor.does("remote", "refresh", Value::Null);
    editor.hears(RENDER, "fake-ssh");
    assert_eq!(read(&editor.there("connections")), "asks\n");
}

#[test]
fn an_unknown_machine_is_trusted_by_the_user_only() {
    let editor = Editor::new();
    editor.does("remote", "typed_go", json!("new"));
    editor.hears(RENDER, "SHA256:abcdef");
    editor.does("ask", "no", Value::Null);
    editor.hears(RENDER, "was not accepted");
    // Closed with Escape: a no too.
    editor.does("remote", "typed_go", json!("new"));
    editor.hears(RENDER, "SHA256:abcdef");
    editor.say(TAB_CLOSED, json!({"panel": "ask"}));
    editor.hears(RENDER, "was not accepted");
    editor.does("remote", "typed_go", json!("new"));
    editor.hears(RENDER, "SHA256:abcdef");
    editor.does("ask", "yes", Value::Null);
    editor.hears(RENDER, "fake-ssh");
    // One that is not who it was is never offered.
    editor.does("remote", "home", Value::Null);
    editor.does("remote", "typed_go", json!("changed"));
    editor.hears(RENDER, "not the machine that was known");
}

#[test]
fn a_machine_is_written_down_used_and_deleted() {
    let editor = Editor::new();
    // Those of the configuration are there.
    editor.hears(RENDER, "\"talks\"");
    std::fs::create_dir(editor.there("www")).unwrap();
    write(&editor.there("www/index.html"), "hello");
    editor.does("remote", "machine_new", Value::Null);
    editor.hears(RENDER, "bastion");
    editor.does("machine", "save", Value::Null);
    editor.hears(RENDER, "Give an address");
    for (field, text) in [
        ("name", "Web"),
        ("address", "me@box:2222"),
        ("dir", "~/www"),
    ] {
        editor.does("machine", field, json!(text));
    }
    editor.does("machine", "save_connect", Value::Null);
    editor.hears(RENDER, "index.html");
    let kept: Value = serde_json::from_str(&editor.kept()).unwrap();
    let machine = &kept["machines"][0];
    assert_eq!(
        (&machine["host"], &machine["user"], &machine["port"]),
        (&json!("box"), &json!("me"), &json!(2222))
    );
    // A favorite, then back to it from the machines.
    editor.does("remote", "favorite_toggle", Value::Null);
    editor.does("remote", "home", Value::Null);
    editor.hears(RENDER, "Favorites");
    editor.does("remote", "favorite", json!("0"));
    editor.hears(RENDER, "index.html");
    // Its copies go back once it is deleted too.
    editor.does("remote", "entries", json!("index.html"));
    let opened = editor.hears(OPEN_FILE, "index.html");
    let copy = PathBuf::from(opened["path"].as_str().unwrap());
    editor.does("remote", "machine_delete", json!({"item": machine["id"]}));
    editor.hears(CONFIRM, "Web");
    editor.hears(RENDER, "None yet");
    write(&copy, "bye");
    editor.say(FILE_SAVED, json!({"path": copy}));
    editor.hears(NOTIFY, "Sent to me@box:2222");
    assert_eq!(read(&editor.there("www/index.html")), "bye");
}

#[test]
fn the_files_of_a_machine_are_managed_from_the_list() {
    let editor = Editor::new();
    std::fs::create_dir(editor.there("www")).unwrap();
    editor.does("remote", "typed_go", json!("box:~/www"));
    editor.hears(RENDER, "This folder is empty");
    let row = |name: &str| json!({"item": name});
    editor.does("remote", "new_folder", Value::Null);
    editor.hears(OPEN_TAB, "New folder");
    editor.does("name", "name", json!("a/b"));
    editor.does("name", "yes", Value::Null);
    editor.hears(RENDER, "without /");
    editor.does("name", "name", json!("img"));
    editor.does("name", "yes", Value::Null);
    editor.hears(RENDER, "img/");
    editor.does("remote", "new_file", Value::Null);
    editor.does("name", "name", json!("a.txt"));
    editor.does("name", "yes", Value::Null);
    let opened = editor.hears(OPEN_FILE, "a.txt");
    let copy = PathBuf::from(opened["path"].as_str().unwrap());
    // Renamed while it is open: it goes back under its new name.
    editor.does("remote", "rename", row("a.txt"));
    editor.hears(OPEN_TAB, "Rename");
    editor.does("name", "name", json!("b.txt"));
    editor.does("name", "yes", Value::Null);
    editor.hears(SET_ORIGIN, "b.txt");
    write(&copy, "needle\n");
    editor.say(FILE_SAVED, json!({"path": copy}));
    editor.hears(NOTIFY, "Sent to");
    assert_eq!(read(&editor.there("www/b.txt")), "needle\n");
    assert!(!editor.there("www/a.txt").exists());
    // From this computer and to it.
    *editor.picks.lock().unwrap() = {
        write(&editor.there("home/pic.png"), "png");
        editor.there("home/pic.png")
    };
    editor.does("remote", "send_file", Value::Null);
    editor.hears(RENDER, "pic.png");
    assert_eq!(read(&editor.there("www/pic.png")), "png");
    *editor.picks.lock().unwrap() = editor.there("home");
    editor.does("remote", "download", row("b.txt"));
    editor.hears(NOTIFY, "Downloaded");
    assert_eq!(read(&editor.there("home/b.txt")), "needle\n");
    // Found in the files, and opened at its line.
    editor.does("remote", "filter", json!("NEEDLE"));
    editor.does("remote", "grep", Value::Null);
    editor.hears(RENDER, "1: needle");
    editor.does("remote", "found", json!("0"));
    assert_eq!(editor.hears(OPEN_FILE, "b.txt")["line"], 1);
    // Deleted once the user said yes.
    editor.does("remote", "unfilter", Value::Null);
    editor.does("remote", "delete", row("img"));
    editor.hears(CONFIRM, "with all it holds");
    for _ in 0..100 {
        if !editor.there("www/img").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!editor.there("www/img").exists());
}

#[test]
fn a_terminal_opens_in_the_folder_shown() {
    let editor = Editor::new();
    std::fs::create_dir(editor.there("www")).unwrap();
    editor.say(PANEL_OPENED, json!({"panel": "terminal"}));
    editor.does("remote", "typed_go", json!("box:~/www"));
    editor.hears(RENDER, "This folder is empty");
    editor.does("remote", "terminal", Value::Null);
    editor.hears(SHOW_PANEL, "terminal");
    let typed = json!({"kind": "input", "bytes": b"echo at-$(basename $PWD)\r"});
    editor.does("terminal", "screen", typed);
    editor.hears(RENDER, "at-www");
    editor.does("terminal", "close:0", Value::Null);
    editor.hears(RENDER, "Open a terminal from");
}

#[test]
fn what_takes_too_long_is_given_up() {
    let editor = Editor::new();
    editor.does("remote", "typed_go", json!("never"));
    let drawn = editor.hears(RENDER, "\"stop:").to_string();
    let id = drawn.split("\"stop:").nth(1).unwrap();
    let id = id.split('"').next().unwrap().to_string();
    editor.does("remote", &format!("stop:{id}"), Value::Null);
    editor.does("remote", "typed_go", json!("talks"));
    editor.hears(RENDER, "fake-ssh");
}

#[test]
fn no_connection_outlives_the_editor() {
    let mut editor = Editor::new();
    editor.does("remote", "typed_go", json!("box"));
    editor.hears(RENDER, "fake-ssh");
    let master = read(&editor.there("master"));
    let there = |pid: &str| {
        let kill = Command::new("kill").args(["-0", pid.trim()]).output();
        kill.unwrap().status.success()
    };
    assert!(there(&master));
    // What the system does when the editor was killed.
    let plugin = editor.child.id().to_string();
    assert!(Command::new("kill").arg(plugin).status().unwrap().success());
    editor.child.wait().unwrap();
    assert!(!there(&master));
}
