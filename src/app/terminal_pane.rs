//! The in-app terminal: a shell in the other side of a split, drawn with the vendored `egui_term`.
//!
//! zsh starts with a Ski-owned `ZDOTDIR` whose files source the user's own and add one thing: a
//! `zle -F` handler on a FIFO. Ski writes a folder to the FIFO when the folder pane moves, and zsh
//! itself changes to it, only while waiting at a prompt with an empty line (see `zshrc`).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui;

use super::{ConfirmAction, Dialog, SkiApp};
use crate::i18n::tr;
use crate::ui::theme::SerpantinumTheme;

/// The `.zshrc` Ski writes into its `ZDOTDIR`; the user's own is sourced, never edited.
pub(super) fn zshrc() -> &'static str {
    r#"# Written by Ski for its in-app terminal; your own .zshrc is sourced below.
ZDOTDIR="${SKI_USER_ZDOTDIR:-${SKI_REAL_HOME:-$HOME}}"
[[ -r "$ZDOTDIR/.zshrc" ]] && source "$ZDOTDIR/.zshrc"
setopt HIST_IGNORE_SPACE
if [[ -n "$SKI_CD_FIFO" && -p "$SKI_CD_FIFO" ]]; then
  exec {_ski_cd_fd}<>"$SKI_CD_FIFO"
  _ski_cd_widget() {
    local dir
    IFS= read -r -u $_ski_cd_fd dir || return
    [[ -z $BUFFER && -d $dir ]] || return
    builtin cd -- "$dir" && zle reset-prompt
  }
  zle -N _ski_cd_widget
  _ski_cd_ready() { zle _ski_cd_widget }
  zle -F $_ski_cd_fd _ski_cd_ready
fi
"#
}

/// The `.zshenv` beside it. The user's `~/.zshenv` runs as it would without Ski (with no `ZDOTDIR`
/// set, so one that picks its own folder, such as `~/.config/zsh`, still does); the folder it chose
/// is kept for `.zshrc`, and `ZDOTDIR` goes back to Ski's so zsh reads Ski's `.zshrc` next.
fn zshenv() -> &'static str {
    r#"# Written by Ski for its in-app terminal; your own ~/.zshenv is sourced below.
_ski_zdotdir="$ZDOTDIR"
unset ZDOTDIR
[[ -r "${SKI_REAL_HOME:-$HOME}/.zshenv" ]] && source "${SKI_REAL_HOME:-$HOME}/.zshenv"
export SKI_USER_ZDOTDIR="${ZDOTDIR:-${SKI_REAL_HOME:-$HOME}}"
export ZDOTDIR="$_ski_zdotdir"
unset _ski_zdotdir
"#
}

fn runtime_dir() -> PathBuf {
    dirs::runtime_dir().unwrap_or_else(std::env::temp_dir).join("ski")
}

pub(super) struct TerminalPane {
    pub(super) backend: egui_term::TerminalBackend,
    events: mpsc::Receiver<(u64, egui_term::PtyEvent)>,
    /// The FIFO zsh reads folders from; `None` when this terminal does not follow (remote, not zsh).
    follow: Option<PathBuf>,
    exited: bool,
    last_sent: Option<PathBuf>,
    /// Shown at least once: the frame that opens it may still hold the key that opened it.
    drawn: bool,
}

impl TerminalPane {
    /// The user's shell in `cwd`, or for a remote folder the given command (`ssh …`), which does not follow.
    pub(super) fn spawn(ctx: &egui::Context, id: u64, cwd: &Path, remote: Option<Vec<String>>) -> io::Result<Self> {
        match remote {
            Some(argv) if !argv.is_empty() => Self::start(ctx, id, cwd, argv[0].clone(), argv[1..].to_vec(), HashMap::new(), None),
            // Tests never start the user's shell, which would read their config and history
            _ if cfg!(test) => Self::start(ctx, id, cwd, "/bin/cat".to_owned(), Vec::new(), HashMap::new(), None),
            _ => {
                let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".to_owned());
                Self::spawn_shell(ctx, id, cwd, &shell, HashMap::new())
            }
        }
    }

    /// `shell` in `cwd` with `env` added; zsh gets Ski's `ZDOTDIR` and follows the folder pane.
    pub(super) fn spawn_shell(ctx: &egui::Context, id: u64, cwd: &Path, shell: &str, mut env: HashMap<String, String>) -> io::Result<Self> {
        let is_zsh = Path::new(shell).file_name().is_some_and(|n| n == "zsh");
        let mut follow = None;
        if is_zsh {
            let dir = runtime_dir();
            let zdotdir = dir.join("zsh");
            std::fs::create_dir_all(&zdotdir)?;
            std::fs::write(zdotdir.join(".zshrc"), zshrc())?;
            std::fs::write(zdotdir.join(".zshenv"), zshenv())?;
            let fifo = dir.join(format!("term-{}-{id}.fifo", std::process::id()));
            let _ = std::fs::remove_file(&fifo);
            let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).map_err(io::Error::other)?;
            // SAFETY: a valid NUL-terminated path
            if unsafe { libc::mkfifo(path.as_ptr(), 0o600) } == 0 {
                env.insert("SKI_CD_FIFO".into(), fifo.display().to_string());
                follow = Some(fifo);
            }
            env.insert("ZDOTDIR".into(), zdotdir.display().to_string());
        }
        Self::start(ctx, id, cwd, shell.to_owned(), Vec::new(), env, follow)
    }

    fn start(ctx: &egui::Context, id: u64, cwd: &Path, shell: String, args: Vec<String>, env: HashMap<String, String>, follow: Option<PathBuf>) -> io::Result<Self> {
        let (tx, events) = mpsc::channel();
        let settings = egui_term::BackendSettings { shell, args, working_directory: Some(cwd.to_path_buf()), env };
        let backend = egui_term::TerminalBackend::new(id, ctx.clone(), tx, settings).map_err(io::Error::other)?;
        Ok(Self { backend, events, follow, exited: false, last_sent: None, drawn: false })
    }

    /// The shell's pid (it leads its own process group and session).
    pub(super) fn shell_pid(&self) -> i32 {
        self.backend.pty_id() as i32
    }

    /// A command runs in the foreground: the terminal's foreground group is not the shell's.
    pub(super) fn is_busy(&self) -> bool {
        let pid = self.shell_pid();
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
        // After "pid (comm)": state ppid pgrp session tty_nr tpgid …
        let tpgid = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(5)).and_then(|f| f.parse::<i32>().ok());
        tpgid.is_some_and(|t| t > 0 && t != pid)
    }

    /// Ask zsh to change to `dir`. zsh does it only while waiting at a prompt with an empty line
    /// (see `zshrc`); a write that can't go through now is dropped, and the next move tries again.
    pub(super) fn follow_to(&mut self, dir: &Path) {
        let Some(fifo) = &self.follow else { return };
        if self.last_sent.as_deref() == Some(dir) {
            return;
        }
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let line = format!("{}\n", dir.display());
        // No reader yet, or a full pipe: never block the window for it
        let sent = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(fifo).and_then(|mut f| f.write_all(line.as_bytes()));
        if sent.is_ok() {
            self.last_sent = Some(dir.to_path_buf());
        }
    }

    /// Take in what the shell reported; true once it has exited.
    pub(super) fn poll(&mut self) -> bool {
        while let Ok((_, event)) = self.events.try_recv() {
            if matches!(event, egui_term::PtyEvent::Exit | egui_term::PtyEvent::ChildExit(_)) {
                self.exited = true;
            }
        }
        self.exited
    }
}

/// What closes a terminal that is running a command, held while Ski asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalClose {
    /// F4 or the menu: just the terminal.
    Pane,
    /// Unsplitting the tab.
    Split,
    /// Closing the tab with this id.
    Tab(u64),
    /// Closing the window.
    Window,
}

fn hex(c: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

/// The terminal's colours from Ski's theme, so it sits in the window like the panes beside it.
fn terminal_theme(theme: &SerpantinumTheme) -> egui_term::TerminalTheme {
    let base = egui_term::ColorPalette::default();
    let palette = egui_term::ColorPalette {
        foreground: hex(theme.text),
        background: hex(theme.base),
        black: hex(theme.surface1),
        red: hex(theme.red),
        green: hex(theme.green),
        yellow: hex(theme.yellow),
        blue: hex(theme.blue),
        magenta: hex(theme.mauve),
        white: hex(theme.subtext1),
        bright_black: hex(theme.surface2),
        bright_red: hex(theme.red),
        bright_green: hex(theme.green),
        bright_yellow: hex(theme.peach),
        bright_blue: hex(theme.blue),
        bright_magenta: hex(theme.mauve),
        bright_white: hex(theme.text),
        dim_foreground: hex(theme.subtext0),
        ..base
    };
    egui_term::TerminalTheme::new(Box::new(palette))
}

impl SkiApp {
    /// F4: a terminal in the other side of the split (splitting first), or close it again.
    pub(super) fn toggle_terminal(&mut self) {
        if self.picking() {
            return;
        }
        if self.tabs[self.active_tab].split.as_ref().is_some_and(|s| s.terminal.is_some()) {
            if !self.ask_before_closing_terminal(self.active_tab, TerminalClose::Pane) {
                self.drop_terminal();
            }
            return;
        }
        if !self.is_split() {
            self.toggle_split();
        }
        let dir = self.current_path.clone();
        // On an SSH server the terminal logs in there, in the same folder, and does not follow
        let remote = crate::fs::network::address_of(&dir)
            .filter(|a| a.scheme == crate::fs::network::Scheme::Sftp)
            .map(|a| crate::fs::terminal::ssh_command(a.user.as_deref(), &a.host, a.port, &a.path));
        let cwd = if dir.is_dir() { dir } else { dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")) };
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        match TerminalPane::spawn(&self.ctx, id, &cwd, remote) {
            Ok(pane) => {
                if let Some(split) = self.tabs[self.active_tab].split.as_mut() {
                    split.terminal = Some(pane);
                    split.terminal_focused = true;
                }
            }
            Err(err) => self.set_toast(err.to_string()),
        }
    }

    /// Close the terminal on screen; the folder beside it comes back.
    fn drop_terminal(&mut self) {
        if let Some(split) = self.tabs[self.active_tab].split.as_mut() {
            split.terminal = None;
            split.terminal_focused = false;
        }
    }

    /// When tab `idx` holds a terminal running a command, ask before `then` closes it. True when asking.
    pub(super) fn ask_before_closing_terminal(&mut self, idx: usize, then: TerminalClose) -> bool {
        if !self.tabs[idx].split.as_ref().and_then(|s| s.terminal.as_ref()).is_some_and(TerminalPane::is_busy) {
            return false;
        }
        self.ask_to_close_terminals(then);
        true
    }

    fn ask_to_close_terminals(&mut self, then: TerminalClose) {
        self.dialog = Some(Dialog::Confirm {
            title: tr("A command is still running in the terminal").to_owned(),
            body: tr("Closing the terminal stops it.").to_owned(),
            confirm: tr("Close anyway").to_owned(),
            action: ConfirmAction::CloseTerminal(then),
        });
    }

    /// "Close anyway": drop the terminal, then do what was asked.
    pub(super) fn close_terminal_anyway(&mut self, what: TerminalClose) {
        match what {
            TerminalClose::Pane => self.drop_terminal(),
            TerminalClose::Split => {
                self.drop_terminal();
                self.toggle_split();
            }
            TerminalClose::Tab(id) => {
                if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
                    if let Some(split) = self.tabs[idx].split.as_mut() {
                        split.terminal = None;
                        split.terminal_focused = false;
                    }
                    let ctx = self.ctx.clone();
                    self.close_tab(&ctx, idx);
                }
            }
            TerminalClose::Window => {
                self.drop_all_terminals();
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn drop_all_terminals(&mut self) {
        for split in self.tabs.iter_mut().filter_map(|t| t.split.as_mut()) {
            split.terminal = None;
            split.terminal_focused = false;
        }
    }

    /// The window was asked to close: with a command running in any tab's terminal the close
    /// waits for an answer (true); otherwise the terminals end with the window.
    pub(super) fn close_window_terminals(&mut self, ctx: &egui::Context) -> bool {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return false;
        }
        let busy = self.tabs.iter().filter_map(|t| t.split.as_ref()).filter_map(|s| s.terminal.as_ref()).any(TerminalPane::is_busy);
        if busy {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            let asking = matches!(&self.dialog, Some(Dialog::Confirm { action: ConfirmAction::CloseTerminal(_), .. }));
            if !asking {
                self.ask_to_close_terminals(TerminalClose::Window);
            }
            return true;
        }
        self.drop_all_terminals();
        false
    }

    /// The tab on screen shows a terminal and it has the keyboard.
    pub(super) fn terminal_has_keyboard(&self) -> bool {
        self.tabs[self.active_tab].split.as_ref().is_some_and(|s| s.terminal.is_some() && s.terminal_focused)
    }

    /// Once per frame: the terminal follows the folder pane to a local folder. Virtual folders,
    /// searches and remote folders leave it where it is.
    pub(super) fn follow_terminal(&mut self) {
        let dir = &self.current_path;
        let local = dir.is_dir() && !crate::fs::places::is_virtual(dir) && crate::fs::network::address_of(dir).is_none();
        if !local || !self.search_query.trim().is_empty() {
            return;
        }
        let dir = dir.clone();
        if let Some(pane) = self.tabs[self.active_tab].split.as_mut().and_then(|s| s.terminal.as_mut()) {
            pane.follow_to(&dir);
        }
    }

    /// Once per frame: a terminal whose shell ended closes, and the folder beside it comes back.
    pub(super) fn poll_terminal(&mut self) {
        let Some(split) = self.tabs[self.active_tab].split.as_mut() else { return };
        if split.terminal.as_mut().is_some_and(TerminalPane::poll) {
            split.terminal = None;
            split.terminal_focused = false;
        }
    }

    /// Draw the terminal over the partner side; a click in either pane gives it the keyboard.
    /// Returns the rect that has the keyboard, for the focus outline.
    pub(super) fn render_terminal_pane(&mut self, ui: &mut egui::Ui, live_rect: egui::Rect, rect: egui::Rect) -> egui::Rect {
        let theme = terminal_theme(&self.theme);
        let font = egui_term::TerminalFont::new(egui_term::FontSettings { font_type: egui::FontId::monospace(crate::ui::material::FONT_BODY) });
        let pressed = ui.input(|i| i.pointer.primary_pressed().then(|| i.pointer.interact_pos()).flatten());
        let Some(split) = self.tabs[self.active_tab].split.as_mut() else { return live_rect };
        if let Some(pos) = pressed {
            if rect.contains(pos) {
                split.terminal_focused = true;
            } else if live_rect.contains(pos) {
                split.terminal_focused = false;
            }
        }
        let Some(pane) = split.terminal.as_mut() else { return live_rect };
        // Keys handled this frame (F4, the menu's Enter) were for Ski, not for the new shell
        let focused = split.terminal_focused && std::mem::replace(&mut pane.drawn, true);
        let inner = rect.shrink(8.0);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        // Ski hands egui's copied text on to the system clipboard (see `copy_text_out`)
        let ctx = ui.ctx().clone();
        let view = egui_term::TerminalView::new(&mut child, &mut pane.backend)
            .set_focus(focused)
            .set_theme(theme)
            .set_font(font)
            .set_size(inner.size())
            .on_copy(move |text| ctx.copy_text(text));
        child.add(view);
        if focused { rect } else { live_rect }
    }
}

impl Drop for TerminalPane {
    fn drop(&mut self) {
        // The shell and whatever it started in its group; the backend's own shutdown follows
        let pid = self.shell_pid();
        if pid > 0 {
            // SAFETY: signalling a process group we started
            unsafe { libc::killpg(pid, libc::SIGHUP) };
        }
        if let Some(fifo) = &self.follow {
            let _ = std::fs::remove_file(fifo);
        }
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn backend(shell: &str, args: &[&str], cwd: Option<PathBuf>, env: HashMap<String, String>) -> (egui_term::TerminalBackend, mpsc::Receiver<(u64, egui_term::PtyEvent)>, egui::Context) {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let settings = egui_term::BackendSettings { shell: shell.into(), args: args.iter().map(|a| a.to_string()).collect(), working_directory: cwd, env };
        (egui_term::TerminalBackend::new(0, ctx.clone(), tx, settings).expect("spawned"), rx, ctx)
    }

    pub(super) fn screen_text(backend: &mut egui_term::TerminalBackend) -> String {
        backend.sync().grid.display_iter().map(|cell| cell.c).collect()
    }

    /// Waits up to `secs` for `want` to show on the terminal's screen.
    pub(super) fn wait_for_text(backend: &mut egui_term::TerminalBackend, want: &str, secs: u64) -> bool {
        let until = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < until {
            if screen_text(backend).contains(want) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn draw(ctx: &egui::Context, backend: &mut egui_term::TerminalBackend, events: Vec<egui::Event>) {
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 400.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            let view = egui_term::TerminalView::new(ui, backend).set_focus(true).set_size(egui::vec2(600.0, 360.0));
            ui.add(view);
        });
        out.textures_delta.clear();
    }

    /// A zsh that reads none of the user's files and keeps its history in `home`.
    pub(super) fn test_zsh(id: u64, cwd: &std::path::Path, home: &std::path::Path) -> Option<super::TerminalPane> {
        if !std::path::Path::new("/usr/bin/zsh").exists() {
            return None;
        }
        let env = HashMap::from([
            ("SKI_REAL_HOME".to_string(), home.display().to_string()),
            ("HISTFILE".to_string(), home.join("history").display().to_string()),
            ("PS1".to_string(), "ski-ready%# ".to_string()),
        ]);
        Some(super::TerminalPane::spawn_shell(&egui::Context::default(), id, cwd, "/usr/bin/zsh", env).expect("zsh starts"))
    }

    pub(super) fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ski_term_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    pub(super) fn type_in(pane: &mut super::TerminalPane, text: &str) {
        pane.backend.process_command(egui_term::BackendCommand::Write(text.as_bytes().to_vec()));
    }

    fn eventually(secs: f32, mut ok: impl FnMut() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs_f32(secs);
        while Instant::now() < until {
            if ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn app_in(name: &str) -> (crate::app::SkiApp, PathBuf) {
        let base = temp(name);
        std::fs::create_dir_all(base.join("a")).unwrap();
        std::fs::create_dir_all(base.join("b")).unwrap();
        let ctx = egui::Context::default();
        let mut app = crate::app::SkiApp::new(base.join("a"), crate::ui::theme::SerpantinumTheme::default(), crate::settings::Settings::default(), &ctx);
        app.reload_items();
        (app, base)
    }

    fn split(app: &crate::app::SkiApp) -> &crate::app::split::Split {
        app.tabs[app.active_tab].split.as_ref().expect("split")
    }

    #[test]
    fn f4_opens_terminal_beside_the_folder_and_closes_it() {
        let (mut app, base) = app_in("f4");
        app.toggle_terminal();
        assert!(app.is_split(), "an unsplit tab splits for the terminal");
        assert!(split(&app).terminal.is_some() && split(&app).terminal_focused);
        assert_eq!(split(&app).partner.current_path, base.join("a"), "the folder side stays underneath");
        app.toggle_terminal();
        assert!(app.is_split() && split(&app).terminal.is_none() && !split(&app).terminal_focused);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn terminal_replaces_the_non_focused_folder_until_closed() {
        let (mut app, base) = app_in("replace");
        app.toggle_split();
        app.tabs[app.active_tab].split.as_mut().unwrap().partner.current_path = base.join("b");
        app.toggle_terminal();
        assert_eq!(split(&app).partner.current_path, base.join("b"));
        app.toggle_terminal();
        assert_eq!(split(&app).partner.current_path, base.join("b"), "the folder comes back");
        assert_eq!(app.current_path, base.join("a"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn switch_pane_moves_between_folder_and_terminal() {
        let (mut app, base) = app_in("switch");
        let ctx = app.ctx.clone();
        app.toggle_terminal();
        app.switch_pane_pending = true;
        assert!(app.act_on_switch_pane(&ctx));
        assert!(!split(&app).terminal_focused, "back to the folder");
        assert_eq!(app.current_path, base.join("a"), "the folder pane stays the same folder");
        app.switch_pane_pending = true;
        app.act_on_switch_pane(&ctx);
        assert!(split(&app).terminal_focused);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn shell_exit_closes_the_terminal() {
        let (mut app, base) = app_in("exit_closes");
        app.toggle_terminal();
        // Under test the terminal runs cat, which ends at end of input
        let term = app.tabs[app.active_tab].split.as_mut().unwrap().terminal.as_mut().unwrap();
        type_in(term, "\u{4}");
        assert!(eventually(3.0, || {
            app.poll_terminal();
            split(&app).terminal.is_none()
        }), "the terminal closed when its shell ended");
        assert!(app.is_split() && !split(&app).terminal_focused);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unsplit_closes_the_terminal() {
        let (mut app, base) = app_in("unsplit");
        app.toggle_terminal();
        let pid = split(&app).terminal.as_ref().unwrap().shell_pid();
        app.toggle_split();
        assert!(!app.is_split());
        assert!(eventually(1.0, || unsafe { libc::kill(pid, 0) } != 0), "its shell ended");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    fn ctrl_shift() -> egui::Modifiers {
        egui::Modifiers { ctrl: true, command: true, shift: true, ..Default::default() }
    }

    fn hooked(app: &mut crate::app::SkiApp, event: egui::Event) -> egui::Event {
        let ctx = app.ctx.clone();
        let mut raw = egui::RawInput { events: vec![event], ..Default::default() };
        eframe::App::raw_input_hook(app, &ctx, &mut raw);
        raw.events.pop().expect("event kept")
    }

    #[test]
    fn ctrl_c_reaches_the_shell_while_the_terminal_has_the_keyboard() {
        let (mut app, base) = app_in("ctrl_c");
        app.toggle_terminal();
        let event = hooked(&mut app, key(egui::Key::C, egui::Modifiers::COMMAND));
        assert!(matches!(event, egui::Event::Key { key: egui::Key::C, .. }), "the shell gets ^C, got {event:?}");
        app.tabs[app.active_tab].split.as_mut().unwrap().terminal_focused = false;
        assert!(matches!(hooked(&mut app, key(egui::Key::C, egui::Modifiers::COMMAND)), egui::Event::Copy), "the folder pane still copies");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ctrl_shift_c_and_v_copy_and_paste_in_the_terminal() {
        let (mut app, base) = app_in("ctrl_shift");
        app.toggle_terminal();
        assert!(matches!(hooked(&mut app, key(egui::Key::C, ctrl_shift())), egui::Event::Copy));
        assert!(matches!(hooked(&mut app, key(egui::Key::V, ctrl_shift())), egui::Event::Paste(_)));
        assert!(matches!(hooked(&mut app, key(egui::Key::V, egui::Modifiers::COMMAND)), egui::Event::Key { key: egui::Key::V, .. }), "plain Ctrl+V is the shell's");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// One frame of the split with a terminal, keys handled as Ski handles them each frame.
    fn frame(app: &mut crate::app::SkiApp, events: Vec<egui::Event>) {
        frame_with(app, events, true);
    }

    fn frame_with(app: &mut crate::app::SkiApp, events: Vec<egui::Event>, window_focused: bool) {
        let ctx = app.ctx.clone();
        let mut raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))), events, focused: window_focused, ..Default::default() };
        eframe::App::raw_input_hook(app, &ctx, &mut raw);
        let mut out = ctx.run_ui(raw, |ui| {
            // As in `ui`: keys first, then the panes
            app.handle_keyboard_inputs(ui.ctx());
            app.render_split(ui);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn typing_in_the_app_reaches_the_terminal() {
        let (mut app, base) = app_in("typing");
        app.toggle_terminal();
        for _ in 0..3 {
            frame(&mut app, vec![]);
        }
        // Keys sent to a window the compositor hasn't focused (as tools and tests do) still count
        frame_with(&mut app, vec![egui::Event::Text("zq".into()), key(egui::Key::Enter, egui::Modifiers::NONE)], false);
        let term = app.tabs[app.active_tab].split.as_mut().unwrap().terminal.as_mut().unwrap();
        assert!(wait_for_text(&mut term.backend, "zq", 2), "typed text reached the shell: {:?}", screen_text(&mut term.backend).trim());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_key_that_opens_the_terminal_is_not_typed_into_it() {
        let (mut app, base) = app_in("f4_leak");
        frame(&mut app, vec![]);
        frame(&mut app, vec![key(egui::Key::F4, egui::Modifiers::NONE)]);
        assert!(split(&app).terminal.is_some(), "F4 opened it");
        for _ in 0..3 {
            frame(&mut app, vec![]);
        }
        frame(&mut app, vec![egui::Event::Text("ok".into()), key(egui::Key::Enter, egui::Modifiers::NONE)]);
        let term = app.tabs[app.active_tab].split.as_mut().unwrap().terminal.as_mut().unwrap();
        assert!(wait_for_text(&mut term.backend, "ok", 2));
        let text = screen_text(&mut term.backend);
        assert!(!text.contains("^[") && !text.contains("OS"), "F4 leaked in: {:?}", text.trim());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ski_shortcuts_stay_quiet_while_typing_in_the_terminal() {
        let (mut app, base) = app_in("quiet");
        std::fs::write(base.join("a/file.txt"), "x").unwrap();
        app.reload_items();
        app.toggle_terminal();
        app.select_path(&base.join("a/file.txt"));
        let before = app.selected_paths();
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        frame(&mut app, vec![key(egui::Key::A, egui::Modifiers::COMMAND), key(egui::Key::Backspace, egui::Modifiers::NONE), key(egui::Key::J, egui::Modifiers::NONE), egui::Event::Text("j".into())]);
        assert_eq!(app.selected_paths(), before, "Ctrl+A didn't select all");
        assert_eq!(app.current_path, base.join("a"), "Backspace didn't go up");
        assert!(app.dialog.is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn f4_and_f6_work_from_inside_the_terminal() {
        let (mut app, base) = app_in("f4_inside");
        app.toggle_terminal();
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        frame(&mut app, vec![key(egui::Key::F6, egui::Modifiers::NONE)]);
        assert!(!split(&app).terminal_focused, "F6 left the terminal");
        frame(&mut app, vec![key(egui::Key::F6, egui::Modifiers::NONE)]);
        assert!(split(&app).terminal_focused, "F6 went back");
        frame(&mut app, vec![]);
        frame(&mut app, vec![key(egui::Key::F4, egui::Modifiers::NONE)]);
        assert!(split(&app).terminal.is_none(), "F4 closed it from inside");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn shell_cwd(pane: &super::TerminalPane) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{}/cwd", pane.shell_pid())).ok()
    }

    #[test]
    fn follows_at_an_idle_empty_prompt() {
        let (cwd, home, other) = (temp("follow_a"), temp("follow_home"), temp("follow_b"));
        let Some(mut pane) = test_zsh(10, &cwd, &home) else { return };
        assert!(wait_for_text(&mut pane.backend, "ski-ready", 3));
        pane.follow_to(&other);
        assert!(eventually(2.0, || shell_cwd(&pane).as_deref() == Some(other.as_path())), "cwd: {:?}", shell_cwd(&pane));
        type_in(&mut pane, "fc -ln 1\r");
        std::thread::sleep(Duration::from_millis(300));
        assert!(!screen_text(&mut pane.backend).contains("cd "), "the cd stays out of history");
    }

    #[test]
    fn never_touches_a_half_typed_line() {
        let (cwd, home, other) = (temp("half_a"), temp("half_home"), temp("half_b"));
        let Some(mut pane) = test_zsh(11, &cwd, &home) else { return };
        assert!(wait_for_text(&mut pane.backend, "ski-ready", 3));
        type_in(&mut pane, "echo half");
        std::thread::sleep(Duration::from_millis(200));
        pane.follow_to(&other);
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(shell_cwd(&pane).as_deref(), Some(cwd.as_path()), "didn't move with a line half typed");
        type_in(&mut pane, "-typed\r");
        assert!(wait_for_text(&mut pane.backend, "half-typed", 2), "the line was left alone: {}", screen_text(&mut pane.backend).trim());
    }

    #[test]
    fn waits_out_a_busy_shell() {
        let (cwd, home, other) = (temp("busyf_a"), temp("busyf_home"), temp("busyf_b"));
        let Some(mut pane) = test_zsh(12, &cwd, &home) else { return };
        assert!(wait_for_text(&mut pane.backend, "ski-ready", 3));
        type_in(&mut pane, "sleep 1.5\r");
        assert!(eventually(1.0, || pane.is_busy()));
        pane.follow_to(&other);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(shell_cwd(&pane).as_deref(), Some(cwd.as_path()), "nothing runs while a command does");
        assert!(eventually(3.0, || shell_cwd(&pane).as_deref() == Some(other.as_path())), "follows once idle again");
    }

    #[test]
    fn a_zdotdir_chosen_in_zshenv_is_honoured() {
        // Like a setup that keeps its zsh files in ~/.config/zsh: ~/.zshenv points ZDOTDIR there
        let (cwd, home, other) = (temp("zdot_a"), temp("zdot_home"), temp("zdot_b"));
        let zdot = home.join(".config/zsh");
        std::fs::create_dir_all(&zdot).unwrap();
        std::fs::write(home.join(".zshenv"), "export ZDOTDIR=\"${ZDOTDIR:-$SKI_REAL_HOME/.config/zsh}\"\nsource $ZDOTDIR/.zshenv\n").unwrap();
        std::fs::write(zdot.join(".zshenv"), "export SKI_TEST_ENV=from-zdotdir\n").unwrap();
        std::fs::write(zdot.join(".zshrc"), "PS1='custom-ready%# '\n").unwrap();
        let Some(mut pane) = test_zsh(14, &cwd, &home) else { return };
        assert!(wait_for_text(&mut pane.backend, "custom-ready", 3), "the user's own zshrc ran: {}", screen_text(&mut pane.backend).trim());
        type_in(&mut pane, "echo env=$SKI_TEST_ENV\r");
        assert!(wait_for_text(&mut pane.backend, "env=from-zdotdir", 2));
        pane.follow_to(&other);
        assert!(eventually(2.0, || shell_cwd(&pane).as_deref() == Some(other.as_path())), "still follows");
    }

    #[test]
    fn folder_pane_moves_lead_the_terminal() {
        let (mut app, base) = app_in("lead");
        let home = temp("lead_home");
        app.toggle_terminal();
        let Some(mut pane) = test_zsh(13, &base.join("a"), &home) else { return };
        assert!(wait_for_text(&mut pane.backend, "ski-ready", 3));
        app.tabs[app.active_tab].split.as_mut().unwrap().terminal = Some(pane);
        app.current_path = base.join("b");
        app.follow_terminal();
        let pane = split(&app).terminal.as_ref().unwrap();
        assert!(eventually(2.0, || shell_cwd(pane).as_deref() == Some(base.join("b").as_path())));
        let _ = std::fs::remove_dir_all(&base);
    }

    impl crate::app::SkiApp {
        /// Press "Close anyway" in the terminal question.
        fn confirm_close_terminal(&mut self) {
            match self.dialog.take() {
                Some(crate::app::Dialog::Confirm { action: crate::app::ConfirmAction::CloseTerminal(what), .. }) => self.close_terminal_anyway(what),
                other => panic!("no terminal question: {:?}", other.is_some()),
            }
        }
    }

    /// A split with a real zsh terminal running `sleep`, so it counts as busy.
    fn busy_app(name: &str) -> Option<(crate::app::SkiApp, PathBuf, i32)> {
        let (mut app, base) = app_in(name);
        let home = temp(&format!("{name}_home"));
        app.toggle_terminal();
        let mut pane = test_zsh(20, &base.join("a"), &home)?;
        assert!(wait_for_text(&mut pane.backend, "ski-ready", 3));
        type_in(&mut pane, "sleep 30\r");
        assert!(eventually(2.0, || pane.is_busy()));
        let pid = pane.shell_pid();
        app.tabs[app.active_tab].split.as_mut().unwrap().terminal = Some(pane);
        Some((app, base, pid))
    }

    fn asks_about_terminal(app: &crate::app::SkiApp) -> bool {
        matches!(&app.dialog, Some(crate::app::Dialog::Confirm { action: crate::app::ConfirmAction::CloseTerminal(_), .. }))
    }

    #[test]
    fn busy_terminal_asks_before_f4_closes_it() {
        let Some((mut app, base, _)) = busy_app("busy_f4") else { return };
        app.toggle_terminal();
        assert!(asks_about_terminal(&app), "asked first");
        assert!(split(&app).terminal.is_some(), "still open while asking");
        app.confirm_close_terminal();
        assert!(split(&app).terminal.is_none(), "Close anyway closed it");
        // Unsplitting asks too
        let Some((mut app, _, _)) = busy_app("busy_unsplit") else { return };
        app.toggle_split();
        assert!(asks_about_terminal(&app) && app.is_split());
        app.confirm_close_terminal();
        assert!(!app.is_split());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn busy_terminal_asks_before_its_tab_closes() {
        let Some((mut app, base, pid)) = busy_app("busy_tab") else { return };
        let ctx = app.ctx.clone();
        let busy_tab = app.active_tab;
        app.new_tab(base.join("b"));
        app.switch_tab(busy_tab);
        assert_eq!(app.tabs.len(), 2);
        app.close_tab(&ctx, busy_tab);
        assert!(asks_about_terminal(&app) && app.tabs.len() == 2, "asked first");
        app.confirm_close_terminal();
        assert_eq!(app.tabs.len(), 1, "Close anyway closed the tab");
        assert!(eventually(2.0, || unsafe { libc::kill(pid, 0) } != 0), "its shell ended");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn idle_terminal_closes_without_asking() {
        let (mut app, base) = app_in("idle_close");
        app.toggle_terminal();
        app.toggle_terminal();
        assert!(app.dialog.is_none() && split(&app).terminal.is_none());
        app.toggle_terminal();
        app.toggle_split();
        assert!(app.dialog.is_none() && !app.is_split());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn close_request_frame(app: &mut crate::app::SkiApp) -> Vec<egui::ViewportCommand> {
        let ctx = app.ctx.clone();
        let mut raw = egui::RawInput::default();
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        let mut out = ctx.run_ui(raw, |ui| {
            app.close_window_terminals(ui.ctx());
        });
        out.textures_delta.clear();
        out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.commands.clone()).unwrap_or_default()
    }

    #[test]
    fn window_close_drops_all_terminals() {
        let Some((mut app, base, pid)) = busy_app("busy_window") else { return };
        let commands = close_request_frame(&mut app);
        assert!(commands.contains(&egui::ViewportCommand::CancelClose), "held while asking: {commands:?}");
        assert!(asks_about_terminal(&app));
        app.confirm_close_terminal();
        assert!(app.tabs.iter().all(|t| t.split.as_ref().is_none_or(|s| s.terminal.is_none())), "every terminal dropped");
        assert!(eventually(2.0, || unsafe { libc::kill(pid, 0) } != 0), "its shell ended");
        // An idle terminal goes with its window without asking
        let (mut app, base2) = app_in("idle_window");
        app.toggle_terminal();
        let commands = close_request_frame(&mut app);
        assert!(!commands.contains(&egui::ViewportCommand::CancelClose) && app.dialog.is_none());
        assert!(split(&app).terminal.is_none());
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&base2);
    }

    #[test]
    fn zshrc_sources_the_users_config_and_registers_the_cd_handler() {
        let rc = super::zshrc();
        assert!(rc.contains(r#"[[ -r "$ZDOTDIR/.zshrc" ]] && source "$ZDOTDIR/.zshrc""#));
        assert!(rc.contains("setopt HIST_IGNORE_SPACE"));
        assert!(rc.contains("zle -F"));
        assert!(rc.contains("[[ -z $BUFFER"));
    }

    #[test]
    fn busy_while_a_foreground_job_runs() {
        let (cwd, home) = (temp("busy_cwd"), temp("busy_home"));
        let Some(mut pane) = test_zsh(1, &cwd, &home) else { return };
        assert!(wait_for_text(&mut pane.backend, "ski-ready", 3), "prompt: {}", screen_text(&mut pane.backend).trim());
        assert!(!pane.is_busy(), "idle at the prompt");
        type_in(&mut pane, "sleep 3\r");
        assert!(eventually(2.0, || pane.is_busy()), "busy while sleep runs");
    }

    #[test]
    fn shell_exit_is_noticed() {
        let (cwd, home) = (temp("exit_cwd"), temp("exit_home"));
        let Some(mut pane) = test_zsh(2, &cwd, &home) else { return };
        assert!(wait_for_text(&mut pane.backend, "ski-ready", 3));
        type_in(&mut pane, "exit\r");
        assert!(eventually(3.0, || pane.poll()), "exit noticed");
    }

    #[test]
    fn drop_kills_the_shell() {
        let (cwd, home) = (temp("drop_cwd"), temp("drop_home"));
        let Some(mut pane) = test_zsh(3, &cwd, &home) else { return };
        assert!(wait_for_text(&mut pane.backend, "ski-ready", 3));
        let pid = pane.backend.pty_id() as i32;
        drop(pane);
        assert!(eventually(1.0, || unsafe { libc::kill(pid, 0) } != 0), "shell {pid} is gone");
    }

    #[test]
    fn backend_echoes_typed_text_without_the_pointer_over_it() {
        let (mut b, _rx, ctx) = backend("/bin/cat", &[], None, HashMap::new());
        draw(&ctx, &mut b, vec![]);
        draw(&ctx, &mut b, vec![]);
        draw(&ctx, &mut b, vec![egui::Event::Text("abc".into())]);
        assert!(wait_for_text(&mut b, "abc", 2), "typed text reached the shell");
    }

    #[test]
    fn backend_gets_env_and_working_directory() {
        let dir = std::env::temp_dir().join(format!("ski_term_env_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let env = HashMap::from([("SKI_PROBE".to_string(), "yes".to_string())]);
        let (mut b, _rx, _ctx) = backend("/bin/sh", &["-c", "printf '%s:%s' \"$SKI_PROBE\" \"$PWD\"; sleep 2"], Some(dir.clone()), env);
        assert!(wait_for_text(&mut b, &format!("yes:{}", dir.display()), 2), "got: {}", screen_text(&mut b).trim());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_the_event_receiver_does_not_panic() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static PTY_PANICS: AtomicUsize = AtomicUsize::new(0);
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {
            if std::thread::current().name().is_some_and(|n| n.starts_with("pty_event_subscription")) {
                PTY_PANICS.fetch_add(1, Ordering::SeqCst);
            }
        }));
        let (b, rx, _ctx) = backend("/bin/sh", &["-c", "echo x; sleep 0.2"], None, HashMap::new());
        drop(rx);
        std::thread::sleep(Duration::from_millis(800));
        drop(b);
        std::thread::sleep(Duration::from_millis(200));
        let _ = std::panic::take_hook();
        std::panic::set_hook(previous);
        assert_eq!(PTY_PANICS.load(Ordering::SeqCst), 0);
    }
}
