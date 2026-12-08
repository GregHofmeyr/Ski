# Terminal Pane Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An in-app terminal that takes the non-focused side of a split (F4), starts in the focused folder, follows it at an idle prompt, and never steals Ski's shortcuts or loses Ctrl+C.

**Architecture:** Vendor `egui_term` (MIT, alacritty_terminal 0.26) into `vendor/egui_term` with five small patches. A `TerminalPane` (new `src/app/terminal_pane.rs`) owns one backend + shell. `Split` (from split view) gains `terminal: Option<TerminalPane>` drawn over the partner side; the parked folder partner stays underneath and returns when the terminal closes. Folder-following uses a Ski-owned zsh config with a `zle -F` FIFO handler, so a `cd` is only ever run by zsh itself while idle at an empty prompt.

**Tech Stack:** Rust 2024, egui/eframe 0.37 (vendored eframe), alacritty_terminal 0.26, libc (already a dependency), zsh.

**Spec:** `docs/superpowers/specs/2026-12-08-ski-fork-split-terminal-design.md` (section "Terminal pane"). Deviation for Greg's approval: follow-folder uses a `zle -F` FIFO handler instead of OSC 133 prompt markers + injected keystrokes (see Task 5). Same rules (idle prompt, empty line, out of history), less machinery, no keystrokes typed into the line editor.

## Global Constraints

- Branch `terminal-pane` off `origin/split-polish` tip (`6056314`); never commit `docs/superpowers` to it. Merge `--no-ff` into `greg`.
- Build/test at low priority: `nice -n 15 ionice -c3 cargo test -j 8 --locked -- --test-threads=1 --skip clipboard::live`. Don't run `cargo fmt`.
- Every new `tr()` key goes into all 8 catalogs (da, de, es, fr, ru, uk, vi, zh). Never put `#[cfg(test)]` above `tr()` calls in a file (the i18n scanner stops at the first one).
- Tests must not touch Greg's real clipboard, recent history, `~/.zshrc`, or `~/.zsh_history` (point `HISTFILE` at a temp file in any test that starts zsh).
- Keys: `F4` = toggle in-app terminal (new action `toggle_terminal`); existing `open_terminal` (external, `settings.terminal`) default moves to `Shift+F4`. `F6` switches focus out of the terminal.
- Terminals are disabled in file-chooser mode and never restored with the session.
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Ctrl+C in the terminal** must interrupt the running command (send `^C`), not copy; Ctrl+Shift+C/V copy/paste; Ctrl+V outside the terminal keeps Ski's paste. (Task 4 test.)
2. **Typing while the mouse is elsewhere** (over the file pane or off-window) must reach the focused terminal. (Task 1 test.)
3. **A busy shell** (build, `sleep 100`, `vim`) must never receive a `cd`; a half-typed command must never be touched. (Task 5 tests.)
4. **Closing** (F4, tab close, unsplit, window close, shell `exit`) must not leave orphaned shells or panic background threads; a busy terminal asks first. (Tasks 1, 3, 6 tests.)
5. **Ski shortcuts while the terminal is focused** (Delete, bare letters, Ctrl+A, Enter, Backspace) must go to the shell and never act on files. (Task 4 test.)

---

### Task 1: Vendor and patch egui_term

**Files:**
- Create: `vendor/egui_term/` (copy of `Harzu/egui_term` main @ 31bbc7a: `src/`, `LICENSE`, a `Cargo.toml` with `egui = "0.37"`, `alacritty_terminal = "0.26"`, `anyhow`, `open`), `vendor/egui_term/PATCHES.md` (one line per patch)
- Modify: `Cargo.toml` (`egui_term = { path = "vendor/egui_term" }`), `Cargo.lock`
- Test: `vendor/egui_term/src/backend/mod.rs` `#[cfg(test)]` module, or `src/app/terminal_pane.rs` tests if crate-local tests don't run under Ski's test command (Ski's command tests the `ski` bin only — put the tests in Ski).

**Interfaces — Produces (patched egui_term API):**
- `BackendSettings { shell, args, working_directory, env: HashMap<String, String> }` → passed to `tty::Options.env`.
- `TerminalView::on_copy(self, f: impl FnMut(String) + 'a) -> Self` — replaces `layout.ctx.copy_text(data)`; with no callback the copy is dropped.
- Keyboard/text/paste events are processed when the view `has_focus()`, whether or not the pointer is over it (mouse events still need the pointer).
- The pty event thread exits quietly when its receiver is gone (no `panic!`).
- `TerminalBackend::pty_id() -> u32` (exists) is the shell's pid.

- [ ] **Step 1: Write failing tests** in `src/app/terminal_pane.rs` (module skeleton + `mod terminal_pane;` in `app.rs`):
  - `backend_echoes_typed_text_without_the_pointer_over_it`: backend with `shell: "/bin/cat"`, draw a `TerminalView` (focused) in an `egui::Context::run_ui` frame whose input has `Event::Text("abc")` and **no** pointer position; poll frames until `backend.sync()` grid text contains `"abc"` (≤ 2 s).
  - `backend_gets_env_and_working_directory`: `shell: "/bin/sh"`, `args: ["-c", "printf '%s:%s' \"$SKI_PROBE\" \"$PWD\"; sleep 2"]`, env `SKI_PROBE=yes`, cwd temp dir → grid contains `yes:<tempdir>`.
  - `dropping_the_event_receiver_does_not_panic`: create backend with `/bin/sh -c 'echo x; sleep 0.2'`, drop the `Receiver<(u64, PtyEvent)>` right away, wait 1 s, then assert the pty thread didn't panic (install a panic hook counter or check `std::thread::panicking` via a `JoinHandle` exposed for tests — implementer's call; a panic hook that counts panics whose thread name starts with `pty_event_subscription` is enough).
- [ ] **Step 2:** Run — fail (missing crate / missing `env` / pointer gate).
- [ ] **Step 3:** Vendor + apply the four patches; keep upstream code otherwise untouched.
- [ ] **Step 4:** Run the three tests and the full suite — pass; release build has no new warnings.
- [ ] **Step 5: Commit** `feat(terminal): vendor egui_term for egui 0.37 with Ski's patches`.

### Task 2: TerminalPane — spawn, shell config, busy check, close

**Files:**
- Modify: `src/app/terminal_pane.rs`

**Interfaces — Produces:**
- `pub(super) struct TerminalPane { backend: egui_term::TerminalBackend, events: mpsc::Receiver<(u64, egui_term::PtyEvent)>, follow: Option<PathBuf> /* FIFO path; None = not following (remote) */, exited: bool, last_sent: Option<PathBuf> }`
- `pub(super) fn spawn(ctx: &egui::Context, id: u64, cwd: &Path, remote: Option<Vec<String>>) -> io::Result<TerminalPane>` — local: shell = `$SHELL` (fallback `/bin/sh`); if the shell's file name is `zsh`, set `ZDOTDIR` to a Ski-owned dir (`$XDG_RUNTIME_DIR/ski/zsh/`, written fresh each spawn) and `SKI_CD_FIFO` to a new FIFO `$XDG_RUNTIME_DIR/ski/term-<pid>-<id>.fifo` (`libc::mkfifo`, 0600); other shells start plain with `follow = None`. Remote: run the given argv (`fs::terminal::ssh_command(..)`), `follow = None`.
- `pub(super) fn zshrc() -> &'static str` — the Ski-owned `.zshrc` (exact content in Step 3).
- `pub(super) fn is_busy(&self) -> bool` — true when the shell's foreground process group differs from the shell (read field 8 `tpgid` of `/proc/<pty_id>/stat`; compare with the shell pid; unreadable → false).
- `pub(super) fn poll(&mut self) -> bool` — drain events; `PtyEvent::Exit` (or `ChildExit`) sets `exited`; returns true when exited.
- `impl Drop for TerminalPane` — `killpg(pgid_of_shell, SIGHUP)`, remove the FIFO.

- [ ] **Step 1: Write failing tests:**
  - `zshrc_sources_the_users_config_and_registers_the_cd_handler`: `zshrc()` contains `source "$HOME/.zshrc"` guarded by `[[ -r ... ]]`, `setopt HIST_IGNORE_SPACE`, `zle -F`, and `[[ -z $BUFFER ]]`.
  - `busy_while_a_foreground_job_runs`: spawn zsh (skip the test if `/usr/bin/zsh` is missing) with `HISTFILE` in a temp dir and `HOME` pointed at an empty temp dir (so Greg's `.zshrc` isn't sourced in tests — see Step 3's `SKI_REAL_HOME`), write `sleep 3\r` to the pty → within 2 s `is_busy()`; before writing it, `!is_busy()` once the prompt is up.
  - `shell_exit_is_noticed`: spawn, write `exit\r`, poll until `poll()` returns true (≤ 3 s).
  - `drop_kills_the_shell`: spawn, read pid, drop, within 1 s `/proc/<pid>` is gone or a zombie reaped (`kill(pid, 0)` fails).
- [ ] **Step 2:** Run — fail.
- [ ] **Step 3: Implement.** The `.zshrc` written to `ZDOTDIR` (the only zsh file Ski owns; Greg's config is sourced, not edited). Tests set `SKI_REAL_HOME` to an empty dir; production leaves it unset:
```zsh
# Written by Ski for its in-app terminal; your own ~/.zshrc is sourced below.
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
```
  (Also handle `.zshenv`/`.zprofile`: write `ZDOTDIR/.zshenv` that sources `${SKI_REAL_HOME:-$HOME}/.zshenv` if readable.)
- [ ] **Step 4:** Run — pass; full suite.
- [ ] **Step 5: Commit** `feat(terminal): terminal pane with a Ski-owned zsh config`.

### Task 3: Terminal in the split

**Files:**
- Modify: `src/app/split.rs`, `src/app/terminal_pane.rs`, `src/keymap.rs`, `src/app.rs` (menu entry, F4 dispatch), `src/i18n/*.json`

**Interfaces:**
- Consumes: `Split` (split view), `TerminalPane::spawn/poll`.
- Produces:
  - `Split.terminal: Option<TerminalPane>`, `Split.terminal_focused: bool` (the terminal has the keyboard; the folder pane stays the live state either way).
  - `pub(super) fn toggle_terminal(&mut self)` — open: if not split, `toggle_split()` first; spawn in `self.current_path` (remote folder → `ssh_command` argv as F4 does today, follow off); set `terminal_focused = true`. Close: drop the terminal (busy → Task 6 asks first), `terminal_focused = false`. No-op while picking.
  - `Action::ToggleTerminal` (id `"toggle_terminal"`, label `tr("Terminal pane")`, group View, default `["F4"]`); `Action::OpenTerminal` default becomes `["Shift+F4"]`.
  - Folder background menu: `(icons::CONSOLE or nearest existing icon, tr("Open terminal pane") / tr("Close terminal pane"), MenuAction::ToggleTerminal)` after "Open in terminal".
- Drawing: when `terminal` is Some, the partner rect draws the `TerminalView` (theme colours mapped from `self.theme` into `egui_term::TerminalTheme`, font = Ski's monospace at body size) instead of the folder partner; no partner drop zones, no partner click overlay; a click in it sets `terminal_focused = true`; a click in the folder pane sets it false. The focus outline goes round whichever has the keyboard.
- Switch pane (F6/Tab) with a terminal: toggles `terminal_focused` (Tab only from the folder pane; inside the terminal Tab is the shell's).
- Unsplit (F3 / button) drops the terminal too. `poll()` each frame; on exit the terminal closes and the folder partner shows again.
- [ ] **Step 1: Write failing tests** (split.rs tests; use `/bin/cat` via a test-only spawn override or spawn zsh with `SKI_REAL_HOME` — implementer's call):
  - `f4_opens_terminal_beside_the_folder_and_closes_it`: unsplit tab → `toggle_terminal()` → split, terminal Some, `terminal_focused`; partner folder kept; `toggle_terminal()` → terminal None, still split, folder partner unchanged.
  - `terminal_replaces_the_non_focused_folder_until_closed`: split onto `b`, toggle terminal → partner folder still `b` underneath; close → partner `b` shows.
  - `switch_pane_moves_between_folder_and_terminal`.
  - `shell_exit_closes_the_terminal`.
  - `unsplit_closes_the_terminal`.
  - `split_actions_have_ids_and_defaults` extended: `toggle_terminal` = F4, `open_terminal` = Shift+F4.
- [ ] **Step 2:** Run — fail. **Step 3:** Implement. **Step 4:** Run full suite — pass.
- [ ] **Step 5: Commit** `feat(terminal): F4 opens a terminal in the other side of the split`.

### Task 4: Keyboard and clipboard routing

**Files:**
- Modify: `src/app.rs` (`raw_input_hook` clipboard rewriting ~line 2630; `handle_keyboard_inputs`), `src/app/split.rs` (`intercept_switch_pane`), `src/app/terminal_pane.rs`

**Interfaces — Produces:** `pub(super) fn terminal_has_keyboard(&self) -> bool` (split shown, terminal Some, `terminal_focused`).

- While `terminal_has_keyboard()`:
  - `raw_input_hook` leaves plain `Ctrl+C`, `Ctrl+V`, `Ctrl+X`, `Shift+Insert` as key events (the shell gets `^C` etc.); `Ctrl+Shift+C` → `Event::Copy`, `Ctrl+Shift+V` / `Shift+Insert` → `Event::Paste(system text)`.
  - The view's `on_copy` puts the text on the system clipboard through Ski's existing clipboard path (the same function Ski uses for "Copy path"; never `ctx.copy_text`).
  - The intercept takes the `toggle_terminal` and `switch_pane` bindings only when they are function keys (F4, F6) — reuse `is_function_key`; everything else goes to the terminal.
  - `handle_keyboard_inputs` acts on pending switch/toggle and then returns before any other Ski shortcut.
  - The terminal view keeps egui focus (`set_focus(true)`), so egui's Tab traversal doesn't run.
- [ ] **Step 1: Write failing tests:**
  - `ctrl_c_reaches_the_shell_while_the_terminal_has_the_keyboard`: raw input `Ctrl+C` → after `raw_input_hook`, still `Event::Key { key: C, modifiers: CTRL }` (not `Event::Copy`); with the folder pane focused it becomes `Event::Copy` as today.
  - `ctrl_shift_c_and_v_copy_and_paste_in_the_terminal`.
  - `ski_shortcuts_stay_quiet_while_typing_in_the_terminal`: terminal focused, a selected file, send `Delete`, `j`, `Ctrl+A`, `Return` through `handle_keyboard_inputs` → no dialog/job, selection unchanged, current path unchanged.
  - `f4_and_f6_work_from_inside_the_terminal`.
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** pass + full suite.
- [ ] **Step 5: Commit** `feat(terminal): keys and clipboard go to the shell while it has the keyboard`.

### Task 5: Follow the folder

**Files:**
- Modify: `src/app/terminal_pane.rs`, `src/app/split.rs` (per-frame hook next to `poll_partner_listing`)

**Interfaces — Produces:** `pub(super) fn follow_to(&mut self, dir: &Path)` — if `follow` is Some and `dir` differs from `last_sent`: open the FIFO `O_WRONLY | O_NONBLOCK`, write `dir` + `\n`, set `last_sent`. A failed open/write (no reader yet, full pipe) is ignored and retried on the next change only. zsh does the rest (Task 2's handler: idle prompt + empty line only). A remote folder pane, a virtual folder (Recent, Bookmarks, Trash), or a search never sends.
- Per frame while a terminal exists: `follow_to(self.current_path)` when the focused folder pane's path is a local directory.
- [ ] **Step 1: Write failing tests** (real zsh, `SKI_REAL_HOME` + `HISTFILE` in temp; skip if zsh missing):
  - `follows_at_an_idle_empty_prompt`: spawn in `a`, wait for prompt, `follow_to(b)` → within 2 s `/proc/<pid>/cwd` → `b`; the temp `HISTFILE` doesn't contain `cd`.
  - `never_touches_a_half_typed_line`: type `echo hi` (no Enter), `follow_to(b)` → after 1 s cwd still `a`; then send `\r` → output shows `hi`.
  - `waits_out_a_busy_shell`: run `sleep 2\r`, `follow_to(b)` immediately → cwd still `a` while busy; the queued line is read when the prompt returns, so after the sleep cwd is `b` (the handler fires on the next idle prompt — accept that as "follows when idle").
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** pass + full suite.
- [ ] **Step 5: Commit** `feat(terminal): the terminal follows the folder at an idle prompt`.

### Task 6: Closing with a busy terminal

**Files:**
- Modify: `src/app/split.rs`, `src/app/tabs.rs` (close_tab), `src/app.rs` (window close request), `src/i18n/*.json`

**Interfaces:** reuse Ski's existing confirmation dialog type (find how "delete permanently" asks; same look). Text: `tr("A command is still running in the terminal")` with buttons `tr("Close anyway")` / `tr("Cancel")`.
- F4 / unsplit / tab close / window close: if any affected terminal `is_busy()`, ask first; idle shells close silently. Window close: cancel the close (`ViewportCommand::CancelClose`) while asking; "Close anyway" closes the window and drops every terminal (Ski keeps running in the background — terminals must not survive their window).
- [ ] **Step 1: Write failing tests:** `busy_terminal_asks_before_f4_closes_it`, `busy_terminal_asks_before_its_tab_closes`, `idle_terminal_closes_without_asking`, `window_close_drops_all_terminals`.
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** pass + full suite.
- [ ] **Step 5: Commit** `feat(terminal): ask before closing a terminal with a running command`.

### Task 7: Install and verify

- [ ] Full suite + release build (no new warnings).
- [ ] Headless check (recipe in the `project_file_explorer` memory: `hyprctl output create headless SKITEST`, isolated XDG dirs, `grim -T`): F4 opens the terminal, prompt renders in theme colours, typing `ls` + Enter shows output, Backspace in the folder pane moves the terminal's cwd (screenshot `pwd`), F6 / Tab behave, Ctrl+C interrupts `sleep 100`.
- [ ] Perf: idle CPU with a terminal open ≈ 0 (the backend repaints only on pty output).
- [ ] Push `terminal-pane`, merge `--no-ff` into `greg`, push, `cargo install --path . --locked -j 8` (nice/ionice), tell Greg to restart Ski.
- [ ] Final whole-branch review (fresh reviewer, most capable model), one fix pass, rulings + deferred minors to Greg; update the project memory.
