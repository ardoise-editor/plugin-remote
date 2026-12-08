//! The Remote Files plugin of Ardoise: files on other machines, over SSH. The
//! system's `ssh` does the work (keys, the agent and `~/.ssh/config` apply).
//! A remote file is copied to a local folder, opened there like any file, and
//! sent back each time it is saved.

mod app;
mod askpass;
mod conn;
mod console;
mod files;
mod machines;
mod merge;
mod secrets;
mod settings;
mod sftp;
mod snapshot;
mod ssh;
mod text;
mod ui;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use ardoise_plugin::protocol::{Context, InitializeParams, MergeParams, Settings, UiEvent};
use ardoise_plugin::ui::{
    button, card, column, help, row, text as label, Node, ScreenInput, TextStyle,
};
use ardoise_plugin::{run, Host, Plugin};

use app::{App, Naming, Place, Sort, ASK, CONFLICT, MACHINE, NAME, PANEL, TERMINAL};
use text::t;

const SETTINGS: &str = "settings";

#[derive(Default)]
struct Remote {
    app: Option<App>,
    data_dir: PathBuf,
    /// The page of Preferences › Plugins › Remote Files.
    page: settings::Page,
}

impl Remote {
    fn app(&mut self, host: &Host) -> App {
        self.app
            .get_or_insert_with(|| App::new(host.clone()))
            .clone()
    }

    /// What the page changed is kept.
    fn keep_settings(&mut self, host: &Host) {
        if self.page.keep(&self.data_dir).is_err() {
            host.error(t("not_saved"));
        }
    }

    /// The numbers, then what is on this computer: copies and passwords.
    fn draw_settings(&mut self, host: &Host) {
        let kept = self.app(host).lock().kept.accounts.len();
        let title =
            |key, about| row([label(t(key)).style(TextStyle::Bold), help(t(key), t(about))]);
        let mut passwords = vec![
            title("passwords", "passwords_help").spacing(8.0),
            label(format!("{} {kept}", t("passwords_kept"))).style(TextStyle::Muted),
        ];
        if kept > 0 {
            passwords.push(button(t("forget_all"), "forget_all"));
        }
        let copies = card([
            title("copies", "copies_help").spacing(8.0),
            button(t("drop_copies"), "drop_copies"),
        ]);
        let page = [
            self.page.view(),
            copies.spacing(10.0),
            card(passwords).spacing(10.0),
        ];
        host.render(SETTINGS, column(page).spacing(12.0) as Node);
    }

    fn settings_event(&mut self, host: &Host, event: &UiEvent) {
        let app = self.app(host);
        match event.action.as_str() {
            "drop_copies" => host.notify(format!("{} {}", t("dropped"), app.drop_copies())),
            "forget_all" => app.forget_passwords(None),
            action => {
                let picked = event.text().unwrap_or_default();
                if !self.page.event(action, picked) {
                    return;
                }
                if self.page.waits {
                    host.settings_pending(SETTINGS, self.page.pending());
                } else {
                    self.keep_settings(host);
                }
            }
        }
        self.draw_settings(host);
    }
}

impl Plugin for Remote {
    fn initialize(&mut self, host: &Host, params: &InitializeParams) {
        self.data_dir = params.data_dir.clone();
        text::set_locale(&params.settings.locale);
        self.page.french = text::french();
        self.page.load(&self.data_dir);
        let app = self.app(host);
        app.start(&params.data_dir);
        stop_when_told(app);
    }

    fn command(&mut self, host: &Host, command: &str, _: &Context) {
        let app = self.app(host);
        match command {
            "remote.open" => host.show_panel(PANEL),
            "remote.machine" => app.edit_machine(None),
            "remote.terminal" => {
                let at = app.lock().at.clone();
                match at {
                    Some(place) => app.open_terminal(place),
                    None => host.show_panel(TERMINAL),
                }
            }
            _ => {}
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
            self.draw_settings(host);
        }
    }

    fn settings_reset(&mut self, host: &Host, panel: &str) {
        if panel == SETTINGS {
            self.page.reset();
            host.settings_pending(SETTINGS, self.page.pending());
            self.draw_settings(host);
        }
    }

    fn panel_opened(&mut self, host: &Host, panel: &str) {
        let app = self.app(host);
        match panel {
            SETTINGS => self.draw_settings(host),
            PANEL => app.change(|s| s.panel_shown = true),
            TERMINAL => {
                app.lock().terminal_shown = true;
                app.draw_terminal();
            }
            _ => {}
        }
    }

    fn panel_closed(&mut self, host: &Host, panel: &str) {
        let app = self.app(host);
        match panel {
            PANEL => app.lock().panel_shown = false,
            TERMINAL => app.lock().terminal_shown = false,
            _ => {}
        }
    }

    /// A dialog closed with its cross or Escape.
    fn tab_closed(&mut self, host: &Host, tab: &str) {
        let app = self.app(host);
        match tab {
            MACHINE => app.lock().form = None,
            NAME => app.lock().naming = None,
            // Nothing was answered: a no.
            ASK => app.reply(None),
            _ => {}
        }
    }

    fn ui_event(&mut self, host: &Host, event: &UiEvent) {
        let app = self.app(host);
        match event.panel.as_str() {
            SETTINGS => self.settings_event(host, event),
            CONFLICT => app.settle(&event.action),
            ASK => ask_event(&app, event),
            MACHINE => machine_event(&app, event),
            NAME => match event.action.as_str() {
                "name" => {
                    if let Some(form) = &mut app.lock().naming {
                        form.name = event.text().unwrap_or_default().to_string();
                    }
                }
                "yes" => app.named(),
                _ => host.close_tab(NAME),
            },
            TERMINAL => terminal_event(&app, event),
            PANEL => panel_event(&app, event),
            _ => {}
        }
    }

    fn file_opened(&mut self, host: &Host, path: &Path) {
        self.app(host).opened(path, true);
    }

    fn file_closed(&mut self, host: &Host, path: &Path) {
        self.app(host).opened(path, false);
    }

    fn file_saved(&mut self, host: &Host, path: &Path) {
        self.app(host).saved(path);
    }

    fn merge_resolved(&mut self, host: &Host, params: &MergeParams) {
        self.app(host).merged(&params.path);
    }

    fn settings_changed(&mut self, host: &Host, settings: &Settings) {
        text::set_locale(&settings.locale);
        self.page.french = text::french();
        self.draw_settings(host);
        let app = self.app(host);
        app.draw();
        app.draw_terminal();
    }

    fn forget_data(&mut self, host: &Host) -> Result<(), String> {
        self.app(host).forget_passwords(None);
        Ok(())
    }

    fn shutdown(&mut self, host: &Host) {
        self.app(host).stop();
    }
}

fn ask_event(app: &App, event: &UiEvent) {
    match event.action.as_str() {
        "answer" => app.lock().answer = event.text().unwrap_or_default().to_string(),
        "remember" => {
            app.lock().remember = event.value.as_ref().and_then(|v| v.as_bool()) == Some(true);
            app.draw_question();
        }
        "yes" => {
            let answer = {
                let state = app.lock();
                let kind = state.asked.first().map(|a| a.question.kind());
                match (kind, event.text()) {
                    (Some(askpass::Kind::NewMachine), _) => "yes".to_string(),
                    // The field sends its text with Enter.
                    (_, Some(typed)) => typed.to_string(),
                    _ => state.answer.clone(),
                }
            };
            app.reply(Some(answer));
        }
        _ => app.reply(None),
    }
}

fn machine_event(app: &App, event: &UiEvent) {
    let text = event.text().unwrap_or_default().to_string();
    match event.action.as_str() {
        "save" => return app.save_machine(false),
        "save_connect" => return app.save_machine(true),
        "cancel" => return app.host.close_tab(MACHINE),
        "key_pick" => return app.pick_key(),
        "forget" => {
            let id = app.lock().form.as_ref().map(|f| f.machine.id.clone());
            app.forget_passwords(id.as_deref());
            return app.draw_form();
        }
        _ => {}
    }
    if let Some(form) = &mut app.lock().form {
        let machine = &mut form.machine;
        match event.action.as_str() {
            "name" => machine.name = text,
            "address" => form.address = text,
            "port" => form.port = text,
            "user" => machine.user = text,
            "key" => machine.key = text,
            "jump" => machine.jump = text,
            "dir" => machine.dir = text,
            _ => {}
        }
    }
}

fn terminal_event(app: &App, event: &UiEvent) {
    if event.action == "screen" {
        let session = {
            let state = app.lock();
            let shown = state.terminals.get(state.terminal);
            shown.map(|t| t.session.clone())
        };
        if let (Some(session), Some(input)) = (session, ScreenInput::from_event(event)) {
            match input {
                ScreenInput::Input { bytes } => session.write(&bytes),
                ScreenInput::Resize { rows, cols } => session.resize(rows, cols),
                ScreenInput::Scroll { lines } => session.scroll(lines),
                // Selecting is the editor's own here.
                ScreenInput::Select { .. } | ScreenInput::Deselect => {}
            }
            console::OUTPUT.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    match event.action.split_once(':') {
        Some(("tab", at)) => {
            if let Ok(at) = at.parse() {
                app.lock().terminal = at;
                app.draw_terminal();
            }
        }
        Some(("close", at)) => {
            if let Ok(at) = at.parse() {
                app.close_terminal(at);
            }
        }
        _ => {}
    }
}

fn panel_event(app: &App, event: &UiEvent) {
    // The text of a field, the row clicked, or the row of a menu.
    let row = event.value.as_ref().and_then(|v| v["item"].as_str());
    let text = event.text().or(row).unwrap_or_default().to_string();
    let typed = event.text().map(str::to_string);
    let at = app.lock().at.clone();
    let index = text.parse::<usize>();
    match event.action.as_str() {
        "typed" => app.lock().typed = text,
        "typed_go" => {
            if let Some(typed) = typed {
                app.lock().typed = typed;
            }
            app.go_typed();
        }
        "machine" => app.go_machine(&text),
        "machine_new" => app.edit_machine(None),
        "machine_edit" => app.edit_machine(Some(&text)),
        "machine_delete" => app.delete_machine(&text),
        "machine_off" => app.disconnect(&text),
        "machine_terminal" => {
            let dir = app.lock().machine(&text).dir;
            let dir = if dir.is_empty() { "~".into() } else { dir };
            app.open_terminal(Place { machine: text, dir });
        }
        "recent_remove" => app.forget_host(&text),
        "favorite" => {
            let place = index
                .ok()
                .and_then(|i| app.lock().kept.favorites.get(i).cloned());
            if let Some(place) = place {
                app.go(place);
            }
        }
        "favorite_remove" => {
            if let Ok(i) = index {
                app.forget_favorite(i);
            }
        }
        "favorite_toggle" => app.favorite(),
        "home" => app.home(),
        "off" => {
            if let Some(at) = at {
                app.disconnect(&at.machine);
            }
        }
        "refresh" => {
            if let Some(at) = at {
                app.go(at);
            }
        }
        "terminal" => {
            if let Some(at) = at {
                app.open_terminal(at);
            }
        }
        "path_open" => app.change(|s| s.path = s.at.as_ref().map(|at| at.dir.clone())),
        "path_close" => app.change(|s| s.path = None),
        "path" => app.lock().path = Some(text),
        "path_go" => {
            if let (Some(at), Some(path)) = (at, typed) {
                app.open(at.machine, path.trim().to_string(), None);
            }
        }
        "filter" => app.change(|s| {
            s.filter = text;
            s.results = None;
        }),
        "unfilter" => app.change(|s| {
            s.filter.clear();
            s.results = None;
        }),
        "find" => app.search(false),
        "grep" => app.search(true),
        "entries" | "open" => app.pick(&text),
        "found" => {
            if let Ok(i) = index {
                app.pick_found(i);
            }
        }
        "new_file" => app.ask_name(Naming::File),
        "new_folder" => app.ask_name(Naming::Folder),
        "rename" => app.ask_name(Naming::Rename(text)),
        "delete" => app.delete(&text),
        "download" => app.download(&text),
        "copy_path" => app.copy_path(&text),
        "send_file" => app.send_picked(false),
        "send_folder" => app.send_picked(true),
        "dots" => app.set(|kept| kept.no_dots = !kept.no_dots),
        "sort:name" => app.set(|kept| kept.sort = Sort::Name),
        "sort:date" => app.set(|kept| kept.sort = Sort::Date),
        "sort:size" => app.set(|kept| kept.sort = Sort::Size),
        action => match (action.split_once(':'), at) {
            (Some(("at", dir)), Some(at)) => app.go(Place {
                dir: dir.to_string(),
                ..at
            }),
            (Some(("stop", id)), _) => {
                if let Ok(id) = id.parse() {
                    app.give_up(id);
                }
            }
            _ => {}
        },
    }
}

/// The system ends the plugin with `SIGTERM` when the editor was killed: its
/// connections must not outlive it.
fn stop_when_told(app: App) {
    use tokio::signal::unix::{signal, SignalKind};
    std::thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        let told = runtime.block_on(async {
            match signal(SignalKind::terminate()) {
                Ok(mut signal) => signal.recv().await.is_some(),
                Err(_) => false,
            }
        });
        if told {
            app.stop();
            std::process::exit(0);
        }
    });
}

fn main() -> std::io::Result<()> {
    // `ssh` runs this program to ask a question.
    if let Some(code) = askpass::asked() {
        std::process::exit(code);
    }
    run(Remote::default())
}
