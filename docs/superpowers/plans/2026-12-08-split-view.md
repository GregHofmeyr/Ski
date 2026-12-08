# Split View Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Dolphin-style split view in Ski: any tab can show two folder panes side by side, with focus switching and drag-and-drop between them, restored with the session.

**Architecture:** Reuse Ski's tab machinery. The focused pane stays in the `SkiApp` fields exactly as today; the other pane is a parked `TabState` owned by the tab (`TabSlot.split`). Focusing the other pane swaps the two states the way `switch_tab` does. The non-focused pane is drawn by temporarily swapping its view fields into `SkiApp` around the existing `render_list_view` / `render_grid_view`, inside a disabled (dimmed, non-interactive) `Ui`, with a click overlay that focuses it.

**Tech Stack:** Rust 2024 (rustc 1.98), egui/eframe 0.37 (vendored eframe), existing Ski modules.

**Spec:** `docs/superpowers/specs/2026-12-08-ski-fork-split-terminal-design.md` (milestone 1 = split view; the terminal pane gets its own plan).

## Global Constraints

- Work on branch `split-view`, created from `upstream/master` (`a885009` at plan time). This plan and the spec live only on `greg`; never commit `docs/superpowers/` to `split-view`.
- New code goes in `src/app/split.rs`; changes to `app.rs`, `tabs.rs`, `watching.rs`, `dnd.rs`, `keymap.rs`, `settings.rs`, `main.rs` are thin hooks.
- Do NOT run `cargo fmt` (upstream isn't rustfmt-formatted; it would rewrite every file). Match the surrounding style: long lines are fine, comments are plain sentences without a trailing period, user-facing strings go through `tr()` / `trf()` (no translation files needed).
- Build and test at low priority: `nice -n 15 ionice -c3 cargo test -j 8 --locked`. Baseline: 267 tests pass.
- Idle CPU must stay ~0 with a split open; focus switching must feel as instant as switching tabs.
- Split is disabled in file-chooser mode (`self.picking()` / `self.chooser.is_some()`).
- Split session data stays out of the preferences synced between windows (`same_preferences` / `with_shared_from`).
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. No AI trailers are needed if `split-view` is later offered upstream — strip them then.

## Review Focus

1. **Partner pane showing Recent, Bookmarks, a search, or a deleted folder** — must show a calm placeholder ("Click to show") or the nearest existing folder, never a crash or an endless "Loading…". (Task 3 test `partner_folder_removed_moves_up`, Task 4 placeholder.)
2. **Tab key while typing** in the path field, search field or a dialog must keep its current meaning; Switch pane only fires when no widget has keyboard focus. (Task 6 test + manual check.)
3. **Closing / reopening / switching tabs with splits** — each tab keeps its own split; closing a split tab must not leak its partner into another tab. (Task 2 tests.)
4. **Dropping files onto the pane they already live in, or into a subfolder of themselves** through the partner pane — Ski's existing `accepts` rules must still refuse. (Task 5 test.)
5. **Large folders (50k items) in the partner pane** — drawing must stay cheap per frame (no full re-sort or re-read per frame; selection mapping at most O(n) once per frame). (Task 4 manual perf check with the sampler.)

---

### Task 1: Keymap actions

**Files:**
- Modify: `src/keymap.rs` (enum `Action`, `ALL`, `id`, `label`, `group`, `default_bindings`, tests module ~line 277)

**Interfaces:**
- Produces: `Action::ToggleSplit` (id `"toggle_split"`, label `tr("Split view")`, group View, default `["F3"]`) and `Action::SwitchPane` (id `"switch_pane"`, label `tr("Switch pane")`, group Navigation, defaults `["Tab", "F6"]`). `Action::ALL` becomes `[Action; 54]`.

- [ ] **Step 1: Branch.** `git fetch upstream && git checkout -b split-view upstream/master`.
- [ ] **Step 2: Write the failing test** in `keymap.rs` tests:

```rust
#[test]
fn split_actions_have_ids_and_defaults() {
    assert_eq!(Action::ToggleSplit.id(), "toggle_split");
    assert_eq!(Action::SwitchPane.id(), "switch_pane");
    assert_eq!(Action::ToggleSplit.default_bindings(), &["F3"]);
    assert_eq!(Action::SwitchPane.default_bindings(), &["Tab", "F6"]);
    assert!(Action::ALL.contains(&Action::ToggleSplit) && Action::ALL.contains(&Action::SwitchPane));
    let ids: std::collections::HashSet<_> = Action::ALL.iter().map(|a| a.id()).collect();
    assert_eq!(ids.len(), Action::ALL.len());
}
```

- [ ] **Step 3: Run** `nice -n 15 ionice -c3 cargo test -j 8 --locked split_actions` — expect a compile error (no such variants).
- [ ] **Step 4: Implement** the two variants in every match and in `ALL`. Check that `"Tab"` parses as a binding string (`parse` / `pressed` in `keymap.rs`); if `Tab` isn't a recognised key name, add it to the key-name table.
- [ ] **Step 5: Run** the full suite — expect 268 passed.
- [ ] **Step 6: Commit** `feat(keymap): add Split view and Switch pane actions`.

### Task 2: Split state, toggle and focus swap

**Files:**
- Create: `src/app/split.rs` (declare `mod split;` beside `mod tabs;` in `src/app.rs`)
- Modify: `src/app/tabs.rs` — `TabSlot` gains `pub(super) split: Option<Split>` (`None` in `TabSlot::live`); make `TabState::fresh` and the fields `current_path`, `selection`, `focus` `pub(super)`.
- Modify: `src/app.rs` — one new field `split_drawing_partner: bool` (init `false`).
- Test: `#[cfg(test)] mod tests` in `split.rs`.

**Interfaces:**
- Consumes: `take_tab_state`, `put_tab_state`, `TabState`, `TabSlot`, `next_tab_id`, `select_path` (`chooser_ui.rs:7`).
- Produces:
  - `pub(super) struct Split { pub(super) partner: TabState, pub(super) partner_id: u64, pub(super) live_id: u64, pub(super) focused_right: bool, pub(super) ratio: f32, pub(super) partner_rect: egui::Rect, pub(super) partner_rows: Vec<(usize, egui::Rect)>, partner_read: Option<(PathBuf, mpsc::Receiver<std::io::Result<Vec<FileItem>>>)> }`
  - `pub(super) const SPLIT_RATIO_MIN: f32 = 0.2; pub(super) const SPLIT_RATIO_MAX: f32 = 0.8;`
  - `impl SkiApp { pub(super) fn is_split(&self) -> bool; pub(super) fn toggle_split(&mut self); pub(super) fn focus_other_pane(&mut self); pub(super) fn live_pane_id(&self) -> u64; pub(super) fn partner_folder(&self) -> Option<&Path>; }`

Behaviour:
- `toggle_split` when unsplit and not picking: partner = a copy of the live state in the same folder **with the current items cloned** (so it shows at once), `partner_id`/`live_id` from `next_tab_id`, `focused_right = false`, `ratio = 0.5`. When split: drop the partner, keep the live pane. Calls `resync_watch()` after either.
- `focus_other_pane`: `let live = self.take_tab_state();` swap it with `split.partner`, `put_tab_state(old_partner)`, swap `live_id`/`partner_id`, flip `focused_right`.
- `live_pane_id`: `partner_id` while `split_drawing_partner`, else `live_id` when split, else the tab's `id`.

- [ ] **Step 1: Write failing tests** (temp dirs as in `dnd.rs` tests; build the app with `SkiApp::new(dir, SerpantinumTheme::default(), Settings::default(), &egui::Context::default())`):

```rust
#[test] fn toggle_split_opens_partner_in_same_folder_and_toggles_off() {
    // a: new app in base/a → toggle_split → is_split(), partner_folder() == Some(base/a), live current_path unchanged
    // toggle_split again → !is_split()
}
#[test] fn focus_swap_exchanges_folders_and_sides() {
    // split at base/a, then navigate live to base/b (existing navigate/open fn), focus_other_pane()
    // → current_path == base/a, partner_folder() == Some(base/b), focused_right flipped; swap again restores
}
#[test] fn each_tab_keeps_its_own_split() {
    // split tab 0, new_tab(base/b) → new tab !is_split(); switch_tab(0) → is_split() with partner base/a
}
#[test] fn closing_a_split_tab_leaves_others_unsplit() {
    // tab0 split, tab1 not; close tab 0 → remaining tab !is_split()
}
#[test] fn no_split_while_picking() {
    // app with chooser set (see chooser_ui.rs:252 test for how) → toggle_split() leaves !is_split()
}
```

- [ ] **Step 2: Run** `cargo test ... split::` — expect compile failure.
- [ ] **Step 3: Implement** `split.rs` per the interfaces above.
- [ ] **Step 4: Run** the full suite — all pass.
- [ ] **Step 5: Commit** `feat(split): per-tab split state with toggle and focus swap`.

### Task 3: Keep the partner pane's listing current

**Files:**
- Modify: `src/app/watching.rs` — `resync_watch` (line ~115) and `patch_parked_tabs` (line ~265)
- Modify: `src/app/split.rs`
- Test: `split.rs` tests

**Interfaces:**
- Consumes: `Split`, `TabState::watched`, `TabState::set_folder`, `read_folder(&Path, &ListOptions)`, `list_options()`.
- Produces:
  - `fn patch_parked_state(state: &mut TabState, changed: &BTreeMap<PathBuf, bool>, overflow: bool, gone: &[PathBuf], show_hidden: bool, folders_first: bool)` in `watching.rs` — the existing per-tab body of `patch_parked_tabs`, extracted; `patch_parked_tabs` calls it for every parked tab's `saved` **and** every tab's `split.partner` (including the active tab's).
  - `resync_watch` adds every `split.partner.watched()` to the parked list.
  - `pub(super) fn poll_partner_listing(&mut self)` in `split.rs`, called once per frame next to `poll_reload` in `app.rs`: if the active tab's partner has `items == None` (or `stale`) and its folder is a real directory (`!is_virtual`, `is_dir`), start a background `read_folder` on a thread (same pattern as `reload_items_later`, `app.rs:1109`) into `partner_read`; when it arrives, set `partner.items`, clear `stale`, call `resync_watch()`, `ctx.request_repaint()`.

- [ ] **Step 1: Write failing tests:**

```rust
#[test] fn partner_listing_is_read_when_missing() {
    // split, set partner.items = None, poll_partner_listing() in a loop (≤ 2 s, 20 ms sleeps)
    // → partner.items is Some and contains the file created in the partner folder
}
#[test] fn patching_adds_a_new_file_to_a_parked_state() {
    // TabState for base/a with items = Some(listing); create base/a/new.txt;
    // patch_parked_state(&mut state, &{base/a/new.txt: true}, false, &[], false, true)
    // → state.items contains new.txt
}
#[test] fn partner_folder_removed_moves_up() {
    // partner in base/a/inner; remove it; patch with gone = [base/a/inner] → partner current_path == base/a
}
```

- [ ] **Step 2: Run** — expect failures.
- [ ] **Step 3: Implement.** Keep the extraction behaviour-identical for normal tabs (all existing watcher tests must still pass).
- [ ] **Step 4: Run** the full suite — all pass.
- [ ] **Step 5: Commit** `feat(split): keep the partner pane current from the folder monitor`.

### Task 4: Draw the split

**Files:**
- Modify: `src/app.rs` — the central `chrome::content(ui, &theme, |ui| { … })` body (lines ~2744–2812) moves verbatim into `fn render_live_pane(&mut self, ui: &mut egui::Ui)`; the closure becomes `if self.is_split() { self.render_split(ui) } else { self.render_live_pane(ui) }`. In `render_list_view` / `render_grid_view` replace `self.tabs[self.active_tab].id` in `tab_scroll_id` (lines 3756, 3854) with `self.live_pane_id()`.
- Modify: `src/app/split.rs`
- Test: `split.rs` tests

**Interfaces:**
- Consumes: `render_live_pane`, `render_list_view`, `render_grid_view`, `Split`, `select_path`, `focus_other_pane`.
- Produces:
  - `pub(super) fn split_rects(area: egui::Rect, ratio: f32, divider: f32) -> (egui::Rect, egui::Rect, egui::Rect)` — left pane, right pane, divider handle; ratio clamped to `SPLIT_RATIO_MIN..=SPLIT_RATIO_MAX`; `divider` = 6.0 px.
  - `pub(super) fn render_split(&mut self, ui: &mut egui::Ui)`.

Behaviour of `render_split`:
- Lay out with `split_rects`; the focused side (`focused_right`) gets `render_live_pane` in a child `Ui` (`ui.scope_builder(egui::UiBuilder::new().max_rect(rect), …)`); the other side gets the partner.
- Partner drawing: set `split_drawing_partner = true`; `std::mem::swap` the view fields with the partner (`current_path`, `items` ← `partner.items.take().unwrap_or_default()`, `search_query`, `type_filter`, `sort_by`, `sort_order`; `selection`/`selected_index` built from `partner.selection`/`partner.focus` paths); save and clear `last_item_rects`, `scroll_to_selected`, `drag_select`, `dnd`; draw inside `ui.disable()`; copy the drawn `last_item_rects` into `split.partner_rows`; swap everything back and restore the saved fields; `split_drawing_partner = false`. If the partner has no listing (Recent, Bookmarks, search, still reading), draw `material::empty_state` with `icons::FOLDER`, `tr("Click to show")`.
- Click overlay over the partner rect (`Sense::click()`): on click, find the row under the pointer in `partner_rows`, `focus_other_pane()`, then `select_path` on that row's path.
- Divider: `Sense::drag()`; dragging updates `ratio` (clamped); cursor `ResizeHorizontal`.
- Focus cue: 1.5 px rounded outline in `self.theme`'s accent around the focused pane, only while split.
- Record `split.partner_rect` each frame (used by Task 5).

- [ ] **Step 1: Write failing tests** for `split_rects`:

```rust
#[test] fn split_rects_divides_and_clamps() {
    let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1006.0, 500.0));
    let (l, r, d) = split_rects(area, 0.5, 6.0);
    assert_eq!(l.width(), 500.0); assert_eq!(r.width(), 500.0); assert_eq!(d.width(), 6.0);
    assert_eq!(l.right(), d.left()); assert_eq!(d.right(), r.left());
    let (l, _, _) = split_rects(area, 0.05, 6.0);
    assert_eq!(l.width(), 200.0); // clamped to 0.2 of (1006 - 6)
}
```

- [ ] **Step 2: Run** — expect failure. **Step 3: Implement.** **Step 4: Run** the full suite — all pass.
- [ ] **Step 5: Manual check** (build: `nice -n 15 ionice -c3 cargo build --release -j 8 --locked`, run `target/release/ski`; quit the installed resident first with `pkill -f 'cargo/bin/ski --resident'` so the dev build isn't swallowed by the single-instance logic): split shows both panes, partner dimmed with its own scroll position, divider drags, clicking a file in the partner focuses it and selects that file, list and grid both work, unsplit returns to normal.
- [ ] **Step 6: Perf check**: with a split open on a 50k-file folder, idle CPU ≈ 0 and scrolling stays smooth (the sampler from the spec's verification section).
- [ ] **Step 7: Commit** `feat(split): draw two panes with divider, focus cue and click-to-focus`.

### Task 5: Drag and drop into the partner pane

**Files:**
- Modify: `src/app/split.rs` — after the partner is drawn, push `dnd::DropZone`s (drop zones are cleared each frame at `app.rs:2666`).
- Test: `split.rs` tests (pattern: `dnd.rs:336` test)

**Interfaces:**
- Consumes: `DropZone { rect, dest }`, `drop_target`, `accepts`, `Split.partner_rect`, `Split.partner_rows`.
- Produces: `pub(super) fn push_partner_drop_zones(&mut self)` — one zone for the whole partner rect with `dest` = partner folder (skipped if virtual), then one per partner row that is a directory (pushed after, so the later, more specific zone wins in `drop_target`'s reverse search).

- [ ] **Step 1: Write failing test:**

```rust
#[test] fn partner_pane_takes_drops_for_its_folder() {
    // base/a (live, holds file.txt), base/b (partner). Set split.partner_rect to a rect; push_partner_drop_zones()
    // drop_target(point in rect, [base/a/file.txt]) == Some(base/b)
    // with the partner also at base/a: drop_target(...) is None (accepts refuses same folder)
}
```

- [ ] **Step 2: Run** — fail. **Step 3: Implement.** **Step 4: Run** the full suite — pass.
- [ ] **Step 5: Manual check:** drag a file from the focused pane onto the partner → moves (same drive) with Ski's drop hint; Ctrl-drag copies; dropping on a folder row inside the partner targets that folder.
- [ ] **Step 6: Commit** `feat(split): drag and drop into the other pane`.

### Task 6: Keys, menu entry and top-bar button

**Files:**
- Modify: `src/app.rs` — in `handle_keyboard_inputs` after the `egui_wants_keyboard_input()` branch, beside the other `is_act_pressed` checks (~line 2388); the folder context menu next to "Open in terminal" (~line 5087); `render_top_bar` (~line 2896).

**Interfaces:**
- Consumes: `Action::ToggleSplit`, `Action::SwitchPane`, `toggle_split`, `focus_other_pane`, `is_split`.
- Produces: `MenuAction::ToggleSplit` handled in the menu dispatcher (~line 4760).

Behaviour:
- `ToggleSplit` → `toggle_split()` unless picking.
- `SwitchPane` → `focus_other_pane()` only when split and `ctx.memory(|m| m.focused()).is_none()`; consume the Tab key (`ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab))`) so egui doesn't also move widget focus. F6 works the same way.
- Folder background menu: `(icons::VIEW_COLUMN, if split { tr("Close split view") } else { tr("Split view") }, MenuAction::ToggleSplit)`.
- Top bar: an icon button with `icons::VIEW_COLUMN` left of the view button, selected-looking while split; it leaves first when the window narrows (add it to the `needed` width calculation).

- [ ] **Step 1: Write failing test** (split.rs): `switch_pane_is_ignored_when_unsplit` — calling the key handler path with no split leaves state unchanged (unit-test a small `fn handle_split_keys(&mut self, ctx)` you extract, feeding a `RawInput` with a Tab key event through `ctx.run`).
- [ ] **Step 2: Run** — fail. **Step 3: Implement.** **Step 4: Run** the full suite — pass.
- [ ] **Step 5: Manual check:** F3 toggles; Tab switches panes from the file list; Tab in the path field (Ctrl+L) still completes paths; Tab in search still behaves as before; F6 switches; menu entry and top-bar button toggle; button disappears gracefully when narrow.
- [ ] **Step 6: Commit** `feat(split): F3, Tab/F6, menu entry and top-bar button`.

### Task 7: Restore splits with the session

**Files:**
- Modify: `src/settings.rs` — new field, `same_preferences` (~line 855), `with_shared_from` (~line 876), tests
- Modify: `src/app.rs` — where the session is saved (`let (paths, active) = self.session();` ~line 1879)
- Modify: `src/app/split.rs`, `src/main.rs` (after `restore_tabs` / `add_session_tabs`, lines ~163–166)

**Interfaces:**
- Produces:
  - `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct SplitSession { pub tab: usize, pub partner: PathBuf, pub focused_right: bool, pub ratio: f32 }` and `Settings.session_splits: Vec<SplitSession>` (default empty; `tab` = index into the saved `session_tabs`).
  - `pub(super) fn split_session(&self) -> Vec<SplitSession>` — built in the same loop order as `session()` (skip virtual tabs identically so indices line up).
  - `pub fn restore_splits(&mut self, splits: &[SplitSession])` — for each entry whose `partner.is_dir()`: switch to that tab, `toggle_split()`, set the partner to `TabState::fresh(partner, …)` with `items = None` (Task 3 reads it), `focused_right`, `ratio`; finally switch back to the previously active tab.

- [ ] **Step 1: Write failing tests:** in `settings.rs`, extend the two existing tests (`same_preferences_ignores_session_and_window_mode_churn`, `with_shared_from_keeps_window_session…`) so differing `session_splits` count as the same preferences and the local `session_splits` survive the merge. In `split.rs`, `split_session_round_trips`: two tabs, tab 1 split onto base/b focused right at 0.3 → `split_session()` → new app `restore_tabs` + `restore_splits` → tab 1 split with partner base/b, `focused_right`, ratio 0.3; tab 0 unsplit. Also: an entry whose partner folder no longer exists is skipped.
- [ ] **Step 2: Run** — fail. **Step 3: Implement** (clear `session_splits` alongside `session_tabs` in `same_preferences`; copy it alongside in `with_shared_from`; save it next to `session_tabs`). **Step 4: Run** the full suite — pass.
- [ ] **Step 5: Commit** `feat(split): restore splits with the session`.

### Task 8: Install on the daily driver and verify

**Files:** none new.

- [ ] **Step 1:** Full suite on `split-view`: `nice -n 15 ionice -c3 cargo test -j 8 --locked` — all pass (267 + new). `cargo build --release` with no new warnings.
- [ ] **Step 2:** Push `split-view` to `origin`. Merge it into `greg` (`git checkout greg && git merge --no-ff split-view`), push `greg`.
- [ ] **Step 3:** Install from `greg`: `pkill -f 'cargo/bin/ski --resident'; nice -n 15 ionice -c3 cargo install --path . --locked -j 8`. Confirm SUPER+E, opening a folder from another app, and Brave's "show in folder" still open Ski.
- [ ] **Step 4:** Run the spec's manual checklist for split view (split/unsplit, focus by click/Tab/F6, drag between panes move+copy, session restore after quitting the resident and relaunching) and the CPU/RAM/iGPU sampler with a split open; report numbers next to the 2026-12-08 baseline (idle ≈0%, ~0.4% whole-CPU active, ~106 MiB PSS, iGPU ~2%).
- [ ] **Step 5:** Update the project memory note with what shipped; Greg decides whether to offer `split-view` upstream.
