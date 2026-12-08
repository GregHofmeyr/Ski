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

/// The `.zshrc` Ski writes into its `ZDOTDIR`; the user's own is sourced, never edited.
pub(super) fn zshrc() -> &'static str {
    r#"# Written by Ski for its in-app terminal; your own ~/.zshrc is sourced below.
ZDOTDIR="${SKI_REAL_HOME:-$HOME}"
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

/// The `.zshenv` beside it: the user's own, if any. `ZDOTDIR` stays Ski's until `.zshrc` runs.
fn zshenv() -> &'static str {
    r#"# Written by Ski for its in-app terminal; your own ~/.zshenv is sourced below.
[[ -r "${SKI_REAL_HOME:-$HOME}/.zshenv" ]] && source "${SKI_REAL_HOME:-$HOME}/.zshenv"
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
}

impl TerminalPane {
    /// The user's shell in `cwd`, or for a remote folder the given command (`ssh …`), which does not follow.
    pub(super) fn spawn(ctx: &egui::Context, id: u64, cwd: &Path, remote: Option<Vec<String>>) -> io::Result<Self> {
        match remote {
            Some(argv) if !argv.is_empty() => Self::start(ctx, id, cwd, argv[0].clone(), argv[1..].to_vec(), HashMap::new(), None),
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
        Ok(Self { backend, events, follow, exited: false, last_sent: None })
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
