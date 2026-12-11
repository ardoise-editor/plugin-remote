//! What the plugin does: each thing on a thread of its own, that the user
//! can give up; the state is drawn again when it changed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ardoise_plugin::Host;
use serde::{Deserialize, Serialize};

use crate::askpass::{Kind, Question};
use crate::conn::{Conn, Job};
use crate::console::{Session, OUTPUT};
use crate::files::Files;
use crate::machines::{self, Machine};
use crate::ssh::{self, Entry, Fail, Found, Known, Over, RemoteFile};
use crate::text::t;
use crate::{merge, secrets, settings, ui};

pub const PANEL: &str = "remote";
pub const TERMINAL: &str = "terminal";
/// The dialogs: a file that is not the same here and there, a question of
/// `ssh`, a machine, a name.
pub const CONFLICT: &str = "conflict";
pub const ASK: &str = "ask";
pub const MACHINE: &str = "machine";
pub const NAME: &str = "name";

/// A local copy and the remote file it goes back to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// The key of the machine.
    pub host: String,
    pub path: String,
    /// When the remote file was last changed, as of the last copy.
    #[serde(default)]
    pub date: Option<u64>,
    /// What its bytes added up to then (`cksum`).
    #[serde(default)]
    pub sum: Option<String>,
    /// When its tab was closed (none: it is open, or was never told).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<u64>,
}

impl Link {
    pub fn new(file: &RemoteFile, known: Known) -> Link {
        Link {
            host: file.host.clone(),
            path: file.path.clone(),
            date: known.date,
            sum: known.sum,
            closed: None,
        }
    }

    fn file(&self) -> RemoteFile {
        RemoteFile {
            host: self.host.clone(),
            path: self.path.clone(),
        }
    }

    fn over(&self) -> Over {
        if self.sum.is_none() && self.date.is_none() {
            return Over::Anything;
        }
        Over::This(Known {
            sum: self.sum.clone(),
            date: self.date,
        })
    }

    /// Whether the copy is what the machine had: nothing is lost with it.
    fn sent(&self, local: &Path) -> bool {
        self.sum.is_some() && std::fs::read(local).ok().map(|b| ssh::sum(&b)) == self.sum
    }
}

/// A folder of a machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub machine: String,
    pub dir: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Name,
    Date,
    Size,
}

/// What the plugin keeps. No password is in it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    /// The machines typed, the last one first.
    pub hosts: Vec<String>,
    pub links: BTreeMap<PathBuf, Link>,
    /// The machines written down.
    pub machines: Vec<Machine>,
    pub favorites: Vec<Place>,
    /// The names of the passwords that are in the keychain.
    pub accounts: Vec<String>,
    /// Whether the files whose name begins with a dot are left out.
    pub no_dots: bool,
    pub sort: Sort,
}

/// What a thing under way is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// Going somewhere, or opening: the last one asked is the one wanted.
    Go,
    /// Sending back, copying, deleting.
    Do,
}

pub struct Running {
    pub id: u64,
    what: What,
    pub label: String,
    pub job: Arc<Job>,
    since: Instant,
}

impl Running {
    /// What is done at once is not shown.
    pub fn shown(&self) -> bool {
        self.since.elapsed() > Duration::from_millis(250)
    }
}

/// A question that waits for its answer.
pub struct Asked {
    pub question: Question,
    reply: Sender<Option<String>>,
}

/// The form of a machine.
#[derive(Debug, Clone, Default)]
pub struct Form {
    pub machine: Machine,
    pub address: String,
    pub port: String,
    pub error: bool,
}

/// What a name is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Naming {
    File,
    Folder,
    /// The name it has.
    Rename(String),
}

#[derive(Debug, Clone)]
pub struct NameForm {
    pub naming: Naming,
    pub place: Place,
    pub name: String,
    pub error: Option<String>,
}

/// What a search found.
pub struct Results {
    pub text: String,
    pub found: Vec<Found>,
}

pub struct Terminal {
    pub title: String,
    pub session: Arc<Session>,
}

#[derive(Default)]
pub struct State {
    pub data_dir: PathBuf,
    /// The folder of the sockets of the connections.
    sockets: PathBuf,
    pub kept: Kept,
    /// The names of `~/.ssh/config`.
    pub config: Vec<String>,
    conns: HashMap<String, Arc<Conn>>,
    /// One connection at a time for each machine.
    gates: HashMap<String, Arc<Mutex<()>>>,
    pub panel_shown: bool,
    pub terminal_shown: bool,
    /// The address being typed.
    pub typed: String,
    /// The folder whose entries are shown.
    pub at: Option<Place>,
    pub entries: Vec<Entry>,
    /// What is typed over the list.
    pub filter: String,
    /// The path is being typed.
    pub path: Option<String>,
    pub results: Option<Results>,
    pub error: Option<String>,
    pub jobs: Vec<Running>,
    next_job: u64,
    /// The copies going back, and whether they were saved again meanwhile.
    sending: HashMap<PathBuf, bool>,
    /// The copy the question is about.
    conflict: Option<PathBuf>,
    /// The copies being merged, with what the machine had.
    merges: BTreeMap<PathBuf, Known>,
    pub asked: Vec<Asked>,
    pub answer: String,
    pub remember: bool,
    /// The kept passwords given during this connection, for each machine.
    given: HashMap<String, HashSet<String>>,
    /// Those to keep if they open the door: the name and the password.
    to_keep: HashMap<String, HashMap<String, String>>,
    pub form: Option<Form>,
    pub naming: Option<NameForm>,
    pub terminals: Vec<Terminal>,
    pub terminal: usize,
}

impl State {
    /// The machine of a key.
    pub fn machine(&self, key: &str) -> Machine {
        let written = self.kept.machines.iter().find(|m| m.id == key);
        written.cloned().unwrap_or_else(|| Machine::typed(key))
    }

    pub fn connected(&self, key: &str) -> bool {
        self.conns.get(key).is_some_and(|c| c.alive())
    }

    /// Whether the machine shown lets the user in its shell.
    pub fn shell(&self) -> bool {
        let conn = self.at.as_ref().and_then(|at| self.conns.get(&at.machine));
        conn.is_none_or(|c| *c.shell.get().unwrap_or(&true))
    }

    /// The entries to show: those the filter keeps, in their order.
    pub fn listed(&self) -> Vec<&Entry> {
        let filter = self.filter.trim().to_lowercase();
        let mut listed: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| !(self.kept.no_dots && e.name.starts_with('.')))
            .filter(|e| e.name.to_lowercase().contains(&filter))
            .collect();
        match self.kept.sort {
            Sort::Name => {}
            Sort::Date => listed.sort_by_key(|e| (!e.is_dir, std::cmp::Reverse(e.date))),
            Sort::Size => listed.sort_by_key(|e| (!e.is_dir, std::cmp::Reverse(e.size))),
        }
        listed
    }

    fn save(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.kept) {
            // Whole or not at all: it says where the copies go back to.
            let file = self.data_dir.join("remote.json");
            let new = file.with_extension("json.new");
            if write_private(&new, json.as_bytes()).is_ok() {
                let _ = std::fs::rename(new, file);
            }
        }
    }

    /// `host:/path`, as the editor shows where a copy comes from.
    fn origin(&self, link: &Link) -> String {
        format!("{}:{}", self.machine(&link.host).label(), link.path)
    }

    /// Forgets a copy and deletes it, if nothing is lost with it.
    fn drop_copy(&mut self, local: &Path) -> bool {
        let sent = self.kept.links.get(local).is_some_and(|l| l.sent(local));
        if sent && std::fs::remove_file(local).is_ok() {
            self.kept.links.remove(local);
            // The folders it leaves empty go with it.
            let top = self.data_dir.join("copies");
            let mut folder = local.parent();
            while let Some(dir) = folder.filter(|d| **d != *top && d.starts_with(&top)) {
                if std::fs::remove_dir(dir).is_err() {
                    break;
                }
                folder = dir.parent();
            }
            return true;
        }
        false
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes a copy, in folders open to their owner only.
fn write_copy(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let mut folders = std::fs::DirBuilder::new();
        folders.recursive(true);
        std::os::unix::fs::DirBuilderExt::mode(&mut folders, 0o700);
        folders.create(parent)?;
    }
    write_private(path, bytes)
}

/// Writes a file readable by its owner only.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    options.open(path)?.write_all(bytes)
}

#[derive(Clone)]
pub struct App {
    state: Arc<Mutex<State>>,
    pub host: Host,
}

impl App {
    pub fn new(host: Host) -> App {
        App {
            state: Arc::default(),
            host,
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads what was kept and listens to the questions of `ssh`.
    pub fn start(&self, data_dir: &Path) {
        // Made before 1.2.1, the copies were in folders open to others.
        use std::os::unix::fs::PermissionsExt;
        let private = std::fs::Permissions::from_mode(0o700);
        let _ = std::fs::set_permissions(data_dir.join("copies"), private);
        let origins: Vec<(PathBuf, String)> = {
            let mut state = self.lock();
            state.data_dir = data_dir.to_path_buf();
            state.kept = std::fs::read_to_string(data_dir.join("remote.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            state.config = machines::of_config();
            // The copies that are gone are forgotten, the old ones go.
            state.kept.links.retain(|local, _| local.is_file());
            let keep = settings::value(3) * 24 * 3600;
            let old: Vec<PathBuf> = state
                .kept
                .links
                .iter()
                .filter(|(_, l)| l.closed.is_some_and(|c| c + keep <= now()))
                .map(|(local, _)| local.clone())
                .collect();
            let mut dropped = false;
            for local in old {
                dropped |= state.drop_copy(&local);
            }
            if dropped {
                state.save();
            }
            let links = state.kept.links.iter();
            links.map(|(l, k)| (l.clone(), state.origin(k))).collect()
        };
        // Each copy says where it comes from, in place of its folder.
        for (local, origin) in origins {
            self.host.set_origin(local, Some(origin));
        }
        let app = self.clone();
        let listening = crate::conn::sockets_dir().and_then(|dir| {
            crate::askpass::listen(&dir.join("ask"), move |q| app.answer(q))?;
            Ok(dir)
        });
        match listening {
            Ok(dir) => self.lock().sockets = dir,
            Err(e) => self.host.error(format!("ssh: {e}")),
        }
    }

    /// The connections end with the plugin.
    pub fn stop(&self) {
        let (conns, terminals, sockets) = {
            let mut state = self.lock();
            for running in &state.jobs {
                running.job.stop();
            }
            (
                std::mem::take(&mut state.conns),
                std::mem::take(&mut state.terminals),
                std::mem::take(&mut state.sockets),
            )
        };
        drop(terminals);
        drop(conns);
        if !sockets.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(sockets);
        }
    }

    pub fn draw(&self) {
        let state = self.lock();
        if state.panel_shown {
            self.host.render(PANEL, ui::panel(&state));
        }
    }

    /// Changes the state and draws it.
    pub fn change(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        self.draw();
    }

    // ── What is under way ─────────────────────────────────────────────

    /// Does `work` on a thread of its own. What goes somewhere takes the
    /// place of what was going elsewhere.
    fn work(
        &self,
        what: What,
        label: String,
        work: impl FnOnce(&App, &Job) -> Result<(), Fail> + Send + 'static,
    ) {
        let job = Arc::new(Job::default());
        let id = {
            let mut state = self.lock();
            if what == What::Go {
                for other in state.jobs.iter().filter(|j| j.what == What::Go) {
                    other.job.stop();
                }
                state.jobs.retain(|j| j.what != What::Go);
                state.error = None;
            }
            state.next_job += 1;
            let id = state.next_job;
            state.jobs.push(Running {
                id,
                what,
                label,
                job: job.clone(),
                since: Instant::now(),
            });
            id
        };
        self.draw();
        self.follow(id, job.clone());
        let app = self.clone();
        std::thread::spawn(move || {
            let done = work(&app, &job);
            let mut state = app.lock();
            state.jobs.retain(|j| j.id != id);
            // What was given up has nothing to say.
            if let Err(e) = done {
                if !job.stopped() {
                    if what == What::Do {
                        app.host.error(e.text());
                    }
                    state.error = Some(e.text());
                }
            }
            drop(state);
            app.draw();
        });
    }

    /// Draws how far it is, while it lasts.
    fn follow(&self, id: u64, job: Arc<Job>) {
        let app = self.clone();
        std::thread::spawn(move || {
            let mut last = None;
            loop {
                std::thread::sleep(Duration::from_millis(300));
                if !app.lock().jobs.iter().any(|j| j.id == id) {
                    return;
                }
                let bytes = Some(job.bytes.load(Ordering::Relaxed));
                if bytes != last {
                    last = bytes;
                    app.draw();
                }
            }
        });
    }

    pub fn give_up(&self, id: u64) {
        let mut state = self.lock();
        if let Some(at) = state.jobs.iter().position(|j| j.id == id) {
            state.jobs.remove(at).job.stop();
        }
        drop(state);
        self.draw();
    }

    // ── Connections ───────────────────────────────────────────────────

    /// The connection to a machine, opened if it is not.
    fn conn(&self, key: &str, job: &Job) -> Result<Arc<Conn>, Fail> {
        let gate = self
            .lock()
            .gates
            .entry(key.to_string())
            .or_default()
            .clone();
        let _one = loop {
            match gate.try_lock() {
                Ok(one) => break one,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) if job.stopped() => {
                    return Err(Fail::Stopped)
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let (machine, sockets) = {
            let mut state = self.lock();
            if let Some(conn) = state.conns.get(key).filter(|c| c.alive()) {
                return Ok(conn.clone());
            }
            state.conns.remove(key);
            state.given.remove(key);
            state.to_keep.remove(key);
            (state.machine(key), state.sockets.clone())
        };
        let conn = Conn::open(&machine, &sockets, job);
        self.drop_questions(key);
        let conn = conn?;
        self.keep_passwords(key);
        Files { conn: &conn, job }.look()?;
        self.lock().conns.insert(key.to_string(), conn.clone());
        Ok(conn)
    }

    /// Does something with the files of a machine. What only reads is tried
    /// again if the connection had ended (a computer that slept).
    fn with<T>(
        &self,
        key: &str,
        job: &Job,
        reads: bool,
        f: impl Fn(Files) -> Result<T, Fail>,
    ) -> Result<T, Fail> {
        let conn = self.conn(key, job)?;
        let done = f(Files { conn: &conn, job });
        if done.is_err() && reads && !job.stopped() && !conn.alive() {
            let conn = self.conn(key, job)?;
            return f(Files { conn: &conn, job });
        }
        done
    }

    pub fn disconnect(&self, key: &str) {
        let conn = {
            let mut state = self.lock();
            if state.at.as_ref().is_some_and(|at| at.machine == key) {
                leave(&mut state);
            }
            state.conns.remove(key)
        };
        // Ending it waits for ssh: not with the state held.
        drop(conn);
        self.draw();
    }

    // ── The questions of ssh ──────────────────────────────────────────

    /// What to answer to a question: a password that was kept (once: asked
    /// again, it was not the right one), else what the user says.
    fn answer(&self, question: Question) -> Option<String> {
        if question.kind() == Kind::Notice {
            self.host.notify(question.prompt.trim());
            return Some(String::new());
        }
        if let Some(account) = question.account() {
            let (kept, first) = {
                let mut state = self.lock();
                let kept = state.kept.accounts.contains(&account);
                let given = state.given.entry(question.machine.clone()).or_default();
                (kept, kept && given.insert(account.clone()))
            };
            if first {
                if let Some(secret) = secrets::get(&account) {
                    return Some(secret);
                }
            } else if kept {
                self.forget_password(&account);
            }
        }
        let (reply, answer) = std::sync::mpsc::channel();
        let first = {
            let mut state = self.lock();
            state.asked.push(Asked { question, reply });
            state.asked.len() == 1
        };
        if first {
            self.show_question();
        }
        answer.recv().ok().flatten()
    }

    fn show_question(&self) {
        let (title, icon, label) = {
            let mut state = self.lock();
            state.answer.clear();
            state.remember = false;
            let Some(asked) = state.asked.first() else {
                return;
            };
            let (title, icon) = match asked.question.kind() {
                Kind::NewMachine => ("new_machine", "shield-check"),
                Kind::Password => ("password", "key-round"),
                Kind::Passphrase => ("passphrase", "key-round"),
                _ => ("question", "circle-help"),
            };
            let label = state.machine(&asked.question.machine).label().to_string();
            (t(title), icon, label)
        };
        if let Err(e) = self.host.open_dialog_with(ASK, title, icon, label) {
            self.host.error(e.message);
            self.reply(None);
            return;
        }
        self.draw_question();
    }

    pub fn draw_question(&self) {
        let state = self.lock();
        if let Some(asked) = state.asked.first() {
            let node = ui::question(&asked.question, &state.answer, state.remember);
            self.host.render(ASK, node);
        }
    }

    /// The user said yes (`Some`) or no to the question shown.
    pub fn reply(&self, answer: Option<String>) {
        let more = {
            let mut state = self.lock();
            if state.asked.is_empty() {
                return;
            }
            let asked = state.asked.remove(0);
            state.answer.clear();
            if let (Some(secret), Some(account), true) =
                (&answer, asked.question.account(), state.remember)
            {
                let keep = state.to_keep.entry(asked.question.machine.clone());
                keep.or_default().insert(account, secret.clone());
            }
            let _ = asked.reply.send(answer);
            !state.asked.is_empty()
        };
        self.host.close_tab(ASK);
        if more {
            // From a thread: the dialog that closes is heard of first.
            let app = self.clone();
            std::thread::spawn(move || app.show_question());
        }
    }

    /// Its connection is over, one way or the other: what it asks is not
    /// asked any more.
    fn drop_questions(&self, key: &str) {
        let shown = {
            let mut state = self.lock();
            let first = state.asked.first();
            let shown = first.is_some_and(|a| a.question.machine == key);
            let mut at = 0;
            state.asked.retain(|a| {
                at += 1;
                // The one shown is answered as if by the user.
                a.question.machine != key || (shown && at == 1)
            });
            shown
        };
        if shown {
            self.reply(None);
        }
    }

    /// The door opened: the passwords it was asked to keep are kept.
    fn keep_passwords(&self, key: &str) {
        let keep = self.lock().to_keep.remove(key).unwrap_or_default();
        for (account, secret) in keep {
            if secrets::set(&account, &secret) {
                let mut state = self.lock();
                state.kept.accounts.retain(|a| *a != account);
                state.kept.accounts.push(account);
                state.save();
            } else {
                self.host.error(t("no_keychain"));
            }
        }
    }

    fn forget_password(&self, account: &str) {
        secrets::delete(account);
        let mut state = self.lock();
        state.kept.accounts.retain(|a| a != account);
        state.save();
    }

    /// Forgets the passwords kept for a machine, or all of them.
    pub fn forget_passwords(&self, key: Option<&str>) {
        let of = key.map(|key| format!("{key} | "));
        let accounts = self.lock().kept.accounts.clone();
        for account in accounts {
            if of.as_ref().is_none_or(|of| account.starts_with(of)) {
                self.forget_password(&account);
            }
        }
    }

    // ── Going somewhere ───────────────────────────────────────────────

    /// Goes to what was typed: a machine, or a file or a folder of one.
    pub fn go_typed(&self) {
        let typed = self.lock().typed.clone();
        match ssh::split(&typed) {
            Some((machine, Some(path))) => self.open(machine, path, None),
            Some((machine, None)) => self.go_machine(&machine),
            None => self.change(|s| s.error = Some(Fail::BadHost.text())),
        }
    }

    /// Goes to the first folder of a machine.
    pub fn go_machine(&self, key: &str) {
        let dir = match self.lock().machine(key).dir {
            dir if dir.trim().is_empty() => "~".to_string(),
            dir => dir.trim().to_string(),
        };
        self.go(Place {
            machine: key.to_string(),
            dir,
        });
    }

    fn going(&self, key: &str) -> String {
        let state = self.lock();
        let what = if state.connected(key) {
            "loading"
        } else {
            "connecting"
        };
        format!("{} {}…", t(what), state.machine(key).label())
    }

    /// Lists a folder; what was listed stays if it cannot be.
    pub fn go(&self, place: Place) {
        self.work(What::Go, self.going(&place.machine), move |app, job| {
            app.browse(job, &place)
        });
    }

    fn browse(&self, job: &Job, place: &Place) -> Result<(), Fail> {
        let (dir, entries) = self.with(&place.machine, job, true, |f| f.list(&place.dir))?;
        if job.stopped() {
            return Err(Fail::Stopped);
        }
        let mut state = self.lock();
        let at = Place {
            machine: place.machine.clone(),
            dir,
        };
        if state.at.as_ref() != Some(&at) {
            state.filter.clear();
        }
        state.results = None;
        state.path = None;
        state.entries = entries;
        remember(&mut state, &at.machine);
        state.at = Some(at);
        state.save();
        Ok(())
    }

    /// Lists again the folder shown, if it is this one.
    fn again(&self, job: &Job, place: &Place) {
        if self.lock().at.as_ref() == Some(place) {
            if let Ok((_, entries)) = self.with(&place.machine, job, true, |f| f.list(&place.dir)) {
                let mut state = self.lock();
                if state.at.as_ref() == Some(place) {
                    state.entries = entries;
                }
            }
        }
    }

    pub fn home(&self) {
        self.change(|state| {
            for running in state.jobs.iter().filter(|j| j.what == What::Go) {
                running.job.stop();
            }
            state.jobs.retain(|j| j.what != What::Go);
            state.config = machines::of_config();
            leave(state);
        });
    }

    /// The folder shown, with the path of something in it.
    fn inside(&self, name: &str) -> Option<(Place, String)> {
        let at = self.lock().at.clone()?;
        let path = match name {
            ".." => ssh::parent(&at.dir),
            _ => ssh::join(&at.dir, name),
        };
        Some((at, path))
    }

    /// A click in the list: a folder is entered, a file opened.
    pub fn pick(&self, name: &str) {
        let Some((at, path)) = self.inside(name) else {
            return;
        };
        let folder = {
            let state = self.lock();
            name == ".." || state.entries.iter().any(|e| e.name == name && e.is_dir)
        };
        if folder {
            self.go(Place {
                machine: at.machine,
                dir: path,
            });
        } else {
            self.open(at.machine, path, None);
        }
    }

    /// A click on something found.
    pub fn pick_found(&self, at: usize) {
        let state = self.lock();
        let found = state.results.as_ref().and_then(|r| r.found.get(at));
        let (Some(place), Some(found)) = (state.at.clone(), found.cloned()) else {
            return;
        };
        drop(state);
        let path = ssh::join(&place.dir, &found.path);
        if found.is_dir {
            self.go(Place {
                machine: place.machine,
                dir: path,
            });
        } else {
            self.open(place.machine, path, found.line.map(|(n, _)| n));
        }
    }

    /// Looks for what is typed over the list, under the folder shown: in the
    /// names, or in the files.
    pub fn search(&self, inside: bool) {
        let (place, text) = {
            let state = self.lock();
            (state.at.clone(), state.filter.trim().to_string())
        };
        let Some(place) = place.filter(|_| !text.is_empty()) else {
            return;
        };
        self.work(What::Go, format!("{} {text}…", t("searching")), {
            move |app, job| {
                let found = app.with(&place.machine, job, true, |f| {
                    if inside {
                        f.grep(&place.dir, &text)
                    } else {
                        f.find(&place.dir, &text)
                    }
                })?;
                let mut state = app.lock();
                if state.at.as_ref() == Some(&place) && !job.stopped() {
                    state.results = Some(Results { text, found });
                }
                Ok(())
            }
        });
    }

    // ── Files opened ──────────────────────────────────────────────────

    /// Copies a file here and opens the copy; a folder is listed.
    pub fn open(&self, machine: String, path: String, line: Option<usize>) {
        self.work(What::Go, self.going(&machine), move |app, job| {
            let limit = settings::value(0) as usize * 1024 * 1024;
            let read = app.with(&machine, job, true, |f| f.read(&path, limit));
            let (path, bytes, known) = match read {
                Ok(found) => found,
                Err(Fail::Folder) => return app.browse(job, &Place { machine, dir: path }),
                Err(e) => return Err(e),
            };
            if job.stopped() {
                return Err(Fail::Stopped);
            }
            let file = RemoteFile {
                host: machine,
                path,
            };
            let mut state = app.lock();
            remember(&mut state, &file.host);
            let local = ssh::local_copy(&state.data_dir.join("copies"), &file);
            // What was changed here and did not go back is not written over.
            let unsent = match (state.kept.links.get(&local), std::fs::read(&local)) {
                (Some(link), Ok(here)) => here != bytes && link.sum != Some(ssh::sum(&here)),
                _ => false,
            };
            drop(state);
            if unsent {
                app.ask(&local);
                return Ok(());
            }
            app.take(&local, Link::new(&file, known), &bytes, line)
        });
    }

    /// The copy becomes what the machine has, and is shown.
    fn take(
        &self,
        local: &Path,
        link: Link,
        bytes: &[u8],
        line: Option<usize>,
    ) -> Result<(), Fail> {
        let said = |e: std::io::Error| Fail::Said(format!("{}: {e}", local.display()));
        write_copy(local, bytes).map_err(said)?;
        {
            let mut state = self.lock();
            state.kept.links.insert(local.to_path_buf(), link);
            state.save();
        }
        self.show(local, line)
    }

    fn show(&self, local: &Path, line: Option<usize>) -> Result<(), Fail> {
        let origin = {
            let state = self.lock();
            state.kept.links.get(local).map(|l| state.origin(l))
        };
        self.host.set_origin(local, origin);
        let opened = self.host.open_file(local, line);
        opened.map_err(|e| Fail::Said(e.message))
    }

    /// A copy was opened or closed. Once closed, one that went back is kept
    /// as long as the settings say.
    pub fn opened(&self, local: &Path, open: bool) {
        let mut state = self.lock();
        let Some(link) = state.kept.links.get_mut(local) else {
            return;
        };
        let closed = (!open).then(now);
        if link.closed.is_some() != closed.is_some() {
            link.closed = closed;
            // One going back is dropped once it is there (see `send`).
            let going = state.sending.contains_key(local);
            if !open && settings::value(3) == 0 && !going {
                state.drop_copy(local);
            }
            state.save();
        }
    }

    /// The copies that can go: closed, and the same as on their machine.
    pub fn drop_copies(&self) -> usize {
        let mut state = self.lock();
        let locals: Vec<PathBuf> = state
            .kept
            .links
            .iter()
            .filter(|(_, l)| l.closed.is_some())
            .map(|(local, _)| local.clone())
            .collect();
        let dropped = locals.iter().filter(|l| state.drop_copy(l)).count();
        state.save();
        dropped
    }

    /// After a save: the copy goes back to the machine it came from, unless
    /// the file changed there since.
    pub fn saved(&self, local: &Path) {
        let over = self.lock().kept.links.get(local).map(Link::over);
        if let Some(over) = over {
            self.send(local, over);
        }
    }

    fn send(&self, local: &Path, over: Over) {
        let label = {
            let mut state = self.lock();
            let Some(link) = state.kept.links.get(local) else {
                return;
            };
            let label = format!("{} {}…", t("sending"), state.machine(&link.host).label());
            // Saved again while it goes: it goes again after.
            if let Some(again) = state.sending.get_mut(local) {
                *again = true;
                return;
            }
            state.sending.insert(local.to_path_buf(), false);
            label
        };
        self.host.notify(label.clone());
        let local = local.to_path_buf();
        self.work(What::Do, label, move |app, job| {
            let mut over = over;
            let done = loop {
                let done = app.send_once(job, &local, &over);
                let mut state = app.lock();
                let again = state.sending.get_mut(&local).map(std::mem::take);
                if again != Some(true) || done.is_err() {
                    state.sending.remove(&local);
                    // Closed meanwhile.
                    let link = state.kept.links.get(&local);
                    let closed = link.is_some_and(|l| l.closed.is_some());
                    if closed && settings::value(3) == 0 && state.drop_copy(&local) {
                        state.save();
                    }
                    break done;
                }
                let link = state.kept.links.get(&local);
                over = link.map_or(Over::Anything, Link::over);
            };
            match done {
                Err(Fail::Changed) => {
                    app.ask(&local);
                    Ok(())
                }
                Err(Fail::Stopped) => Err(Fail::Stopped),
                Err(e) => Err(Fail::Said(format!("{}: {}", t("send_failed"), e.text()))),
                Ok(()) => Ok(()),
            }
        });
    }

    fn send_once(&self, job: &Job, local: &Path, over: &Over) -> Result<(), Fail> {
        let Some(link) = self.lock().kept.links.get(local).cloned() else {
            return Ok(());
        };
        let said = |e: std::io::Error| Fail::Said(format!("{}: {e}", local.display()));
        let bytes = std::fs::read(local).map_err(said)?;
        let sent = self.with(&link.host, job, false, |f| {
            f.write(&link.path, &bytes, over)
        });
        let known = match sent {
            // What the machine has now is our own half: the next save goes
            // over it.
            Err(Fail::Partial) => None,
            other => Some(other?),
        };
        let partial = known.is_none();
        let label = {
            let mut state = self.lock();
            if let Some(kept) = state.kept.links.get_mut(local) {
                let known = known.unwrap_or_default();
                (kept.sum, kept.date) = (known.sum, known.date);
            }
            state.save();
            state.machine(&link.host).label().to_string()
        };
        if partial {
            return Err(Fail::Partial);
        }
        self.host.notify(format!("{} {label}", t("sent")));
        Ok(())
    }

    /// The copy and the file of the machine both changed: which one is kept
    /// is asked.
    fn ask(&self, local: &Path) {
        let origin = {
            let mut state = self.lock();
            let Some(link) = state.kept.links.get(local) else {
                return;
            };
            let origin = state.origin(link);
            state.conflict = Some(local.to_path_buf());
            origin
        };
        let title = t("conflict");
        let opened = self
            .host
            .open_dialog_with(CONFLICT, title, "git-merge", origin);
        match opened {
            Ok(()) => self.host.render(CONFLICT, ui::conflict()),
            Err(e) => self.host.error(e.message),
        }
    }

    /// What was answered about the copy that is not what the machine has.
    pub fn settle(&self, answer: &str) {
        self.host.close_tab(CONFLICT);
        let (local, link) = {
            let mut state = self.lock();
            let Some(local) = state.conflict.take() else {
                return;
            };
            let Some(link) = state.kept.links.get(&local).cloned() else {
                return;
            };
            (local, link)
        };
        let theirs = match answer {
            "mine" => {
                let app = self.clone();
                std::thread::spawn(move || {
                    let _ = app.show(&local, None);
                    app.send(&local, Over::Anything);
                });
                return;
            }
            "theirs" => true,
            "merge" => false,
            _ => return,
        };
        self.work(What::Do, self.going(&link.host), move |app, job| {
            let limit = settings::value(0) as usize * 1024 * 1024;
            let (_, bytes, known) =
                app.with(&link.host, job, true, |f| f.read(&link.path, limit))?;
            if theirs {
                return app.take(&local, Link::new(&link.file(), known), &bytes, None);
            }
            let here = std::fs::read(&local).unwrap_or_default();
            let name = app.lock().machine(&link.host).label().to_string();
            let marked = merge::marked(&here, &bytes, t("mine"), &name);
            let marked = marked.ok_or_else(|| Fail::Said(t("no_merge").to_string()))?;
            app.lock().merges.insert(local.clone(), known);
            let tab = format!("merge:{}", local.display());
            let opened = app.host.open_merge(&tab, &local, marked, false);
            opened.map_err(|e| Fail::Said(e.message))
        });
    }

    /// What was merged goes over what it was merged with.
    pub fn merged(&self, local: &Path) {
        let known = self.lock().merges.remove(local);
        if let Some(known) = known {
            self.send(local, Over::This(known));
        }
    }

    // ── Files of the list ─────────────────────────────────────────────

    /// Does something in the folder shown, then lists it again.
    fn act(
        &self,
        label: String,
        place: Place,
        act: impl Fn(Files) -> Result<(), Fail> + Send + 'static,
    ) {
        self.work(What::Do, label, move |app, job| {
            let done = app.with(&place.machine, job, false, act);
            app.again(job, &place);
            done
        });
    }

    /// Asks a name: for a new file or folder, or for one that has one.
    pub fn ask_name(&self, naming: Naming) {
        let Some(place) = self.lock().at.clone() else {
            return;
        };
        let (title, icon, name) = match &naming {
            Naming::File => ("new_file", "file-plus", String::new()),
            Naming::Folder => ("new_folder", "folder-plus", String::new()),
            Naming::Rename(name) => ("rename", "pencil", name.clone()),
        };
        let subtitle = place.dir.clone();
        let form = NameForm {
            naming,
            place,
            name,
            error: None,
        };
        self.lock().naming = Some(form);
        let opened = self.host.open_dialog_with(NAME, t(title), icon, subtitle);
        match opened {
            Ok(()) => self.draw_name(),
            Err(e) => self.host.error(e.message),
        }
    }

    pub fn draw_name(&self) {
        if let Some(form) = &self.lock().naming {
            self.host.render(NAME, ui::name(form));
        }
    }

    pub fn named(&self) {
        let form = {
            let mut state = self.lock();
            let Some(form) = &mut state.naming else {
                return;
            };
            let name = form.name.trim();
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                form.error = Some(t("bad_name").to_string());
                None
            } else {
                state.naming.take()
            }
        };
        let Some(form) = form else {
            return self.draw_name();
        };
        self.host.close_tab(NAME);
        let name = form.name.trim().to_string();
        let path = ssh::join(&form.place.dir, &name);
        let label = format!("{name}…");
        match form.naming {
            Naming::Folder => self.act(label, form.place, move |f| f.make_folder(&path)),
            Naming::File => self.work(What::Do, label, move |app, job| {
                let place = form.place;
                let made = app.with(&place.machine, job, false, |f| {
                    f.write(&path, b"", &Over::Nothing)
                });
                app.again(job, &place);
                made?;
                app.open(place.machine, path, None);
                Ok(())
            }),
            Naming::Rename(old) if old == name => {}
            Naming::Rename(old) => self.work(What::Do, label, move |app, job| {
                let place = form.place;
                let from = ssh::join(&place.dir, &old);
                let done = app.with(&place.machine, job, false, |f| f.rename(&from, &path));
                if done.is_ok() {
                    app.moved(&place.machine, &from, &path);
                }
                app.again(job, &place);
                done
            }),
        }
    }

    /// The copies of what was renamed go back under its new name.
    fn moved(&self, machine: &str, from: &str, to: &str) {
        let mut origins = Vec::new();
        {
            let mut state = self.lock();
            for (local, link) in &mut state.kept.links {
                if link.host == machine {
                    if let Some(rest) = under(&link.path, from) {
                        link.path = format!("{to}{rest}");
                        origins.push((local.clone(), link.clone()));
                    }
                }
            }
            for favorite in &mut state.kept.favorites {
                if favorite.machine == machine {
                    if let Some(rest) = under(&favorite.dir, from) {
                        favorite.dir = format!("{to}{rest}");
                    }
                }
            }
            state.save();
        }
        for (local, link) in origins {
            let origin = self.lock().origin(&link);
            self.host.set_origin(local, Some(origin));
        }
    }

    pub fn delete(&self, name: &str) {
        let Some((place, path)) = self.inside(name) else {
            return;
        };
        let folder = {
            let state = self.lock();
            let mut of = state.entries.iter().filter(|e| e.name == name);
            of.any(|e| e.is_dir && !e.is_link)
        };
        let what = if folder {
            "delete_folder"
        } else {
            "delete_file"
        };
        let question = t(what).replace("{}", &path);
        let label = format!("{} {name}…", t("deleting"));
        let app = self.clone();
        std::thread::spawn(move || {
            if app.host.confirm(question).unwrap_or(false) {
                app.act(label, place, move |f| f.remove(&path));
            }
        });
    }

    /// Asks for a file or a folder of this computer and sends it to the
    /// folder shown.
    pub fn send_picked(&self, folder: bool) {
        let Some(place) = self.lock().at.clone() else {
            return;
        };
        let app = self.clone();
        std::thread::spawn(move || {
            let picked = if folder {
                app.host.pick_folder(t("send_folder"))
            } else {
                app.host.pick_file(t("send_file"), &[])
            };
            let Ok(Some(local)) = picked else {
                return;
            };
            let name = local.file_name().unwrap_or_default().to_string_lossy();
            let there = {
                let state = app.lock();
                let listed = state.at.as_ref() == Some(&place);
                listed && state.entries.iter().any(|e| e.name == name)
            };
            let question = t("replace").replace("{}", &name);
            if there && !app.host.confirm(question).unwrap_or(false) {
                return;
            }
            let label = format!("{} {name}…", t("copying"));
            let dir = place.dir.clone();
            app.act(label, place, move |f| f.send(&local, &dir, there));
        });
    }

    /// Copies something of the folder shown to a folder of this computer.
    pub fn download(&self, name: &str) {
        let Some((place, path)) = self.inside(name) else {
            return;
        };
        let is_dir = {
            let state = self.lock();
            state.entries.iter().any(|e| e.name == name && e.is_dir)
        };
        let label = format!("{} {name}…", t("copying"));
        let app = self.clone();
        std::thread::spawn(move || {
            let Ok(Some(into)) = app.host.pick_folder(t("download")) else {
                return;
            };
            app.work(What::Do, label, move |app, job| {
                let got = app.with(&place.machine, job, false, |f| f.get(&path, is_dir, &into))?;
                app.host
                    .notify(format!("{} {}", t("downloaded"), got.display()));
                Ok(())
            });
        });
    }

    pub fn copy_path(&self, name: &str) {
        if let Some((_, path)) = self.inside(name) {
            self.host.copy(path);
        }
    }

    /// The folder shown goes to the favorites, or leaves them.
    pub fn favorite(&self) {
        self.change(|state| {
            if let Some(at) = state.at.clone() {
                let before = state.kept.favorites.len();
                state.kept.favorites.retain(|f| *f != at);
                if state.kept.favorites.len() == before {
                    state.kept.favorites.push(at);
                }
                state.save();
            }
        });
    }

    /// Changes what is kept, and draws it.
    pub fn set(&self, f: impl FnOnce(&mut Kept)) {
        self.change(|state| {
            f(&mut state.kept);
            state.save();
        });
    }

    pub fn forget_favorite(&self, at: usize) {
        self.set(|kept| {
            if at < kept.favorites.len() {
                kept.favorites.remove(at);
            }
        });
    }

    /// Takes a machine typed off the list, with the passwords kept for it.
    pub fn forget_host(&self, key: &str) {
        self.forget_passwords(Some(key));
        self.set(|kept| kept.hosts.retain(|h| h != key));
    }

    // ── Machines ──────────────────────────────────────────────────────

    /// The form of a machine: a new one, one written down, or one typed.
    pub fn edit_machine(&self, key: Option<&str>) {
        let (form, title) = {
            let state = self.lock();
            let written = state.kept.machines.iter().any(|m| Some(&*m.id) == key);
            let machine = match key {
                Some(key) if written => state.machine(key),
                // Its key stays what was typed until it is saved.
                Some(key) => Machine {
                    id: key.to_string(),
                    ..Machine::parse(key).unwrap_or_default()
                },
                None => Machine::default(),
            };
            let form = Form {
                address: machine.host.clone(),
                port: machine.port.map_or(String::new(), |p| p.to_string()),
                machine,
                error: false,
            };
            (
                form,
                if written {
                    "edit_machine"
                } else {
                    "add_machine"
                },
            )
        };
        self.lock().form = Some(form);
        let opened = self
            .host
            .open_dialog_with(MACHINE, t(title), "cloud", t("machine_help"));
        match opened {
            Ok(()) => self.draw_form(),
            Err(e) => self.host.error(e.message),
        }
    }

    pub fn draw_form(&self) {
        let state = self.lock();
        if let Some(form) = &state.form {
            let kept = format!("{} | ", form.machine.id);
            let mut accounts = state.kept.accounts.iter();
            let kept = !form.machine.id.is_empty() && accounts.any(|a| a.starts_with(&kept));
            self.host.render(MACHINE, ui::machine(form, kept));
        }
    }

    /// Asks for the file of a key, for the form.
    pub fn pick_key(&self) {
        let app = self.clone();
        std::thread::spawn(move || {
            if let Ok(Some(file)) = app.host.pick_file(t("key"), &[]) {
                if let Some(form) = &mut app.lock().form {
                    form.machine.key = file.to_string_lossy().into_owned();
                }
                app.draw_form();
            }
        });
    }

    /// Writes down the machine of the form, and goes to it if asked.
    pub fn save_machine(&self, connect: bool) {
        let (key, old) = {
            let mut state = self.lock();
            let Some(form) = &mut state.form else {
                return;
            };
            let Some(machine) = form.read() else {
                form.error = true;
                drop(state);
                return self.draw_form();
            };
            let typed = form.machine.id.clone();
            state.form = None;
            let key = machine.id.clone();
            match state.kept.machines.iter_mut().find(|m| m.id == key) {
                Some(there) => *there = machine,
                None => state.kept.machines.push(machine),
            }
            state
                .kept
                .machines
                .sort_by_key(|m| m.label().to_lowercase());
            // The one that was typed is this one now.
            if typed != key {
                state.kept.hosts.retain(|h| *h != typed);
            }
            state.save();
            // Its address may be another: the next thing asked connects.
            (key.clone(), state.conns.remove(&key))
        };
        drop(old);
        self.host.close_tab(MACHINE);
        if connect {
            self.go_machine(&key);
        } else {
            self.draw();
        }
    }

    /// Deletes a machine written down. Its copies go back still, to its
    /// address.
    pub fn delete_machine(&self, key: &str) {
        let machine = self.lock().machine(key);
        let question = t("delete_machine").replace("{}", machine.label());
        let app = self.clone();
        std::thread::spawn(move || {
            if !app.host.confirm(question).unwrap_or(false) {
                return;
            }
            app.forget_passwords(Some(&machine.id));
            app.disconnect(&machine.id);
            app.change(|state| {
                state.kept.machines.retain(|m| m.id != machine.id);
                state.kept.favorites.retain(|f| f.machine != machine.id);
                let address = ssh::split(&machine.address()).map(|(host, _)| host);
                for link in state.kept.links.values_mut() {
                    if link.host == machine.id {
                        link.host = address.clone().unwrap_or_else(|| machine.host.clone());
                    }
                }
                state.save();
            });
        });
    }

    // ── Terminals ─────────────────────────────────────────────────────

    /// A terminal in a folder of a machine.
    pub fn open_terminal(&self, place: Place) {
        self.work(What::Do, self.going(&place.machine), move |app, job| {
            let conn = app.conn(&place.machine, job)?;
            if !(Files { conn: &conn, job }).shell() {
                return Err(Fail::NoShell);
            }
            let args = ssh::terminal(&conn, &place.dir);
            let session = Session::spawn(&crate::conn::program(), &args, None, || {});
            let session = session.map_err(Fail::Said)?;
            let first = {
                let mut state = app.lock();
                let name = place.dir.rsplit('/').next().unwrap_or_default();
                let title = format!("{} {name}", conn.machine.label());
                state.terminals.push(Terminal { title, session });
                state.terminal = state.terminals.len() - 1;
                state.terminals.len() == 1
            };
            app.show_terminal();
            if first {
                app.follow_terminals();
            }
            Ok(())
        });
    }

    /// The terminals as a tab among the files: opened, or brought in front.
    pub fn show_terminal(&self) {
        if let Err(e) = self.host.open_tab(TERMINAL, t("terminal_tab")) {
            self.host.error(e.message);
            return;
        }
        // Drawn at once; the editor says when it is shown.
        self.lock().terminal_shown = true;
        self.draw_terminal();
    }

    pub fn draw_terminal(&self) {
        let state = self.lock();
        if state.terminal_shown {
            self.host.render(TERMINAL, ui::terminal(&state));
        }
    }

    /// Draws the terminals as they print, while there are some.
    fn follow_terminals(&self) {
        let app = self.clone();
        std::thread::spawn(move || {
            let mut last = u64::MAX;
            while !app.lock().terminals.is_empty() {
                let now = OUTPUT.load(Ordering::Relaxed);
                if now != last {
                    last = now;
                    app.draw_terminal();
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        });
    }

    pub fn close_terminal(&self, at: usize) {
        let closed = {
            let mut state = self.lock();
            if at >= state.terminals.len() {
                return;
            }
            let closed = state.terminals.remove(at);
            if state.terminal > at || state.terminal == state.terminals.len() {
                state.terminal = state.terminal.saturating_sub(1);
            }
            closed
        };
        // Ending it waits for ssh: not with the state held.
        drop(closed);
        self.draw_terminal();
    }
}

impl Form {
    /// The machine the form says, if `ssh` can take it.
    fn read(&self) -> Option<Machine> {
        let parsed = Machine::parse(&bracketed(self.address.trim()))?;
        let port = match self.port.trim() {
            "" => parsed.port,
            port => Some(port.parse().ok().filter(|p| *p > 0)?),
        };
        let own = |typed: &str, parsed: String| match typed.trim() {
            "" => parsed,
            typed => typed.to_string(),
        };
        let id = &self.machine.id;
        let machine = Machine {
            id: if id.starts_with("machine-") {
                id.clone()
            } else {
                machines::new_id()
            },
            name: self.machine.name.trim().to_string(),
            host: parsed.host,
            port,
            user: own(&self.machine.user, parsed.user),
            key: self.machine.key.trim().to_string(),
            jump: self.machine.jump.trim().to_string(),
            dir: own(&self.machine.dir, parsed.dir),
        };
        machine.valid().then_some(machine)
    }
}

/// An IPv6 address alone, in the brackets that tell its colons.
fn bracketed(address: &str) -> String {
    if address.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{address}]")
    } else {
        address.to_string()
    }
}

/// What follows `top` in the path of something that is it, or under it.
fn under<'a>(path: &'a str, top: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(top)?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

/// Back to the machines.
fn leave(state: &mut State) {
    state.at = None;
    state.entries.clear();
    state.results = None;
    state.path = None;
    state.filter.clear();
    state.error = None;
}

/// A machine typed is offered again.
fn remember(state: &mut State, key: &str) {
    let written = state.kept.machines.iter().any(|m| m.id == key);
    if !written && !state.config.iter().any(|c| c == key) {
        state.kept.hosts.retain(|h| h != key);
        state.kept.hosts.insert(0, key.to_string());
        state.kept.hosts.truncate(10);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_of_a_machine_takes_a_whole_address_or_its_parts() {
        let form = |address: &str, user: &str, port: &str| {
            Form {
                machine: Machine {
                    user: user.into(),
                    ..Machine::default()
                },
                address: address.into(),
                port: port.into(),
                error: false,
            }
            .read()
            .map(|m| m.address())
        };
        assert_eq!(form("box", "", "").as_deref(), Some("box"));
        assert_eq!(form("me@box:2222", "", "").as_deref(), Some("me@box:2222"));
        assert_eq!(
            form("me@box:2222", "you", "3").as_deref(),
            Some("you@box:3")
        );
        assert_eq!(
            form("fe80::1", "me", "22").as_deref(),
            Some("me@[fe80::1]:22")
        );
        for (address, user, port) in [
            ("", "", ""),
            ("box", "", "x"),
            ("box", "-o", ""),
            ("a b", "", ""),
        ] {
            assert_eq!(form(address, user, port), None);
        }
    }

    #[test]
    fn the_list_is_filtered_and_sorted_the_folders_first() {
        let entry = |name: &str, dir: bool, size, date| {
            Entry::new(name, if dir { 0o040_755 } else { 0o100_644 }, size, date)
        };
        let mut state = State {
            entries: vec![
                entry("src", true, 0, 9),
                entry(".env", false, 1, 5),
                entry("a.txt", false, 2, 1),
                entry("b.txt", false, 3, 3),
            ],
            ..State::default()
        };
        let names = |s: &State| {
            s.listed()
                .iter()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&state), ["src", ".env", "a.txt", "b.txt"]);
        state.kept.no_dots = true;
        state.kept.sort = Sort::Size;
        assert_eq!(names(&state), ["src", "b.txt", "a.txt"]);
        state.filter = "A.T".into();
        assert_eq!(names(&state), ["a.txt"]);
    }

    #[test]
    fn a_kept_password_is_given_once_to_its_machine_and_forgotten_if_refused() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(Host::to_writer(std::io::sink()));
        app.lock().data_dir = dir.path().to_path_buf();
        let question = |machine: &str| Question {
            machine: machine.into(),
            prompt: "me@box's password: ".into(),
            hint: String::new(),
        };
        let account = question("box").account().unwrap();
        let keep = HashMap::from([(account.clone(), "secret".to_string())]);
        app.lock().to_keep.insert("box".into(), keep);
        app.keep_passwords("box");
        assert!(app.lock().kept.accounts.contains(&account));
        assert_eq!(app.answer(question("box")).as_deref(), Some("secret"));
        let json = std::fs::read_to_string(dir.path().join("remote.json")).unwrap();
        assert!(!json.contains("secret"));
        // Asked again, or by another machine: the user is asked.
        for machine in ["box", "other"] {
            let (app, question) = (app.clone(), question(machine));
            std::thread::spawn(move || app.answer(question));
        }
        for _ in 0..200 {
            if app.lock().asked.len() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.lock().asked.len(), 2);
        assert!(app.lock().kept.accounts.is_empty());
        assert_eq!(secrets::get(&account), None);
    }

    #[test]
    fn what_is_under_a_folder_is_told_from_what_looks_like_it() {
        assert_eq!(under("/srv/app/a", "/srv/app"), Some("/a"));
        assert_eq!(under("/srv/app", "/srv/app"), Some(""));
        assert_eq!(under("/srv/app2/a", "/srv/app"), None);
    }
}
