Vendored from github.com/Harzu/egui_term (main @ 31bbc7a, MIT) for Ski's egui 0.37. Ski's changes:

- Cargo.toml: egui 0.37 instead of the workspace's 0.35 (the code builds unchanged).
- BackendSettings::env: extra environment for the shell, passed to alacritty's tty::Options.
- TerminalView::on_copy: copied text goes to a callback instead of egui's clipboard, which Ski builds without.
- Keyboard, text and paste events follow the focus wherever the pointer is; mouse events still need the pointer.
- The pty event thread ends quietly when the receiver or the terminal is gone, instead of panicking or spinning.
- view.rs process_input: checks `Memory::has_focus(id)` rather than `Response::has_focus`, which also wants the window focused.
- view.rs focus: requests focus only when no other widget has it, and locks Escape/Tab/arrows to the terminal (EventFilter).
- view.rs paste/copy: `Event::Paste` always writes the text (bracketed when the shell enabled BRACKETED_PASTE, ESC stripped); `Event::Copy` always copies. The upstream ^V/^C "hotfix" is gone: Ski's raw input hook decides which keys paste and copy.
- backend: only Exit/ChildExit go to the app's channel; `set_visible(false)` stops repaints on output for a terminal the app doesn't show.
