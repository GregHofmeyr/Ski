Vendored from github.com/Harzu/egui_term (main @ 31bbc7a, MIT) for Ski's egui 0.37. Ski's changes:

- Cargo.toml: egui 0.37 instead of the workspace's 0.35 (the code builds unchanged).
- BackendSettings::env: extra environment for the shell, passed to alacritty's tty::Options.
- TerminalView::on_copy: copied text goes to a callback instead of egui's clipboard, which Ski builds without.
- Keyboard, text and paste events follow the focus wherever the pointer is; mouse events still need the pointer.
- The pty event thread ends quietly when the receiver or the terminal is gone, instead of panicking or spinning.
- view.rs process_input: checks `Memory::has_focus(id)` rather than `Response::has_focus`, which also wants the window focused.
