//! The panel (the machines, then the files of one), the dialogs and the
//! terminals, drawn from the state.

use std::sync::atomic::Ordering;

use ardoise_plugin::ui::*;

use crate::app::{Form, NameForm, Naming, Place, Sort, State};
use crate::askpass::{Kind, Question};
use crate::ssh::{Entry, Found, MOST_FOUND};
use crate::text::t;

/// Pictos of the lists (Nerd Fonts).
const SERVER: &str = "\u{f233}";
const STAR: &str = "\u{f005}";
const STAR_OFF: &str = "\u{f006}";
const CLOCK: &str = "\u{f017}";
const FOLDER: &str = "\u{f07b}";
const FILE: &str = "\u{f15b}";
const UP: &str = "\u{f062}";

/// A square button with a picto, its label as tooltip.
fn picto(label: &str, action: impl Into<String>, icon: &str) -> Node {
    button(t(label), action)
        .icon(icon)
        .button_style(ButtonStyle::Ghost)
}

fn muted(said: impl Into<String>) -> Node {
    text(said).style(TextStyle::Muted)
}

fn caption(key: &str) -> Node {
    text(t(key)).style(TextStyle::Caption)
}

fn entry_of(key: &str, action: &str, icon: &str) -> MenuItem {
    MenuItem::new(t(key), action).icon(icon)
}

pub fn panel(state: &State) -> Node {
    let mut rows = match &state.at {
        Some(at) => head(state, at),
        None => vec![row([
            input("typed", &state.typed, t("host")).on_submit("typed_go"),
            button(t("connect"), "typed_go").button_style(ButtonStyle::Primary),
        ])
        .spacing(6.0)],
    };
    for running in state.jobs.iter().filter(|j| j.shown()) {
        let bytes = running.job.bytes.load(Ordering::Relaxed);
        let label = match bytes {
            0..1_000_000 => running.label.clone(),
            _ => format!("{} {}", running.label, size(bytes)),
        };
        rows.push(row([
            muted(label),
            fill(),
            picto("cancel", format!("stop:{}", running.id), "x"),
        ]));
    }
    if let Some(e) = &state.error {
        rows.push(notice(e.clone(), Tone::Warn));
    }
    rows.push(scroll(match &state.at {
        None => machines(state),
        Some(_) => files(state),
    }));
    column(rows).spacing(8.0)
}

// ── The machines ──────────────────────────────────────────────────────────

fn machines(state: &State) -> Node {
    let mut parts = vec![row([
        caption("machines"),
        fill(),
        picto("add_machine", "machine_new", "plus"),
    ])];
    let on = |item: Item, key: &str| {
        if state.connected(key) {
            item.badge(t("connected"), Tone::Good)
        } else {
            item
        }
    };
    let common = |key: &str| {
        let mut menu = vec![
            entry_of("connect", "machine", "log-in"),
            entry_of("terminal", "machine_terminal", "terminal"),
        ];
        if state.connected(key) {
            menu.push(entry_of("disconnect", "machine_off", "log-out"));
        }
        menu.push(MenuItem::separator());
        menu
    };
    let written = state.kept.machines.iter().map(|m| {
        let mut menu = common(&m.id);
        menu.push(entry_of("edit", "machine_edit", "pencil"));
        menu.push(entry_of("delete", "machine_delete", "trash-2").danger());
        let item = item(m.id.clone(), m.label()).icon(SERVER).menu(menu);
        on(item.note(m.address()), &m.id)
    });
    if state.kept.machines.is_empty() {
        parts.push(muted(t("no_machine")));
    } else {
        parts.push(list("machine", written));
    }
    if !state.kept.favorites.is_empty() {
        parts.push(caption("favorites"));
        parts.push(list(
            "favorite",
            state.kept.favorites.iter().enumerate().map(|(i, f)| {
                item(i.to_string(), f.dir.clone())
                    .icon(STAR)
                    .note(state.machine(&f.machine).label())
                    .menu([entry_of("remove", "favorite_remove", STAR_OFF)])
            }),
        ));
    }
    let save = |key: &str| {
        let mut menu = common(key);
        menu.push(entry_of("save_machine", "machine_edit", "plus"));
        menu
    };
    if !state.kept.hosts.is_empty() {
        parts.push(caption("recent"));
        parts.push(list(
            "machine",
            state.kept.hosts.iter().map(|h| {
                let mut menu = save(h);
                menu.push(entry_of("remove", "recent_remove", "x"));
                let label = state.machine(h).label().to_string();
                on(item(h.clone(), label).icon(CLOCK).menu(menu), h)
            }),
        ));
    }
    if !state.config.is_empty() {
        parts.push(caption("config"));
        let item = |h: &String| on(item(h.clone(), h.clone()).icon(SERVER).menu(common(h)), h);
        parts.push(list("machine", state.config.iter().map(item)));
    }
    column(parts).spacing(8.0)
}

// ── The files of a machine ────────────────────────────────────────────────

/// The name of the machine and what can be done, the path, the filter.
fn head(state: &State, at: &Place) -> Vec<Node> {
    let favorite = state.kept.favorites.contains(at);
    let check = |on: bool| if on { "check" } else { "" };
    let sort =
        |key: &str, action: &str, sort: Sort| entry_of(key, action, check(state.kept.sort == sort));
    let more = vec![
        if favorite {
            entry_of("favorite_off", "favorite_toggle", STAR_OFF)
        } else {
            entry_of("favorite_on", "favorite_toggle", STAR)
        },
        MenuItem::separator(),
        sort("by_name", "sort:name", Sort::Name),
        sort("by_date", "sort:date", Sort::Date),
        sort("by_size", "sort:size", Sort::Size),
        MenuItem::separator(),
        entry_of("dots", "dots", check(!state.kept.no_dots)),
        MenuItem::separator(),
        entry_of("disconnect", "off", "log-out"),
    ];
    let add = [
        entry_of("new_file", "new_file", "file-plus"),
        entry_of("new_folder", "new_folder", "folder-plus"),
        MenuItem::separator(),
        entry_of("send_file", "send_file", "upload"),
        entry_of("send_folder", "send_folder", "upload"),
    ];
    let mut bar = vec![
        picto("machines", "home", "chevron-left"),
        text(short(state.machine(&at.machine).label(), 24)).style(TextStyle::Bold),
        fill(),
        picto("add", "", "plus").dropdown(add),
        picto("refresh", "refresh", "refresh-cw"),
    ];
    if state.shell() {
        bar.push(picto("terminal", "terminal", "terminal"));
    }
    bar.push(picto("more", "", "ellipsis").dropdown(more));
    let path = match &state.path {
        Some(path) => row([
            input("path", path, t("folder"))
                .on_submit("path_go")
                .on_cancel("path_close")
                .focused(),
            picto("cancel", "path_close", "x"),
        ]),
        None => crumbs(&at.dir),
    };
    let mut rows = vec![
        row(bar).spacing(2.0),
        path,
        input("filter", &state.filter, t("filter"))
            .icon("search")
            .on_submit("find")
            .on_cancel("unfilter"),
    ];
    if !state.filter.trim().is_empty() {
        let find = |label: &str, action: &str, icon: &str| {
            button(t(label), action)
                .icon(icon)
                .with_label()
                .button_style(ButtonStyle::Ghost)
        };
        let mut finds = vec![find("find", "find", "search")];
        if state.shell() {
            finds.push(find("grep", "grep", "file-text"));
        }
        rows.push(row(finds).spacing(4.0));
    }
    rows
}

/// The folders of a path, each a click away; the first ones in a menu when
/// there is no room.
fn crumbs(dir: &str) -> Node {
    const ROOM: usize = 34;
    let mut paths = vec![("/".to_string(), "/".to_string())];
    let mut path = String::new();
    for name in dir.split('/').filter(|n| !n.is_empty()) {
        path = format!("{path}/{name}");
        paths.push((name.to_string(), path.clone()));
    }
    let mut room = ROOM;
    let mut first = paths.len() - 1;
    for (i, (name, _)) in paths.iter().enumerate().rev() {
        let width = name.chars().count().min(22) + 2;
        if width > room {
            break;
        }
        room -= width;
        first = i;
    }
    let mut nodes = Vec::new();
    if first > 0 {
        let hidden = paths[..first].iter().rev();
        nodes.push(
            button("…", "")
                .button_style(ButtonStyle::Ghost)
                .dropdown(hidden.map(|(name, path)| MenuItem::new(name, format!("at:{path}")))),
        );
    }
    let last = paths.len() - 1;
    for (i, (name, path)) in paths.into_iter().enumerate().skip(first) {
        let name = short(&name, 22);
        if i > first.max(1) {
            nodes.push(muted("/"));
        }
        nodes.push(if i == last {
            text(name)
        } else {
            button(name, format!("at:{path}")).button_style(ButtonStyle::Ghost)
        });
    }
    nodes.push(fill());
    nodes.push(picto("type_path", "path_open", "pencil"));
    row(nodes).spacing(2.0)
}

fn files(state: &State) -> Node {
    if let Some(results) = &state.results {
        let count = results.found.len();
        let more = if count >= MOST_FOUND { "+" } else { "" };
        let said = format!("{count}{more} {} « {} »", t("found"), results.text);
        let found = results.found.iter().enumerate().map(|(i, f)| result(i, f));
        return column([
            row([muted(said), fill(), picto("cancel", "unfilter", "x")]),
            list("found", found),
        ])
        .spacing(6.0);
    }
    let mut items = Vec::new();
    if state.at.as_ref().is_some_and(|at| at.dir != "/") {
        items.push(item("..", "..").icon(UP));
    }
    let listed = state.listed();
    let none = listed.is_empty();
    items.extend(listed.into_iter().map(file));
    let mut parts = vec![list("entries", items)];
    if none {
        let said = if state.entries.is_empty() {
            "empty"
        } else {
            "none"
        };
        parts.push(muted(t(said)));
    }
    column(parts).spacing(6.0)
}

fn file(e: &Entry) -> Item {
    let menu = [
        entry_of(
            "open",
            "open",
            if e.is_dir { "folder-open" } else { "file" },
        ),
        entry_of("download", "download", "download"),
        entry_of("copy_path", "copy_path", "copy"),
        MenuItem::separator(),
        entry_of("rename", "rename", "pencil"),
        entry_of("delete", "delete", "trash-2").danger(),
    ];
    let mut details = Vec::new();
    if let (Some(bytes), false) = (e.size, e.is_dir) {
        details.push(size(bytes));
    }
    details.extend(e.date.map(age));
    let label = match (e.is_dir, e.is_link) {
        (true, false) => format!("{}/", e.name),
        (_, true) => format!("{} ↗", e.name),
        _ => e.name.clone(),
    };
    item(e.name.clone(), label)
        .icon(if e.is_dir { FOLDER } else { FILE })
        .detail(details.join(" · "))
        .menu(menu)
}

fn result(i: usize, found: &Found) -> Item {
    let (folder, name) = found.path.rsplit_once('/').unwrap_or(("", &found.path));
    let icon = if found.is_dir { FOLDER } else { FILE };
    let item = item(i.to_string(), name).icon(icon).detail(folder);
    match &found.line {
        Some((line, text)) => item.note(format!("{line}: {}", short(text, 80))),
        None => item,
    }
}

fn short(name: &str, most: usize) -> String {
    if name.chars().count() <= most {
        return name.to_string();
    }
    name.chars().take(most - 1).chain(['…']).collect()
}

/// `1,2 Mo`.
fn size(bytes: u64) -> String {
    let units = t("units");
    let mut units = units.split(' ');
    let mut unit = units.next().unwrap_or_default();
    let mut n = bytes as f64;
    for next in units {
        if n < 1000.0 {
            break;
        }
        n /= 1000.0;
        unit = next;
    }
    if n >= 10.0 || bytes < 1000 {
        return format!("{n:.0} {unit}");
    }
    format!("{n:.1} {unit}").replace('.', t("point"))
}

/// How long ago a date was.
fn age(date: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let past = now.saturating_sub(date);
    const DAY: u64 = 24 * 3600;
    for (key, unit) in [
        ("years", 365 * DAY),
        ("months", 30 * DAY),
        ("days", DAY),
        ("hours", 3600),
        ("minutes", 60),
    ] {
        if past >= unit {
            return t(key).replace("{}", &(past / unit).to_string());
        }
    }
    t("just_now").to_string()
}

// ── The dialogs ───────────────────────────────────────────────────────────

pub fn conflict() -> Node {
    column([
        text(t("conflict_text")),
        footer(
            [button(t("cancel"), "cancel")],
            [
                button(t("take_theirs"), "theirs").button_style(ButtonStyle::Danger),
                button(t("keep_mine"), "mine").button_style(ButtonStyle::Danger),
                button(t("merge"), "merge").button_style(ButtonStyle::Primary),
            ],
        ),
    ])
    .spacing(14.0)
}

pub fn question(question: &Question, answer: &str, remember: bool) -> Node {
    let buttons = |no: &str, yes: &str| {
        footer(
            [button(t(no), "no")],
            [button(t(yes), "yes").button_style(ButtonStyle::Primary)],
        )
    };
    let prompt = question.prompt.trim();
    match question.kind() {
        Kind::NewMachine => {
            // `ED25519 key fingerprint is SHA256:…`
            let print = prompt.lines().find(|l| l.contains("fingerprint is"));
            column([
                text(t("new_machine_text")),
                text(print.unwrap_or(prompt)).style(TextStyle::Mono),
                muted(t("new_machine_help")),
                buttons("refuse", "trust"),
            ])
            .spacing(12.0)
        }
        Kind::Confirm | Kind::Notice => {
            column([text(prompt), buttons("refuse", "accept")]).spacing(12.0)
        }
        kind => {
            let mut parts = vec![
                text(prompt.trim_end_matches(':')),
                input("answer", answer, "")
                    .secret()
                    .focused()
                    .on_submit("yes"),
            ];
            if matches!(kind, Kind::Password | Kind::Passphrase) {
                parts.push(checkbox("remember", t("remember"), remember));
            }
            parts.push(buttons("cancel", "continue"));
            column(parts).spacing(12.0)
        }
    }
}

pub fn machine(form: &Form, passwords: bool) -> Node {
    let m = &form.machine;
    let field = |key: &str, node: Node| column([caption(key), node]).spacing(4.0);
    let mut parts = vec![
        field("name", input("name", &m.name, t("name_example"))),
        row([
            field(
                "address",
                input("address", &form.address, t("address_example")).focused(),
            ),
            field("port", input("port", &form.port, "22").width(90.0)).width(90.0),
        ])
        .spacing(10.0),
        field("user", input("user", &m.user, t("user_example"))),
        field(
            "key",
            input("key", &m.key, t("key_example")).browse("key_pick"),
        ),
        field("jump", input("jump", &m.jump, t("jump_example"))),
        field("first_folder", input("dir", &m.dir, "~")),
        muted(t("password_help")),
    ];
    if passwords {
        parts.push(
            button(t("forget_password"), "forget")
                .icon("key-round")
                .with_label(),
        );
    }
    if form.error {
        parts.push(notice(t("bad_machine"), Tone::Warn));
    }
    parts.push(footer(
        [button(t("cancel"), "cancel")],
        [
            button(t("save"), "save"),
            button(t("save_connect"), "save_connect").button_style(ButtonStyle::Primary),
        ],
    ));
    column(parts).spacing(12.0)
}

pub fn name(form: &NameForm) -> Node {
    let action = match form.naming {
        Naming::Rename(_) => "rename",
        _ => "create",
    };
    let mut parts = vec![input("name", &form.name, t("name"))
        .focused()
        .on_submit("yes")];
    if let Some(error) = &form.error {
        parts.push(notice(error.clone(), Tone::Warn));
    }
    parts.push(footer(
        [button(t("cancel"), "no")],
        [button(t(action), "yes").button_style(ButtonStyle::Primary)],
    ));
    column(parts).spacing(12.0)
}

// ── The terminals ─────────────────────────────────────────────────────────

pub fn terminal(state: &State) -> Node {
    let mut bar = Vec::new();
    for (i, tab) in state.terminals.iter().enumerate() {
        let title = match tab.session.code() {
            None => tab.title.clone(),
            Some(_) => format!("{} ({})", tab.title, t("ended")),
        };
        let style = if i == state.terminal {
            ButtonStyle::Outline
        } else {
            ButtonStyle::Ghost
        };
        bar.push(button(title, format!("tab:{i}")).button_style(style));
        bar.push(picto("close", format!("close:{i}"), "x"));
    }
    let mut body = vec![row(bar).spacing(4.0)];
    let shown = state.terminals.get(state.terminal);
    let screen = shown.and_then(|tab| {
        tab.session
            .with_screen(|s| crate::snapshot::screen("screen", s, std::path::Path::new(""), ""))
    });
    body.push(match screen {
        Some(screen) => Node::Screen(Box::new(screen)),
        None => muted(t("no_terminal")),
    });
    column(body).spacing(4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_ages_are_short() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_234), "1.2 KB");
        assert_eq!(size(45_000_000), "45 MB");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(age(now), "just now");
        assert_eq!(age(now - 7200), "2 h ago");
        assert_eq!(age(now + 50), "just now");
    }

    #[test]
    fn a_long_path_keeps_its_last_folders_and_the_others_in_a_menu() {
        let json = |dir: &str| serde_json::to_string(&crumbs(dir)).unwrap();
        assert!(!json("/srv/app").contains('…'));
        let long = json("/var/www/customers/example.com/releases/current");
        assert!(long.contains('…') && long.contains("at:/var/www/customers\""));
        assert!(json("/").contains("\"/\""));
    }

    #[test]
    fn a_password_is_hidden_and_a_code_is_never_kept() {
        let drawn = |prompt: &str| {
            let question = Question {
                machine: "box".into(),
                prompt: prompt.into(),
                hint: String::new(),
            };
            serde_json::to_string(&super::question(&question, "", false)).unwrap()
        };
        let password = drawn("me@box's password: ");
        assert!(password.contains("\"secret\":true") && password.contains("remember"));
        let code = drawn("(me@box) Verification code: ");
        assert!(code.contains("\"secret\":true") && !code.contains("remember"));
        let new = drawn("The authenticity of host 'box' can't be established.\nED25519 key fingerprint is SHA256:abc.\nAre you sure (yes/no)? ");
        assert!(new.contains("SHA256:abc") && !new.contains("secret"));
    }
}
