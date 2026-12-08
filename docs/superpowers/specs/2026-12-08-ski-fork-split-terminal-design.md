# Ski fork: split view + terminal pane — design

Date: 2026-12-08 · Owner: Greg · Status: approved 2026-12-08

## Intent

Greg has switched his daily file manager to **Ski** (github.com/ilyamiro/Ski, MIT, Rust + egui/eframe, by the
author of his desktop rice). He loves it — tabs, bookmarks, keyboard flow, smoothness, light footprint — and
decided against building his own explorer. What it lacks for him is **split view**, and he'd like an
**in-app terminal** as part of that split. The fork exists to add those two things to his daily driver, in about
half a day of work, without making it hard to keep pulling ilyamiro's frequent releases (3 releases in the week
of 2026-12-01).

## Goals

1. **Dolphin-style split view.** Any tab can be split into two folder panes side by side; each tab remembers
   its own split. One pane is focused ("live") at a time; the other stays visible and up to date.
2. **Drag and drop between the panes**, with Ski's existing copy/move rules and drop hint.
3. **Terminal pane.** Opening the in-app terminal puts a terminal in the *non-focused* side of the split
   (e.g. `Downloads | Pictures`, focused on Downloads → terminal replaces Pictures). If the tab is not split, it
   splits with the terminal on the right. The terminal starts in the focused pane's folder.
4. **Stays rebase-friendly** with upstream, and split view is shaped so it could be offered upstream as a PR.

## Non-goals

- Ctrl+K command palette (dropped — Ski is keyboard-friendly enough).
- Indexed search and user categories (on the to-do list, separate later work).
- More than two panes, vertical (top/bottom) splits, a bottom terminal panel.
- Rebranding, packaging, or distributing the fork.

## Anti-goals (failure even if it "works")

- Any loss of Ski's smoothness: idle CPU must stay ~0 with a split open; switching focus must feel as instant as
  switching tabs does today.
- A diff so spread through `app.rs` that each upstream release becomes a painful merge.
- Bare-key shortcuts (`j`, `k`, `/`, `Space`, `y`, …) firing while typing in the terminal.

## Constraints and what the code looks like today

- Ski keeps **one live pane** in the `SkiApp` fields (`current_path`, `items`, `selection`, `selected_index`,
  `search_query`, histories, …) — `src/app.rs`, ~7.6k lines, ~370 references to those fields.
- Tabs (`src/app/tabs.rs`) park every non-shown tab's state in `TabSlot.saved: Option<TabState>`; the folder
  watcher keeps parked listings current, so switching tabs is instant. `take_tab_state` / `put_tab_state` swap
  state in and out. Scroll areas are keyed by tab id (`("files_scroll", tab.id)`).
- Listing is drawn by `render_list_view` / `render_grid_view(&mut self, ui)` inside the central content area
  (`app.rs` ~2744–2812). They read the live fields.
- Drag and drop: `src/app/dnd.rs` — `DropZone`s plus item rects; `copies()` decides copy vs move from
  modifiers/devices; `drop_items` runs the transfer. Hyprland only delivers drags to an app's first Wayland data
  device; Ski already handles this in `wayland_dnd.rs` — don't add a second data device.
- Session restore: `settings.session_tabs: Vec<PathBuf>` + `restore_tabs`.
- Keys: `F4` = open external terminal (`settings.terminal`, Greg's is `kitty --directory {}`). `F3`, `F6` unbound.
- Rendering is on the Intel iGPU via glow; egui redraws on input. Ski already vendors a patched `eframe`.
- Toolchain: rustc 1.98, edition 2024. Build at low priority (`nice`/`ionice`, `-j 8`) — heavy parallel builds
  freeze Brave on this machine.

## Approaches considered

**Split view**

- **A. Reuse the tab machinery (chosen).** A split is a tab plus a *partner* `TabState` owned by that tab. The
  focused side lives in the `SkiApp` fields as today; the other side is a parked `TabState` drawn beside it.
  Focusing the other side = swap live and partner state, exactly like a tab switch (already instant, watcher
  keeps it current). Small, self-contained, upstream-friendly.
- **B. Refactor to N live panes** (`Pane` structs, every render/handler takes `&mut Pane`). Cleanest model, but
  touches ~370 call sites in `app.rs` and would conflict with nearly every upstream release. Rejected for a
  half-day fork that must keep tracking upstream.

**Terminal**

- **Side of the split (chosen — Greg's preference).** Once a tab can hold a partner, the partner slot can hold
  either a folder or a terminal, so this falls out of split view cheaply.
- **Bottom panel (Dolphin F4 style).** Independent of split and also easy; Greg accepted it as a fallback only if
  the side option proved harder. It doesn't.

**Terminal widget:** vendor `egui_term` (MIT, alacritty_terminal 0.26 backend, targets egui 0.35) into `vendor/`
and port it to Ski's egui 0.37, as Ski already does with eframe. Fallback if the port is ugly: a thin widget of our
own over `alacritty_terminal`. Builder's call after a short look.

## Design

### Split view

- Each tab gains `split: Option<Split>`, where the partner side is `Partner::Folder(TabState)` or
  `Partner::Terminal(TerminalPane)`, plus which side (left/right) is focused and the divider ratio (default 50%).
- **Toggle:** `F3` (Dolphin's key) and a button in the top bar. Splitting opens the partner in the same folder as
  the focused pane. Unsplitting keeps the focused pane and drops the partner.
- **Focus:** clicking anywhere in a pane focuses it (the click also acts, e.g. selects the clicked file);
  a new rebindable keymap action "Switch pane" (defaults `Tab` and `F6`) switches focus. `Tab` only acts
  when the file list has keyboard focus (Ski already uses Tab for widget focus and path completion); `F6` works
  from anywhere, including out of the terminal (Claude's call). The focused pane gets a subtle accent outline from the current theme; the other is slightly dimmed.
- **Drawing the non-focused folder pane:** with its parked state, using its own tab-scoped ids so scroll
  positions and animations don't collide. Builder chooses the mechanism (temporary swap of the view fields around
  the render call, or a read-only variant of the list/grid renderers) as long as it is cheap per frame and does
  not cancel searches or trigger reloads.
- **Top bar / path / search** always act on the focused pane. The tab title shows the focused pane's folder.
- **Divider:** draggable; the ratio is per tab.
- **Drag and drop:** the non-focused pane's area is a drop target for its current folder (and its folder rows for
  subfolders, if cheap). Copy/move rules and the drop hint are Ski's existing ones.
- **Session restore:** splits (partner folder, side, ratio) are restored with the tabs. Store this in a new,
  fork-owned settings field rather than changing `session_tabs`, so upstream settings changes don't conflict.
  Terminals are not restored.

### Terminal pane

- **Open:** `F4` opens the in-app terminal; the external terminal moves to `Shift+F4` (both rebindable through
  Ski's existing keymap overrides). Also offered in the folder context menu.
- **Placement:** replaces the non-focused folder pane, or splits the tab if unsplit. The replaced folder pane is
  kept and comes back when the terminal closes.
- **Shell:** `$SHELL` (zsh), started in the focused pane's folder. Colours come from Ski's current theme.
- **Follows the folder (one-way, folder pane → terminal) — Claude's call:** it must never touch a half-typed
  command. Ski starts zsh with a Ski-owned `ZDOTDIR` whose `.zshrc` sources Greg's real `~/.zshrc` and then adds
  prompt markers (OSC 133) and cwd reports (OSC 7); Greg's own zsh config is not edited. Ski sends the `cd` only
  when no foreground job is running AND the cursor sits at an empty prompt; the `cd` is kept out of history
  (leading space with `HIST_IGNORE_SPACE` set in the Ski-owned file). Otherwise it doesn't follow until the next
  navigation. A `cd` typed in the terminal does not move the folder pane (OSC 7 makes that possible later).
- **Remote folders (SSH/SFTP/SMB) — Claude's call:** opening the terminal in a remote folder runs the same SSH
  command F4 uses today (`fs::terminal::ssh_command`); follow-folder is off for that terminal, and a local
  terminal stops following when the folder pane goes remote.
- **Keyboard:** while the terminal is focused, it gets all keys except `F6` (switch focus) and `F4` (close). Ski's
  bare-key shortcuts must not fire.
- **Close:** `F4` again, or the shell exiting. Closing kills the shell's process group.
- **Closing tabs/windows with terminals — Claude's call:** Ski keeps running in the background after its window
  closes, so closing a tab or window kills its terminals. If a terminal has a foreground job running (a build,
  an rsync), Ski asks first; idle shells are closed silently.
- Selecting text / copy-paste inside the terminal follows the widget's defaults; paste must go through Ski's own
  clipboard path (Ski avoids egui's clipboard on Wayland on purpose — see `Cargo.toml` comment).

### Fork and branches

- Public GitHub fork `GregHofmeyr/Ski`. `master` mirrors upstream `master`.
- Each feature on its own branch off upstream `master`: `split-view`, then `terminal-pane` (based on
  `split-view`). Greg's daily driver is a `greg` branch that merges both; this design doc and any fork-only notes
  live only on `greg`, never in a branch meant for upstream.
- Keep new code in new modules (`src/app/split.rs`, `src/app/terminal_pane.rs`) with thin hooks in `app.rs` /
  `tabs.rs`.
- **Order (Greg, 2026-12-08): split view first** — split + drag between panes, installed on `greg` and used —
  then the terminal pane as a second milestone. Work starts now.
- Upstream check 2026-12-08: ilyamiro thought split view already existed; upstream has only `master`, no split
  commits/PRs. If he says he's planning split view himself, we drop our `split-view` work and build the terminal pane on
  top of his split when it lands. Whether to offer `split-view` upstream as a PR is Greg's decision after it's
  done; if offered, it follows his code style and has no AI trailers.
- Install from the fork the same way as today (`cargo install --path . --locked`, into `~/.cargo/bin/ski`), so the
  existing default-file-manager wiring (MIME, SUPER+E, FileManager1 D-Bus) keeps working unchanged.

## Verification

- Ski's existing tests pass (`cargo test`), plus unit tests for new pure logic (split state, session save/load,
  terminal follow-folder rules).
- Manual checks on Greg's machine: split/unsplit, focus by click/Tab/F6, drag between panes (move and copy),
  terminal open/close/replace/restore, follow-folder, no shortcut leakage while typing, session restore.
- Performance: the CPU/RAM/iGPU sampler used on 2026-12-08 shows idle ≈0% with a split open and with an idle
  terminal open.

## Also settled (builder's calls, recorded)

- Split and terminal are disabled in file-chooser (portal dialog) mode.
- The split session field stays out of the preferences Ski syncs between windows (`same_preferences` /
  `with_shared_from`).
- The partner pane's folder is added to the watcher's targets (`watch_targets`).

## Left to the builder

- How the non-focused pane is drawn (see above), exact module boundaries, and the vendor-vs-own terminal widget.
- Visual details of the divider, focus outline and dimming, within Ski's existing theme system.
- Context-menu placement for "Open terminal here".
