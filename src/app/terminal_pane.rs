//! The in-app terminal: a shell in the other side of a split, drawn with the vendored `egui_term`.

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
