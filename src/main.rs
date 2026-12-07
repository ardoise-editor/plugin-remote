//! The Remote Files plugin of Ardoise: files on another machine, over
//! SSH. The system's `ssh` does the work (keys, the agent and
//! `~/.ssh/config` apply). A remote file is copied to a local folder, opened
//! there like any file, and sent back each time it is saved.

mod merge;
mod settings;
mod ssh;
mod text;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ardoise_plugin::protocol::{Context, InitializeParams, MergeParams, Settings, UiEvent};
use ardoise_plugin::ui::*;
use ardoise_plugin::{run, Host, Plugin};
use serde::{Deserialize, Serialize};

use ssh::{Entry, Fail, Known, RemoteFile};
use text::t;

const PANEL: &str = "remote";
/// The question about a file that is not the same here and there.
const CONFLICT: &str = "conflict";
const SETTINGS: &str = "settings";

/// A local copy and the remote file it goes back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Link {
    host: String,
    path: String,
    /// When the remote file was last changed, as of the last copy.
    #[serde(default)]
    date: Option<u64>,
    /// What its bytes added up to then (`cksum`).
    #[serde(default)]
    sum: Option<String>,
}

impl Link {
    fn new(file: &RemoteFile, known: Known) -> Link {
        Link {
            host: file.host.clone(),
            path: file.path.clone(),
            date: known.date,
            sum: known.sum,
        }
    }

    fn file(&self) -> RemoteFile {
        RemoteFile {
            host: self.host.clone(),
            path: self.path.clone(),
        }
    }

    fn known(&self) -> Known {
        Known {
            sum: self.sum.clone(),
            date: self.date,
        }
    }

    /// `host:/path`, as the editor shows where the copy comes from.
    fn origin(&self) -> String {
        format!("{}:{}", self.host, self.path)
    }
}

/// What the plugin keeps: the machines it went to, the copies it made.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default)]
    links: BTreeMap<PathBuf, Link>,
}

struct Remote {
    data_dir: PathBuf,
    kept: Kept,
    host: String,
    dir: String,
    /// The machine and the folder whose entries are shown.
    at: Option<(String, String)>,
    entries: Vec<Entry>,
    error: Option<String>,
    /// The copy the question is about.
    conflict: Option<PathBuf>,
    /// The copies being merged, with what the machine had.
    merges: BTreeMap<PathBuf, Known>,
    french: bool,
    /// The page of Preferences › Plugins › Remote Files.
    page: settings::Page,
    runtime: tokio::runtime::Runtime,
}

impl Remote {
    /// What the page changed is kept.
    fn keep_settings(&mut self, host: &Host) {
        if self.page.keep(&self.data_dir).is_err() {
            host.error(t(self.french, "not_saved"));
        }
    }

    fn new() -> Self {
        Remote {
            data_dir: PathBuf::new(),
            kept: Kept::default(),
            host: String::new(),
            dir: ".".into(),
            at: None,
            entries: Vec::new(),
            error: None,
            conflict: None,
            merges: BTreeMap::new(),
            french: false,
            page: settings::Page::default(),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime"),
        }
    }

    fn kept_file(&self) -> PathBuf {
        self.data_dir.join("remote.json")
    }

    fn save(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.kept) {
            // Whole or not at all: it says where the copies go back to.
            let new = self.kept_file().with_extension("json.new");
            if write_private(&new, json.as_bytes()).is_ok() {
                let _ = std::fs::rename(new, self.kept_file());
            }
        }
    }

    fn remember_host(&mut self, host: &str) {
        self.kept.hosts.retain(|h| h != host);
        self.kept.hosts.insert(0, host.to_string());
        self.kept.hosts.truncate(10);
        self.save();
    }

    /// Goes to the folder typed, on the machine typed. Returns the path
    /// that was typed after the machine, if any: a file to open, or a
    /// folder.
    fn connect(&mut self) -> Option<RemoteFile> {
        let Some((host, path)) = ssh::split(&self.host) else {
            self.error = Some(Fail::BadHost.text(self.french));
            return None;
        };
        if let Some(path) = path {
            return Some(RemoteFile { host, path });
        }
        let dir = match self.dir.trim() {
            "" => ".".to_string(),
            dir => dir.to_string(),
        };
        self.browse(&host, &dir);
        None
    }

    fn go(&mut self, host: &Host) {
        if let Some(file) = self.connect() {
            self.open(host, file);
        }
    }

    /// Lists a folder of a machine; what was listed stays if it cannot be.
    fn browse(&mut self, host: &str, dir: &str) {
        match self.runtime.block_on(ssh::list(host, dir)) {
            Ok((resolved, entries)) => {
                self.host = host.to_string();
                self.dir = resolved.clone();
                self.at = Some((host.to_string(), resolved));
                self.entries = entries;
                self.error = None;
                self.remember_host(host);
            }
            Err(e) => self.error = Some(e.text(self.french)),
        }
    }

    fn download(&self, file: &RemoteFile) -> Result<(RemoteFile, Vec<u8>, Known), Fail> {
        let limit = settings::value(0) as usize * 1024 * 1024;
        self.runtime.block_on(ssh::download(file, limit))
    }

    /// Copies the file here and opens the copy.
    fn open(&mut self, host: &Host, file: RemoteFile) {
        let (file, bytes, known) = match self.download(&file) {
            Ok(found) => found,
            // The path typed is a folder: its entries are listed.
            Err(Fail::Folder) => return self.browse(&file.host, &file.path),
            Err(e) => {
                self.error = Some(e.text(self.french));
                return;
            }
        };
        self.error = None;
        let local = ssh::local_copy(&self.data_dir.join("copies"), &file);
        // What was changed here and did not go back is not written over.
        if let (Some(link), Ok(here)) = (self.kept.links.get(&local), std::fs::read(&local)) {
            if here != bytes && link.sum != Some(ssh::sum(&here)) {
                return self.ask(host, &local);
            }
        }
        self.remember_host(&file.host);
        self.take(host, &local, Link::new(&file, known), &bytes);
    }

    /// The copy becomes what the machine has, and is shown.
    fn take(&mut self, host: &Host, local: &Path, link: Link, bytes: &[u8]) {
        if let Err(e) = write_copy(local, bytes) {
            self.error = Some(e.to_string());
            return;
        }
        self.kept.links.insert(local.to_path_buf(), link);
        self.save();
        self.show(host, local);
    }

    fn show(&mut self, host: &Host, local: &Path) {
        if let Some(link) = self.kept.links.get(local) {
            host.set_origin(local, Some(link.origin()));
        }
        if let Err(e) = host.open_file(local, None) {
            self.error = Some(e.message);
        }
    }

    /// A click in the list: a folder is entered, a file is copied here.
    fn pick(&mut self, host: &Host, name: &str) {
        let Some((machine, dir)) = self.at.clone() else {
            return;
        };
        if name == ".." {
            return self.browse(&machine, &ssh::parent(&dir));
        }
        let path = ssh::join(&dir, name);
        if self.entries.iter().any(|e| e.name == name && e.is_dir) {
            return self.browse(&machine, &path);
        }
        self.open(
            host,
            RemoteFile {
                host: machine,
                path,
            },
        );
    }

    /// After a save: the copy goes back to the machine it came from, unless
    /// the file changed there since.
    fn send(&mut self, host: &Host, path: &Path) {
        if let Some(link) = self.kept.links.get(path) {
            let known = link.known();
            self.send_over(host, path, &known);
        }
    }

    /// The same, over a file that is `known` (nothing known: whatever it is).
    fn send_over(&mut self, host: &Host, path: &Path, known: &Known) {
        let Some(link) = self.kept.links.get(path).cloned() else {
            return;
        };
        let f = self.french;
        host.notify(format!("{} {}…", t(f, "sending"), link.host));
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) => {
                host.error(e.to_string());
                return;
            }
        };
        let file = link.file();
        match self.runtime.block_on(ssh::upload(&file, bytes, known)) {
            Ok(known) => {
                let link = Link::new(&file, known);
                self.kept.links.insert(path.to_path_buf(), link);
                self.save();
                host.notify(format!("{} {}", t(f, "sent"), file.host));
            }
            Err(Fail::Changed) => self.ask(host, path),
            Err(e) => {
                // What the machine has now is our own half: the next save
                // goes over it.
                if e == Fail::Partial {
                    self.kept
                        .links
                        .insert(path.to_path_buf(), Link::new(&file, Known::default()));
                    self.save();
                }
                host.error(format!("{}: {}", t(f, "send_failed"), e.text(f)));
            }
        }
    }

    /// The copy and the file of the machine both changed: which one is kept
    /// is asked.
    fn ask(&mut self, host: &Host, local: &Path) {
        self.conflict = Some(local.to_path_buf());
        let Some(link) = self.kept.links.get(local) else {
            return;
        };
        let title = t(self.french, "conflict");
        if let Err(e) = host.open_dialog_with(CONFLICT, title, "git-merge", link.origin()) {
            host.error(e.message);
            return;
        }
        host.render(CONFLICT, self.conflict_view());
    }

    fn conflict_view(&self) -> Node {
        let f = self.french;
        column([
            text(t(f, "conflict_text")),
            footer(
                [button(t(f, "cancel"), "cancel")],
                [
                    button(t(f, "take_theirs"), "theirs").button_style(ButtonStyle::Danger),
                    button(t(f, "keep_mine"), "mine").button_style(ButtonStyle::Danger),
                    button(t(f, "merge"), "merge").button_style(ButtonStyle::Primary),
                ],
            ),
        ])
        .spacing(14.0)
    }

    /// What was answered about the copy that is not what the machine has.
    fn settle(&mut self, host: &Host, answer: &str) {
        host.close_tab(CONFLICT);
        let Some(local) = self.conflict.take() else {
            return;
        };
        let Some(link) = self.kept.links.get(&local).cloned() else {
            return;
        };
        if answer == "mine" {
            self.show(host, &local);
            return self.send_over(host, &local, &Known::default());
        }
        if answer == "cancel" {
            return;
        }
        let found = self.download(&link.file());
        let (bytes, known) = match found {
            Ok((_, bytes, known)) => (bytes, known),
            Err(e) => return host.error(e.text(self.french)),
        };
        if answer == "theirs" {
            return self.take(host, &local, Link::new(&link.file(), known), &bytes);
        }
        let f = self.french;
        let here = std::fs::read(&local).unwrap_or_default();
        let marked = merge::marked(&here, &bytes, t(f, "mine"), &link.host);
        let Some(marked) = marked else {
            return host.error(t(f, "no_merge"));
        };
        self.merges.insert(local.clone(), known);
        let tab = format!("merge:{}", local.display());
        if let Err(e) = host.open_merge(&tab, &local, marked, false) {
            host.error(e.message);
        }
    }

    fn view(&self) -> Node {
        let f = self.french;
        let mut rows = vec![
            input("host", &self.host, t(f, "host")).on_submit("go"),
            row([
                input("dir", &self.dir, t(f, "folder")).on_submit("go_dir"),
                // Always on: the panel is not drawn again while a name is
                // typed (it would overwrite what is being typed).
                button(t(f, "go"), "go").button_style(ButtonStyle::Primary),
            ])
            .spacing(6.0),
        ];
        if !self.kept.hosts.is_empty() {
            rows.push(select("recent", self.kept.hosts.clone(), None).placeholder(t(f, "recent")));
        }
        if let Some(e) = &self.error {
            rows.push(text(e.clone()).style(TextStyle::Error));
        }
        if self.at.is_some() {
            let mut items = vec![item("..", "..").icon("\u{f062}")];
            items.extend(self.entries.iter().map(|e| {
                if e.is_dir {
                    item(e.name.clone(), format!("{}/", e.name)).icon("\u{f07b}")
                } else {
                    item(e.name.clone(), e.name.clone()).icon("\u{f15b}")
                }
            }));
            if self.entries.is_empty() {
                rows.push(text(t(f, "empty")).style(TextStyle::Muted));
            }
            rows.push(scroll(list("entries", items)));
        } else if self.error.is_none() {
            rows.push(text(t(f, "hint")).style(TextStyle::Muted));
        }
        column(rows).spacing(8.0)
    }
}

/// Writes a copy, in folders open to their owner only.
fn write_copy(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let mut folders = std::fs::DirBuilder::new();
        folders.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folders, 0o700);
        folders.create(parent)?;
    }
    write_private(path, bytes)
}

/// Writes a file readable by its owner only (copies of private files).
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

impl Plugin for Remote {
    fn initialize(&mut self, host: &Host, params: &InitializeParams) {
        self.data_dir = params.data_dir.clone();
        self.french = params.settings.locale.starts_with("fr");
        self.page.french = self.french;
        self.page.load(&self.data_dir);
        self.kept = std::fs::read_to_string(self.kept_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // Made before 1.2.1, the copies were in folders open to others.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let private = std::fs::Permissions::from_mode(0o700);
            let _ = std::fs::set_permissions(self.data_dir.join("copies"), private);
        }
        // The copies that are gone are forgotten.
        self.kept.links.retain(|local, _| local.is_file());
        self.host = self.kept.hosts.first().cloned().unwrap_or_default();
        // Each copy says where it comes from, in place of its folder.
        for (local, link) in &self.kept.links {
            host.set_origin(local, Some(link.origin()));
        }
    }

    fn command(&mut self, host: &Host, command: &str, _: &Context) {
        if command == "remote.open" {
            host.show_panel(PANEL);
            host.render(PANEL, self.view());
        }
    }

    fn settings_mode(&mut self, host: &Host, draft: bool) {
        self.page.waits = draft;
        if draft {
            host.settings_pending(SETTINGS, self.page.pending());
        }
    }

    fn settings_apply(&mut self, host: &Host, panel: &str) {
        if panel == SETTINGS {
            self.keep_settings(host);
            host.settings_pending(SETTINGS, 0);
        }
    }

    fn settings_cancel(&mut self, host: &Host, panel: &str) {
        if panel == SETTINGS {
            self.page.cancel();
            host.settings_pending(SETTINGS, 0);
            host.render(SETTINGS, self.page.view());
        }
    }

    fn settings_reset(&mut self, host: &Host, panel: &str) {
        if panel == SETTINGS {
            self.page.reset();
            host.settings_pending(SETTINGS, self.page.pending());
            host.render(SETTINGS, self.page.view());
        }
    }

    fn panel_opened(&mut self, host: &Host, panel: &str) {
        if panel == SETTINGS {
            host.render(SETTINGS, self.page.view());
            return;
        }
        if panel == PANEL {
            host.render(PANEL, self.view());
        }
    }

    fn ui_event(&mut self, host: &Host, event: &UiEvent) {
        if event.panel == SETTINGS {
            if self
                .page
                .event(&event.action, event.text().unwrap_or_default())
            {
                if self.page.waits {
                    host.settings_pending(SETTINGS, self.page.pending());
                } else {
                    self.keep_settings(host);
                }
                host.render(SETTINGS, self.page.view());
            }
            return;
        }
        if event.panel == CONFLICT {
            self.settle(host, &event.action);
            host.render(PANEL, self.view());
            return;
        }
        match event.action.as_str() {
            "host" => {
                self.host = event.text().unwrap_or_default().to_string();
                return;
            }
            "dir" => {
                self.dir = event.text().unwrap_or_default().to_string();
                return;
            }
            "recent" => {
                self.host = event.text().unwrap_or_default().to_string();
                self.dir = ".".into();
                self.go(host);
            }
            "go" => {
                // The field sends its text with Enter.
                if let Some(text) = event.text() {
                    self.host = text.to_string();
                }
                self.go(host);
            }
            // Enter in the field of the folder: its text is no machine.
            "go_dir" => {
                if let Some(text) = event.text() {
                    self.dir = text.to_string();
                }
                self.go(host);
            }
            "entries" => {
                if let Some(name) = event.text().map(str::to_string) {
                    self.pick(host, &name);
                }
            }
            _ => return,
        }
        host.render(PANEL, self.view());
    }

    fn file_saved(&mut self, host: &Host, path: &Path) {
        self.send(host, path);
    }

    fn merge_resolved(&mut self, host: &Host, params: &MergeParams) {
        // What was merged goes over what it was merged with.
        if let Some(known) = self.merges.remove(&params.path) {
            self.send_over(host, &params.path, &known);
        }
    }

    fn settings_changed(&mut self, host: &Host, settings: &Settings) {
        self.french = settings.locale.starts_with("fr");
        self.page.french = self.french;
        host.render(SETTINGS, self.page.view());
        host.render(PANEL, self.view());
    }
}

fn main() -> std::io::Result<()> {
    run(Remote::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An editor the plugin runs in: it answers yes to what it is asked,
    /// and remembers what it was told.
    #[cfg(unix)]
    struct Editor {
        to: std::os::unix::net::UnixStream,
        heard: std::sync::mpsc::Receiver<(String, serde_json::Value)>,
    }

    #[cfg(unix)]
    impl Editor {
        fn new(data: &Path) -> Editor {
            use ardoise_plugin::protocol::{read_message, write_message, Message};
            use std::os::unix::net::UnixStream;
            let (to, plugin_in) = UnixStream::pair().unwrap();
            let (plugin_out, from) = UnixStream::pair().unwrap();
            let mut answers = to.try_clone().unwrap();
            let (say, heard) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let input = std::io::BufReader::new(plugin_in);
                ardoise_plugin::run_on(input, Box::new(plugin_out), Remote::new())
            });
            std::thread::spawn(move || {
                let mut from = std::io::BufReader::new(from);
                while let Ok(Some(message)) = read_message(&mut from) {
                    let (method, params) = match message {
                        Message::Request { id, method, params } => {
                            let result = Ok(serde_json::Value::Null);
                            let _ = write_message(&mut answers, &Message::Response { id, result });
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
            let mut editor = Editor { to, heard };
            let hello = serde_json::json!({
                "api": 1, "app_version": "1", "settings": {"locale": "en", "dark": false},
                "workspace": [], "plugin_dir": data, "data_dir": data
            });
            let message = Message::request(1, "initialize", hello);
            write_message(&mut editor.to, &message).unwrap();
            editor
        }

        fn say(&mut self, method: &str, params: serde_json::Value) {
            let message = ardoise_plugin::protocol::Message::notification(method, params);
            ardoise_plugin::protocol::write_message(&mut self.to, &message).unwrap();
        }

        fn does(&mut self, panel: &str, action: &str, value: serde_json::Value) {
            let event = serde_json::json!({"panel": panel, "action": action, "value": value});
            self.say("ui/event", event);
        }

        /// Waits until the plugin says `method` with `text` in it.
        fn hears(&mut self, method: &str, text: &str) -> serde_json::Value {
            let mut said = Vec::new();
            loop {
                match self.heard.recv_timeout(std::time::Duration::from_secs(10)) {
                    Ok((m, params)) if m == method && params.to_string().contains(text) => {
                        return params
                    }
                    Ok(other) => said.push(other),
                    Err(_) => panic!("no {method} with {text} in {said:#?}"),
                }
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn what_changed_here_and_there_is_asked_about_and_nothing_is_lost() {
        use ardoise_plugin::protocol::methods::*;
        use serde_json::json;
        let _guard = ssh::tests::SSH.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ARDOISE_SSH", ssh::tests::fake_ssh(dir.path()));
        let there = dir.path().join("f.txt");
        let write = |path: &Path, text: &str| std::fs::write(path, text).unwrap();
        let read = |path: &Path| std::fs::read_to_string(path).unwrap();
        write(&there, "a\nb\n");
        let mut editor = Editor::new(&dir.path().join("data"));
        std::fs::create_dir(dir.path().join("data")).unwrap();
        let open = |editor: &mut Editor| editor.does(PANEL, "go", json!("me@box:~/f.txt"));
        open(&mut editor);
        let opened = editor.hears(OPEN_FILE, "f.txt");
        let copy = PathBuf::from(opened["path"].as_str().unwrap());
        assert_eq!(read(&copy), "a\nb\n");
        // Saved here, changed there: the question, and nothing written.
        write(&copy, "a\nmine\n");
        write(&there, "a\ntheirs\n");
        editor.say(FILE_SAVED, json!({"path": copy}));
        editor.hears(OPEN_TAB, CONFLICT);
        assert_eq!(read(&there), "a\ntheirs\n");
        // Left for later, then opened again: what is here is still here.
        editor.does(CONFLICT, "cancel", json!(null));
        open(&mut editor);
        editor.hears(OPEN_TAB, CONFLICT);
        assert_eq!(read(&copy), "a\nmine\n");
        // Merged: it goes back over what it was merged with.
        editor.does(CONFLICT, "merge", json!(null));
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
            editor.hears(OPEN_TAB, CONFLICT);
            editor.does(CONFLICT, answer, json!(null));
            editor.hears(OPEN_FILE, "f.txt");
            if answer == "mine" {
                editor.hears(NOTIFY, "Sent to");
            }
            assert_eq!((read(&copy), read(&there)), (text.into(), text.into()));
        }
        // Nothing changed here: opened again, it is what the server has.
        write(&there, "newer\n");
        open(&mut editor);
        editor.hears(OPEN_FILE, "f.txt");
        assert_eq!(read(&copy), "newer\n");
        std::env::remove_var("ARDOISE_SSH");
    }

    #[test]
    #[cfg(unix)]
    fn the_list_is_the_folder_shown_and_an_empty_one_has_a_way_back() {
        let _guard = ssh::tests::SSH.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ARDOISE_SSH", ssh::tests::fake_ssh(dir.path()));
        std::fs::create_dir_all(dir.path().join("top/empty")).unwrap();
        let mut r = Remote::new();
        r.data_dir = dir.path().to_path_buf();
        r.host = "me@box:~/top/empty".into();
        let host = Host::to_writer(std::io::sink());
        r.go(&host);
        let page = serde_json::to_string(&r.view()).unwrap();
        assert!(page.contains(t(false, "empty")) && page.contains("\"..\""));
        // What is being typed is not where the list is.
        r.host = "other".into();
        r.dir = "/nowhere".into();
        r.pick(&host, "..");
        assert_eq!(r.host, "me@box");
        assert_eq!(r.entries.len(), 1);
        // A folder that cannot be listed: the list stays, with the reason.
        std::fs::remove_dir(dir.path().join("top/empty")).unwrap();
        r.pick(&host, "empty");
        std::env::remove_var("ARDOISE_SSH");
        assert!(r.error.is_some());
        assert_eq!(r.entries.len(), 1);
        assert!(r.dir.ends_with("/top"));
    }

    #[test]
    fn go_can_be_pressed_as_soon_as_a_name_is_typed() {
        // Typing does not draw the panel again: the button must already work.
        let page = serde_json::to_string(&Remote::new().view()).unwrap();
        assert!(!page.contains("\"enabled\":false"), "{page}");
    }

    #[test]
    #[cfg(unix)]
    fn enter_in_the_folder_goes_to_it_on_the_same_machine() {
        let _guard = ssh::tests::SSH.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ARDOISE_SSH", ssh::tests::fake_ssh(dir.path()));
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let mut r = Remote::new();
        r.data_dir = dir.path().join("data");
        r.host = "me@box".into();
        let page = serde_json::to_string(&r.view()).unwrap();
        assert!(page.contains("\"submit\":\"go_dir\""), "{page}");
        let event = UiEvent {
            panel: PANEL.into(),
            action: "go_dir".into(),
            value: Some(dir.path().display().to_string().into()),
        };
        r.ui_event(&Host::to_writer(std::io::sink()), &event);
        std::env::remove_var("ARDOISE_SSH");
        assert_eq!((r.error.as_deref(), r.host.as_str()), (None, "me@box"));
        assert!(r.entries.iter().any(|e| e.name == "a.txt"));
    }

    #[test]
    #[cfg(unix)]
    fn a_whole_name_that_is_a_folder_lists_it() {
        let _guard = ssh::tests::SSH.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ARDOISE_SSH", ssh::tests::fake_ssh(dir.path()));
        let folder = dir.path().join("srv");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "x").unwrap();
        let mut r = Remote::new();
        r.data_dir = dir.path().to_path_buf();
        r.host = format!("me@box:{}/", folder.display());
        let file = r.connect().expect("a whole name");
        r.open(&Host::to_writer(std::io::sink()), file);
        std::env::remove_var("ARDOISE_SSH");
        assert_eq!(r.error, None);
        assert_eq!(r.host, "me@box");
        assert_eq!(r.entries.len(), 1);
        assert_eq!(r.entries[0].name, "a.txt");
    }

    #[test]
    fn what_is_kept_survives_a_restart_and_gone_copies_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("a.txt");
        std::fs::write(&copy, "x").unwrap();
        let mut r = Remote::new();
        r.data_dir = dir.path().to_path_buf();
        r.kept.links.insert(
            copy.clone(),
            Link {
                host: "me@box".into(),
                path: "/a.txt".into(),
                date: Some(5),
                sum: None,
            },
        );
        r.kept.links.insert(
            dir.path().join("gone"),
            Link {
                host: "me@box".into(),
                path: "/b".into(),
                date: None,
                sum: None,
            },
        );
        r.remember_host("me@box");
        r.remember_host("other");
        r.remember_host("me@box");
        assert_eq!(
            r.kept.hosts,
            vec!["me@box".to_string(), "other".to_string()]
        );
        let mut again = Remote::new();
        again.kept =
            serde_json::from_str(&std::fs::read_to_string(r.kept_file()).unwrap()).unwrap();
        again.kept.links.retain(|local, _| local.is_file());
        assert_eq!(again.kept.links.len(), 1);
        assert_eq!(again.kept.links[&copy].date, Some(5));
    }

    #[test]
    fn each_copy_says_where_it_comes_from_once_the_plugin_starts() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct Shared(Arc<Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().write(buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("a.txt");
        std::fs::write(&copy, "x").unwrap();
        let mut r = Remote::new();
        r.data_dir = dir.path().to_path_buf();
        r.kept.links.insert(
            copy.clone(),
            Link {
                host: "me@box".into(),
                path: "/srv/a.txt".into(),
                date: None,
                sum: None,
            },
        );
        r.remember_host("me@box");
        let out = Shared::default();
        let host = Host::to_writer(out.clone());
        let mut again = Remote::new();
        again.initialize(
            &host,
            &serde_json::from_value(serde_json::json!({
                "api": 1, "app_version": "1", "settings": {"locale": "en", "dark": false},
                "workspace": [], "plugin_dir": dir.path(), "data_dir": dir.path()
            }))
            .unwrap(),
        );
        let bytes = out.0.lock().unwrap().clone();
        let said = ardoise_plugin::protocol::read_message(&mut std::io::BufReader::new(&bytes[..]))
            .unwrap()
            .unwrap();
        let text = format!("{said:?}");
        assert!(text.contains("editor/setOrigin"), "{text}");
        assert!(text.contains("me@box:/srv/a.txt"), "{text}");
    }

    #[test]
    fn a_bad_machine_name_is_said_without_trying() {
        let mut r = Remote::new();
        r.host = "-oProxyCommand=evil".into();
        assert_eq!(r.connect(), None);
        assert_eq!(r.error.as_deref(), Some(t(false, "bad_host")));
        let page = serde_json::to_string(&r.view()).unwrap();
        assert!(page.contains("user@host"));
    }
}
