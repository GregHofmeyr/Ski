//! Split view: a tab can show two folders side by side. The focused side lives in the `SkiApp`
//! fields like any shown tab; the other side is parked in `TabSlot::split` and swapped in on focus.
use super::*;
use tabs::TabState;
use crate::settings::SplitSession;

/// Narrowest and widest share of the width the left pane can take.
pub(super) const SPLIT_RATIO_MIN: f32 = 0.2;
pub(super) const SPLIT_RATIO_MAX: f32 = 0.8;
/// Width of the handle between the panes.
const DIVIDER: f32 = 6.0;

/// The left pane, the right pane and the handle between them.
/// The scope a pane is drawn in, the same whichever side it is on or whether the tab is split, so
/// its scroll position and other widget state follow it.
pub(super) fn pane_ui_id(pane_id: u64) -> egui::Id {
    egui::Id::unique(("ski_pane", pane_id))
}

/// The id of a pane's file list scroll area (see `pane_ui_id`).
pub(super) fn pane_scroll_id(pane_id: u64) -> egui::Id {
    pane_ui_id(pane_id).with(egui::IdSalt::new(("files_scroll", pane_id)))
}

/// F1 to F35: keys that type nothing, so they can switch panes from a text field.
fn is_function_key(key: egui::Key) -> bool {
    key.name().strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok())
}

/// Which click landed on the pane that is not focused.
pub(super) enum PaneClick {
    Primary(egui::Modifiers),
    Secondary,
    Middle,
}

impl Split {
    /// The split of a tab being closed, kept to reopen it: nothing watches it, so its listing goes.
    pub(super) fn closed(mut self) -> Self {
        self.partner.items = None;
        self.partner_read = None;
        self.partner_rows.clear();
        self.partner_unreadable = false;
        // Terminals end with their tab
        self.terminal = None;
        self.terminal_focused = false;
        self
    }
}

/// The file list's scroll area, scrolled to `scroll_to` when a wheel over the pane that is not
/// focused moved it.
pub(super) fn files_scroll_area(salt: (&'static str, u64), scroll_to: Option<f32>) -> egui::ScrollArea {
    let area = egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]);
    match scroll_to {
        Some(y) => area.vertical_scroll_offset(y),
        None => area,
    }
}

pub(super) fn split_rects(area: egui::Rect, ratio: f32, divider: f32) -> (egui::Rect, egui::Rect, egui::Rect) {
    let usable = (area.width() - divider).max(0.0);
    let left_w = (usable * ratio.clamp(SPLIT_RATIO_MIN, SPLIT_RATIO_MAX)).round();
    let left = egui::Rect::from_min_size(area.min, egui::vec2(left_w, area.height()));
    let handle = egui::Rect::from_min_size(egui::pos2(left.right(), area.top()), egui::vec2(divider, area.height()));
    let right = egui::Rect::from_min_max(egui::pos2(handle.right(), area.top()), area.max);
    (left, right, handle)
}

/// What the listing renderers read and write, set aside while they draw the parked side.
struct LiveView {
    selection: BTreeSet<usize>,
    selected_index: Option<usize>,
    anchor: Option<usize>,
    last_cursor: Option<usize>,
    last_item_rects: Vec<(usize, egui::Rect)>,
    scroll_to_selected: bool,
    drag_select: Option<DragSelect>,
    last_rubberband: Option<egui::Rect>,
    visible_rows: std::ops::Range<usize>,
    grid_cols: usize,
    items: Vec<FileItem>,
    dnd_view: egui::Rect,
    dnd: Option<dnd::Dnd>,
}

/// The parked side of a split tab.
pub(super) struct Split {
    /// What the side that is not focused shows; its listing is kept current like a parked tab's.
    pub(super) partner: TabState,
    /// Ids for scroll positions and animations, one per side, swapped along with the focus.
    pub(super) partner_id: u64,
    pub(super) live_id: u64,
    /// The focused side is the right one.
    pub(super) focused_right: bool,
    /// The left pane's share of the width.
    pub(super) ratio: f32,
    /// Where the parked side was drawn last frame, and its rows, for clicks and drops.
    pub(super) partner_rect: egui::Rect,
    pub(super) partner_rows: Vec<(usize, egui::Rect)>,
    /// The partner's folder being read in the background, when it had no listing or a stale one.
    partner_read: Option<(PathBuf, mpsc::Receiver<std::io::Result<Vec<FileItem>>>)>,
    /// The partner's folder could not be read; its empty listing says so.
    partner_unreadable: bool,
    /// A terminal shown over the partner side; the folder stays underneath and returns when it closes.
    pub(super) terminal: Option<super::terminal_pane::TerminalPane>,
    /// The terminal has the keyboard; the folder pane stays the live state either way.
    pub(super) terminal_focused: bool,
}

impl SkiApp {
    /// The tab on screen shows two folders.
    pub(super) fn is_split(&self) -> bool {
        self.tabs[self.active_tab].split.is_some()
    }

    /// Split the tab on screen, the new side opening on the same folder; or go back to one folder,
    /// keeping the focused side.
    pub(super) fn toggle_split(&mut self) {
        if self.ask_before_closing_terminal(self.active_tab, super::terminal_pane::TerminalClose::Split) {
            return;
        }
        if self.tabs[self.active_tab].split.take().is_none() {
            if self.picking() {
                return;
            }
            let mut partner = TabState::fresh(self.current_path.clone(), self.sort_by, self.sort_order);
            partner.type_filter = self.type_filter;
            partner.show_hidden = self.show_hidden;
            partner.folders_first = self.folders_first;
            // A folder listing shows at once; search results and Recent are read when focused
            let shows_folder = self.search_query.trim().is_empty() && !self.in_recent() && !self.loading;
            partner.items = shows_folder.then(|| self.items.clone());
            // The focused side keeps the tab's own id, so its scroll position survives splitting
            let (partner_id, live_id) = (self.next_tab_id, self.tabs[self.active_tab].id);
            self.next_tab_id += 1;
            self.tabs[self.active_tab].split = Some(Split { partner, partner_id, live_id, focused_right: false, ratio: 0.5, partner_rect: egui::Rect::NOTHING, partner_rows: Vec::new(), partner_read: None, partner_unreadable: self.error_message.is_some(), terminal: None, terminal_focused: false });
        }
        self.resync_watch();
    }

    /// The split tabs, numbered the way `session` numbers the tabs it saves.
    pub(super) fn split_session(&self) -> Vec<SplitSession> {
        let mut splits = Vec::new();
        let mut saved = 0;
        for slot in &self.tabs {
            let path = slot.saved.as_ref().map_or(&self.current_path, |s| &s.current_path);
            if is_virtual(path) || path.as_os_str().is_empty() {
                continue;
            }
            if let Some(split) = slot.split.as_ref().filter(|s| !is_virtual(&s.partner.current_path)) {
                splits.push(SplitSession { tab: saved, partner: split.partner.current_path.clone(), focused_right: split.focused_right, ratio: split.ratio });
            }
            saved += 1;
        }
        splits
    }

    /// Split the restored tabs again. `Settings::restorable_splits` gives the entries, their tabs
    /// counted among the tabs `restore_tabs` opened; one whose folder is gone is skipped.
    pub fn restore_splits(&mut self, splits: &[SplitSession]) {
        let shown = self.active_tab;
        let tab_count = self.tabs.len();
        for entry in splits.iter().filter(|e| e.tab < tab_count && e.partner.is_dir()) {
            self.switch_tab(entry.tab);
            if !self.is_split() {
                self.toggle_split();
            }
            let mut partner = TabState::fresh(entry.partner.clone(), self.sort_by, self.sort_order);
            partner.type_filter = self.type_filter;
            partner.show_hidden = self.show_hidden;
            partner.folders_first = self.folders_first;
            if let Some(split) = self.tabs[self.active_tab].split.as_mut() {
                split.partner = partner;
                split.focused_right = entry.focused_right;
                split.ratio = entry.ratio.clamp(SPLIT_RATIO_MIN, SPLIT_RATIO_MAX);
            }
        }
        self.switch_tab(shown);
        self.resync_watch();
    }

    /// Focus the other side: the two swap places the way tabs do when switched.
    pub(super) fn focus_other_pane(&mut self) {
        let Some(mut split) = self.tabs[self.active_tab].split.take() else { return };
        let was_unreadable = std::mem::replace(&mut split.partner_unreadable, self.error_message.is_some());
        let live = self.take_tab_state();
        let mut shown = std::mem::replace(&mut split.partner, live);
        // Read again rather than shown as an empty folder, so the focused pane says why
        if was_unreadable {
            shown.items = None;
        }
        std::mem::swap(&mut split.live_id, &mut split.partner_id);
        split.focused_right = !split.focused_right;
        self.tabs[self.active_tab].split = Some(split);
        self.put_tab_state(shown);
    }

    /// Once per frame: read the partner's folder in the background when it has no listing (a restored
    /// split, a folder that moved) or one that may have missed changes, and take the listing in.
    pub(super) fn poll_partner_listing(&mut self) {
        let (show_hidden, folders_first) = (self.show_hidden, self.folders_first);
        let ctx = self.ctx.clone();
        let Some(split) = self.tabs[self.active_tab].split.as_mut() else { return };
        if let Some((path, rx)) = &split.partner_read {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => split.partner_read = None,
                Ok(listing) => {
                    let current = *path == split.partner.current_path;
                    split.partner_read = None;
                    if current {
                        // A folder that can't be read shows as such rather than being read again every frame
                        split.partner_unreadable = listing.is_err();
                        split.partner.items = Some(listing.unwrap_or_default());
                        split.partner.stale = false;
                        split.partner.show_hidden = show_hidden;
                        split.partner.folders_first = folders_first;
                        self.resync_watch();
                    }
                }
            }
            return;
        }
        let partner = &split.partner;
        let settings_changed = partner.show_hidden != show_hidden || partner.folders_first != folders_first;
        let wanted = partner.items.is_none() || partner.stale || settings_changed;
        if !wanted || !partner.search_query.trim().is_empty() || is_virtual(&partner.current_path) || !partner.current_path.is_dir() {
            return;
        }
        let path = partner.current_path.clone();
        let opts = ListOptions { show_hidden, sort_by: partner.sort_by, sort_order: partner.sort_order, folders_first, type_filter: partner.type_filter };
        let (tx, rx) = mpsc::channel();
        let read = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_folder(&read, &opts));
            ctx.request_repaint();
        });
        split.partner_read = Some((path, rx));
    }

    /// Draw the two sides of a split tab with the handle between them.
    pub(super) fn render_split(&mut self, ui: &mut egui::Ui) {
        let area = ui.available_rect_before_wrap();
        let Some(split) = self.tabs[self.active_tab].split.as_ref() else { return self.render_live_pane(ui) };
        let (left, right, handle) = split_rects(area, split.ratio, DIVIDER);
        let (live_rect, partner_rect) = if split.focused_right { (right, left) } else { (left, right) };
        let live_id = split.live_id;

        let drag = ui.interact(handle, ui.make_persistent_id("split_divider"), egui::Sense::drag());
        if drag.hovered() || drag.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if drag.dragged() && let Some(pos) = drag.interact_pointer_pos() {
            let ratio = ((pos.x - area.left() - DIVIDER / 2.0) / (area.width() - DIVIDER).max(1.0)).clamp(SPLIT_RATIO_MIN, SPLIT_RATIO_MAX);
            if let Some(split) = self.tabs[self.active_tab].split.as_mut() {
                split.ratio = ratio;
            }
        }
        let line = if drag.hovered() || drag.dragged() { self.theme.mauve } else { self.theme.surface1 };
        ui.painter().vline(handle.center().x, handle.y_range(), egui::Stroke::new(1.0, line));

        ui.scope_builder(egui::UiBuilder::new().max_rect(live_rect).scope_id(pane_ui_id(live_id)), |ui| self.render_live_pane(ui));
        let keyboard_rect = if self.tabs[self.active_tab].split.as_ref().is_some_and(|s| s.terminal.is_some()) {
            self.render_terminal_pane(ui, live_rect, partner_rect)
        } else {
            self.render_partner_pane(ui, partner_rect);
            live_rect
        };

        let outline = egui::Stroke::new(1.5, self.theme.mauve.gamma_multiply(0.7));
        ui.painter().rect_stroke(keyboard_rect.shrink(1.0), self.theme.border_radius, outline, egui::StrokeKind::Inside);
        ui.allocate_rect(area, egui::Sense::hover());
    }

    /// The parked side: its listing drawn dimmed and still, by lending it the fields the renderers
    /// use; a click on it focuses it and acts on what was under the pointer (see `click_partner`).
    fn render_partner_pane(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let tab = self.active_tab;
        let Some(split) = self.tabs[tab].split.as_mut() else { return };
        split.partner_rect = rect;
        let partner_id = split.partner_id;
        let placeholder = self.partner_placeholder();
        // The wheel scrolls it where it is; the child is disabled, so its scroll area would not
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        if wheel != 0.0 && ui.rect_contains_pointer(rect) {
            let at = egui::scroll_area::State::load(ui.ctx(), pane_scroll_id(partner_id)).map_or(0.0, |s| s.clamped_offset().y);
            self.partner_scroll_to = Some((at - wheel).max(0.0));
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).scope_id(pane_ui_id(partner_id)));
        child.disable();
        if placeholder.is_none() {
            let saved = self.lend_view_to_partner();
            self.split_drawing_partner = true;
            match self.view_mode {
                ViewMode::List => self.render_list_view(&mut child),
                ViewMode::Grid => self.render_grid_view(&mut child),
            }
            self.split_drawing_partner = false;
            self.take_view_back(saved);
        } else {
            let theme = self.theme;
            let (icon, text) = placeholder.unwrap_or((icons::FOLDER, ""));
            material::empty_state(&mut child, &theme, icon, text, None);
            if let Some(split) = self.tabs[tab].split.as_mut() {
                split.partner_rows.clear();
            }
        }

        self.push_partner_drop_zones();

        let click = ui.interact(rect, ui.make_persistent_id(("split_partner_click", partner_id)), egui::Sense::click_and_drag());
        // A drag that starts on one of its items focuses it and carries the item off, as a drag in the focused pane does
        if click.drag_started_by(egui::PointerButton::Primary) && let Some(press) = ui.input(|i| i.pointer.press_origin()) {
            let rows = self.tabs[tab].split.as_ref().map(|s| s.partner_rows.clone()).unwrap_or_default();
            if rows.iter().any(|(_, r)| r.contains(press)) {
                self.focus_other_pane();
                self.begin_item_drag(ui, press, &rows);
            }
        }
        let kind = if click.clicked() {
            Some(PaneClick::Primary(ui.input(|i| i.modifiers)))
        } else if click.secondary_clicked() {
            Some(PaneClick::Secondary)
        } else if click.middle_clicked() {
            Some(PaneClick::Middle)
        } else {
            None
        };
        if let Some(kind) = kind && let Some(pos) = click.interact_pointer_pos() {
            let under = self.tabs[tab].split.as_ref().and_then(|split| {
                let (idx, _) = split.partner_rows.iter().find(|(_, r)| r.contains(pos))?;
                split.partner.items.as_ref()?.get(*idx).cloned()
            });
            let ctx = ui.ctx().clone();
            self.click_partner(&ctx, kind, under, pos);
        }
    }

    /// A click on the pane that is not focused, on `under` if it landed on an item: it focuses the pane
    /// and then acts as the same click in the focused pane would. A middle click on a folder opens
    /// it in a new tab without focusing anything.
    pub(super) fn click_partner(&mut self, ctx: &egui::Context, click: PaneClick, under: Option<FileItem>, pos: egui::Pos2) {
        match click {
            PaneClick::Middle => {
                if let Some(item) = under.filter(|i| i.is_dir) {
                    self.new_tab(item.path);
                }
            }
            PaneClick::Secondary => {
                let kept = under.as_ref().is_some_and(|item| self.tabs[self.active_tab].split.as_ref().is_some_and(|s| s.partner.selection.contains(&item.path)));
                if kept {
                    self.focus_other_pane();
                } else {
                    self.focus_partner_selecting(under.as_ref().map(|i| i.path.clone()));
                }
                match under {
                    Some(item) => self.open_menu(ctx, pos, MenuTarget::Item(item)),
                    None if self.search_query.trim().is_empty() && !self.in_recent() => self.open_menu(ctx, pos, MenuTarget::Folder),
                    None => {}
                }
            }
            PaneClick::Primary(mods) => {
                let Some(item) = under else { return self.focus_other_pane() };
                if self.settings.single_click_open && !mods.command && !mods.shift {
                    self.focus_other_pane();
                    return self.open_item(item);
                }
                if mods.command || mods.shift {
                    self.focus_other_pane();
                    match self.items.iter().position(|i| i.path == item.path) {
                        Some(idx) => self.click_select(idx, mods),
                        None => self.select_path(&item.path),
                    }
                    return self.keep_clicked_selection();
                }
                self.focus_partner_selecting(Some(item.path));
            }
        }
    }

    /// Focus the pane that was not focused, selecting the item a click landed on.
    pub(super) fn focus_partner_selecting(&mut self, path: Option<PathBuf>) {
        self.focus_other_pane();
        if let Some(path) = path {
            self.select_path(&path);
            self.keep_clicked_selection();
        }
    }

    /// A re-read under way would bring back the selection the pane had before the click: it keeps
    /// what the click selected instead.
    fn keep_clicked_selection(&mut self) {
        if self.restore_selection.is_some() {
            self.keep_selection_through_reload();
        }
    }

    /// Split a reopened tab again as it was closed, unless the partner's folder is gone. It gets
    /// fresh pane ids: the focused side the tab's own, like any split.
    pub(super) fn reattach_split(&mut self, mut split: Split) {
        if !split.partner.current_path.is_dir() {
            return;
        }
        split.live_id = self.tabs[self.active_tab].id;
        split.partner_id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs[self.active_tab].split = Some(split);
        self.resync_watch();
    }

    /// What the pane that is not focused shows in place of a listing, if anything: search results and
    /// folders not read yet wait for a click, a folder being read says so, as do empty and unreadable ones.
    pub(super) fn partner_placeholder(&self) -> Option<(&'static str, &'static str)> {
        let split = self.tabs[self.active_tab].split.as_ref()?;
        let partner = &split.partner;
        if !partner.search_query.trim().is_empty() {
            return Some((icons::FOLDER, tr("Click to show")));
        }
        match &partner.items {
            None if split.partner_read.is_some() => Some((icons::FOLDER, tr("Loading…"))),
            None => Some((icons::FOLDER, tr("Click to show"))),
            Some(_) if split.partner_unreadable => Some((icons::INFO, tr("This folder can't be opened"))),
            Some(items) if items.is_empty() => Some((icons::FOLDER, tr("This folder is empty"))),
            Some(_) => None,
        }
    }

    /// The room the split button takes in the top bar: none in the file dialog, which has no split.
    pub(super) fn split_button_room(&self, button_w: f32) -> f32 {
        if self.chooser.is_none() { button_w } else { 0.0 }
    }

    /// Take the Switch pane keys out of the input before egui sees them, so egui doesn't move the
    /// keyboard focus with Tab; they are acted on in `act_on_switch_pane`. Only while a split tab is on
    /// screen in the main window and no dialog, menu or popup is open. While something has the keyboard
    /// (a text field, a button reached with Tab) only a function key such as F6 is taken; the path and
    /// search fields count from the frame they open, before egui hands them the focus.
    pub(super) fn intercept_switch_pane(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // The hook sees every window's input: only the main window's Tab is ours
        if raw.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        // A switch is acted on in the frame it was pressed, or dropped
        self.switch_pane_pending = false;
        self.toggle_terminal_pending = false;
        let typing = self.is_editing_path || self.focus_search || ctx.memory(|m| m.focused()).is_some();
        let popup = self.dialog.is_some() || self.menu.is_some() || self.jobs_popover || self.picker.is_some() || self.glyph_picker.is_some() || self.color_picker.is_some() || self.show_settings || self.theme_editor;
        if !self.is_split() || self.picking() || popup || self.capturing_key {
            return;
        }
        let keys: Vec<(egui::Key, egui::Modifiers)> =
            crate::keymap::bindings(&self.settings.keybinds, crate::keymap::Action::SwitchPane).iter().filter_map(|b| crate::keymap::parse_binding(b)).collect();
        let mut taken = false;
        raw.events.retain(|event| {
            let egui::Event::Key { key, pressed, modifiers, .. } = event else { return true };
            // While typing, only a function key (F6) switches: Tab and anything else is typed.
            // A bare Tab binding takes Shift+Tab too: with two panes, back is the same as forward
            let ours = keys.iter().any(|(k, m)| {
                let shift_ok = modifiers.shift == m.shift || (*k == egui::Key::Tab && m.is_none());
                k == key && modifiers.command == m.command && modifiers.alt == m.alt && shift_ok && (!typing || is_function_key(*key))
            });
            taken |= ours && *pressed;
            !ours
        });
        self.switch_pane_pending |= taken;

        // F4 from inside the terminal closes it, before the terminal turns it into an escape sequence
        if self.terminal_has_keyboard() {
            let toggle: Vec<(egui::Key, egui::Modifiers)> =
                crate::keymap::bindings(&self.settings.keybinds, crate::keymap::Action::ToggleTerminal).iter().filter_map(|b| crate::keymap::parse_binding(b)).collect();
            let mut toggled = false;
            raw.events.retain(|event| {
                let egui::Event::Key { key, pressed, modifiers, .. } = event else { return true };
                let ours = is_function_key(*key) && toggle.iter().any(|(k, m)| k == key && modifiers.command == m.command && modifiers.alt == m.alt && modifiers.shift == m.shift);
                toggled |= ours && *pressed;
                !ours
            });
            self.toggle_terminal_pending |= toggled;
        }
    }

    /// Switch panes if the Switch pane key was pressed this frame. True when it did.
    pub(super) fn act_on_switch_pane(&mut self, ctx: &egui::Context) -> bool {
        if !std::mem::take(&mut self.switch_pane_pending) || !self.is_split() {
            return false;
        }
        // With a terminal, the keyboard moves between it and the folder pane
        if let Some(split) = self.tabs[self.active_tab].split.as_mut().filter(|s| s.terminal.is_some()) {
            split.terminal_focused = !split.terminal_focused;
            self.is_editing_path = false;
            if let Some(id) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
            return true;
        }
        // A field being typed in belongs to the pane being left
        self.is_editing_path = false;
        if let Some(id) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
        self.focus_other_pane();
        true
    }

    /// Split view's keys, from the keyboard handler: toggle the split, and switch panes. True when one acted.
    pub(super) fn handle_split_keys(&mut self, ctx: &egui::Context) -> bool {
        let mut acted = self.act_on_switch_pane(ctx);
        if !self.picking() && self.is_act_pressed(ctx, crate::keymap::Action::ToggleSplit) {
            self.toggle_split();
            acted = true;
        }
        acted
    }

    /// Let files be dropped on the parked side: anywhere on it moves them to its folder, and on one of
    /// its folders into that folder. Zones pushed later win, so the folders go after the pane.
    pub(super) fn push_partner_drop_zones(&mut self) {
        let Some(split) = self.tabs[self.active_tab].split.as_ref() else { return };
        let rect = split.partner_rect;
        if split.partner.search_query.trim().is_empty() && !is_virtual(&split.partner.current_path) {
            self.drop_zones.push(dnd::DropZone { rect, dest: split.partner.current_path.clone() });
        }
        let Some(items) = split.partner.items.as_ref() else { return };
        for (idx, row) in &split.partner_rows {
            if let Some(item) = items.get(*idx).filter(|i| i.is_dir && row.intersects(rect)) {
                self.drop_zones.push(dnd::DropZone { rect: row.intersect(rect), dest: item.path.clone() });
            }
        }
    }

    /// Put the parked side's folder, listing and selection where the renderers look, keeping the
    /// focused side's own in the returned value.
    fn lend_view_to_partner(&mut self) -> LiveView {
        let tab = self.active_tab;
        let split = self.tabs[tab].split.as_mut().expect("split tab");
        let partner = &mut split.partner;
        std::mem::swap(&mut self.current_path, &mut partner.current_path);
        std::mem::swap(&mut self.search_query, &mut partner.search_query);
        std::mem::swap(&mut self.type_filter, &mut partner.type_filter);
        std::mem::swap(&mut self.sort_by, &mut partner.sort_by);
        std::mem::swap(&mut self.sort_order, &mut partner.sort_order);
        let items = partner.items.take().unwrap_or_default();
        let chosen: HashSet<&PathBuf> = partner.selection.iter().collect();
        let selection: BTreeSet<usize> = if chosen.is_empty() { BTreeSet::new() } else { items.iter().enumerate().filter(|(_, i)| chosen.contains(&i.path)).map(|(n, _)| n).collect() };
        let focused = partner.focus.as_ref().and_then(|f| items.iter().position(|i| &i.path == f));
        LiveView {
            items: std::mem::replace(&mut self.items, items),
            selection: std::mem::replace(&mut self.selection, selection),
            selected_index: std::mem::replace(&mut self.selected_index, focused),
            anchor: self.anchor.take(),
            last_cursor: self.last_cursor.take(),
            last_item_rects: std::mem::take(&mut self.last_item_rects),
            scroll_to_selected: std::mem::take(&mut self.scroll_to_selected),
            drag_select: self.drag_select.take(),
            last_rubberband: self.last_rubberband.take(),
            visible_rows: self.visible_rows.clone(),
            grid_cols: self.grid_cols,
            dnd_view: self.dnd_view,
            dnd: self.dnd.take(),
        }
    }

    /// Undo `lend_view_to_partner`, keeping the rows the parked side was drawn with.
    fn take_view_back(&mut self, saved: LiveView) {
        let partner_items = std::mem::replace(&mut self.items, saved.items);
        let rows = std::mem::replace(&mut self.last_item_rects, saved.last_item_rects);
        self.selection = saved.selection;
        self.selected_index = saved.selected_index;
        self.anchor = saved.anchor;
        self.last_cursor = saved.last_cursor;
        self.scroll_to_selected = saved.scroll_to_selected;
        self.drag_select = saved.drag_select;
        self.last_rubberband = saved.last_rubberband;
        self.visible_rows = saved.visible_rows;
        self.grid_cols = saved.grid_cols;
        self.dnd_view = saved.dnd_view;
        self.dnd = saved.dnd;
        let tab = self.active_tab;
        let split = self.tabs[tab].split.as_mut().expect("split tab");
        let partner = &mut split.partner;
        std::mem::swap(&mut self.current_path, &mut partner.current_path);
        std::mem::swap(&mut self.search_query, &mut partner.search_query);
        std::mem::swap(&mut self.type_filter, &mut partner.type_filter);
        std::mem::swap(&mut self.sort_by, &mut partner.sort_by);
        std::mem::swap(&mut self.sort_order, &mut partner.sort_order);
        partner.items = Some(partner_items);
        split.partner_rows = rows;
    }

    /// The id that keeps the scroll position and animations of the side being drawn apart.
    pub(super) fn live_pane_id(&self) -> u64 {
        let tab = &self.tabs[self.active_tab];
        match &tab.split {
            Some(split) if self.split_drawing_partner => split.partner_id,
            Some(split) => split.live_id,
            None => tab.id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use crate::settings::Settings;
    use crate::ui::theme::SerpantinumTheme;

    /// A fresh folder tree `<tmp>/ski_split_<name>_<pid>/{a,b}` and an app showing `a`.
    fn split_app(name: &str) -> (SkiApp, PathBuf) {
        let base = std::env::temp_dir().join(format!("ski_split_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a/inner")).unwrap();
        std::fs::create_dir_all(base.join("b")).unwrap();
        std::fs::write(base.join("a/file.txt"), "x").unwrap();
        let base = base.canonicalize().unwrap();
        let ctx = egui::Context::default();
        let mut app = SkiApp::new(base.join("a"), SerpantinumTheme::default(), Settings::default(), &ctx);
        app.reload_items();
        (app, base)
    }

    /// The folder the side that is not focused shows.
    fn partner_folder(app: &SkiApp) -> Option<&Path> {
        app.tabs[app.active_tab].split.as_ref().map(|s| s.partner.current_path.as_path())
    }

    /// Show `dir` in the focused pane without recording it in the desktop's recent files.
    fn show(app: &mut SkiApp, dir: PathBuf) {
        app.current_path = dir;
        app.reload_items();
    }

    /// One frame of the split drawn into a 1200x800 window, with `events` as that frame's input.
    fn draw_split(app: &mut SkiApp, ctx: &egui::Context, events: Vec<egui::Event>) {
        let time = ctx.input(|i| i.time) + 1.0 / 60.0;
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))), events, time: Some(time), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| app.render_split(ui));
        out.textures_delta.clear();
    }

    fn many_files(app: &mut SkiApp, base: &Path) {
        for i in 0..200 {
            std::fs::write(base.join(format!("a/f_{i:03}.txt")), "x").unwrap();
        }
        app.reload_items();
    }

    #[test]
    fn each_pane_keeps_its_scroll_position_in_either_role() {
        let (mut app, base) = split_app("scroll");
        many_files(&mut app, &base);
        let ctx = app.ctx.clone();
        app.toggle_split();
        let split = app.tabs[app.active_tab].split.as_ref().unwrap();
        assert_eq!(split.live_id, app.tabs[app.active_tab].id, "the focused pane keeps the unsplit tab's scroll");
        let (live, partner) = (split.live_id, split.partner_id);
        draw_split(&mut app, &ctx, vec![]);
        draw_split(&mut app, &ctx, vec![]);
        let offset = |id| egui::scroll_area::State::load(&ctx, pane_scroll_id(id)).map(|s| s.clamped_offset().y);
        assert_eq!(offset(live), Some(0.0), "live pane's scroll lives at its pane id");
        assert_eq!(offset(partner), Some(0.0), "partner pane's scroll lives at its pane id");

        // The wheel scrolls the pane it is over, even the one that is not focused
        let over_partner = app.tabs[app.active_tab].split.as_ref().unwrap().partner_rect.center();
        let wheel = egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -400.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() };
        draw_split(&mut app, &ctx, vec![egui::Event::PointerMoved(over_partner), wheel]);
        for _ in 0..30 {
            draw_split(&mut app, &ctx, vec![]);
        }
        let scrolled = offset(partner).unwrap();
        assert!(scrolled > 50.0, "partner scrolled by the wheel, got {scrolled}");
        assert_eq!(offset(live), Some(0.0));

        // Focused, it is drawn where it was
        app.focus_other_pane();
        draw_split(&mut app, &ctx, vec![]);
        assert_eq!(offset(partner).map(|y| y.round()), Some(scrolled.round()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dragging_a_partner_item_focuses_its_pane_and_drags_the_item() {
        let (mut app, base) = split_app("dragout");
        many_files(&mut app, &base);
        let ctx = app.ctx.clone();
        app.toggle_split();
        draw_split(&mut app, &ctx, vec![]);
        let split = app.tabs[app.active_tab].split.as_ref().unwrap();
        let items = split.partner.items.clone().unwrap();
        let (idx, row) = *split.partner_rows.iter().find(|(i, _)| items[*i].name == "f_003.txt").expect("row drawn");
        assert!(!split.focused_right);
        let press = egui::pos2(row.left() + 12.0, row.center().y);
        let button = |pressed| egui::Event::PointerButton { pos: press, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        draw_split(&mut app, &ctx, vec![egui::Event::PointerMoved(press), button(true)]);
        draw_split(&mut app, &ctx, vec![egui::Event::PointerMoved(press + egui::vec2(-40.0, 0.0))]);
        draw_split(&mut app, &ctx, vec![egui::Event::PointerMoved(press + egui::vec2(-80.0, 0.0))]);
        assert!(app.tabs[app.active_tab].split.as_ref().unwrap().focused_right, "the dragged-from pane is focused");
        let dnd = app.dnd.as_ref().expect("a drag started");
        assert_eq!(dnd.items, vec![items[idx].path.clone()]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn partner_draw_leaves_thumbnail_priority_to_the_live_pane() {
        let (mut app, base) = split_app("thumbs");
        many_files(&mut app, &base);
        app.settings.show_thumbnails = true;
        app.visible_rows = 0..10;
        app.prioritize_previews();
        let live: Vec<PathBuf> = app.thumbs.visible_paths().to_vec();
        assert!(!live.is_empty());
        app.split_drawing_partner = true;
        app.visible_rows = 150..160;
        app.prioritize_previews();
        assert_eq!(app.thumbs.visible_paths(), live.as_slice());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn switch_pane_leaves_other_windows_and_popups_alone() {
        let (mut app, base) = split_app("tabwindows");
        app.toggle_split();
        let ctx = app.ctx.clone();
        let tab = || egui::RawInput { events: vec![key_event(egui::Key::Tab, true)], ..Default::default() };

        let mut raw = egui::RawInput { viewport_id: egui::ViewportId::from_hash_of("settings window"), ..tab() };
        app.intercept_switch_pane(&ctx, &mut raw);
        assert_eq!(raw.events.len(), 1, "another window keeps its Tab");
        for open in [|a: &mut SkiApp| a.show_settings = true, |a: &mut SkiApp| a.jobs_popover = true, |a: &mut SkiApp| a.theme_editor = true] {
            open(&mut app);
            let mut raw = tab();
            app.intercept_switch_pane(&ctx, &mut raw);
            assert_eq!(raw.events.len(), 1, "a popup keeps its Tab");
            (app.show_settings, app.jobs_popover, app.theme_editor) = (false, false, false);
        }
        assert!(!app.switch_pane_pending);

        // A switch not acted on that frame is dropped, never fired later
        app.switch_pane_pending = true;
        app.intercept_switch_pane(&ctx, &mut egui::RawInput::default());
        assert!(!app.switch_pane_pending);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn partner_drop_zones_skip_folders_scrolled_out_of_view() {
        let (mut app, _base) = split_app("zones_in_view");
        app.toggle_split();
        let pane = egui::Rect::from_min_size(egui::pos2(600.0, 0.0), egui::vec2(600.0, 800.0));
        let split = app.tabs[app.active_tab].split.as_mut().unwrap();
        let inner = split.partner.items.as_ref().unwrap().iter().position(|i| i.name == "inner").unwrap();
        split.partner_rect = pane;
        split.partner_rows = vec![(inner, egui::Rect::from_min_size(egui::pos2(600.0, 5000.0), egui::vec2(600.0, 40.0)))];
        app.drop_zones.clear();
        app.push_partner_drop_zones();
        assert_eq!(app.drop_zones.len(), 1, "only the pane itself; the folder row is out of view");
    }

    #[test]
    fn split_button_takes_no_room_in_the_file_dialog() {
        let (mut app, _base) = split_app("button_room");
        assert_eq!(app.split_button_room(30.0), 30.0);
        let spec = crate::chooser::Spec {
            mode: crate::chooser::Mode::Open, multiple: false, title: None, accept_label: None, folder: None, name: None,
            files: Vec::new(), filters: Vec::new(), current_filter: 0, parent: None, app_id: None, choices: Vec::new(),
        };
        app.chooser = Some(crate::chooser::Chooser::new(spec));
        assert_eq!(app.split_button_room(30.0), 0.0);
    }

    #[test]
    fn rubber_band_in_the_focused_pane_fades_in_while_split() {
        let (mut app, base) = split_app("rubberband");
        let ctx = app.ctx.clone();
        app.toggle_split();
        draw_split(&mut app, &ctx, vec![]);
        // Below the two rows of the focused (left) pane
        let start = egui::pos2(150.0, 600.0);
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        draw_split(&mut app, &ctx, vec![egui::Event::PointerMoved(start), button(start, true)]);
        for step in 1..=20 {
            draw_split(&mut app, &ctx, vec![egui::Event::PointerMoved(start + egui::vec2(4.0 * step as f32, 3.0 * step as f32))]);
        }
        assert!(app.drag_select.is_some(), "a rubber band is being drawn");
        let fade = material::animate_for(&ctx, egui::Id::unique("rubberband_fade"), true, material::ANIM_FAST);
        assert!(fade > 0.5, "the rubber band has faded in, got {fade}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn partner_placeholder_says_what_the_pane_shows() {
        let (mut app, base) = split_app("placeholder");
        app.toggle_split();
        let says = |app: &SkiApp| app.partner_placeholder().map(|(_, text)| text);
        assert_eq!(says(&app), None, "a listing is drawn");

        let split = app.tabs[app.active_tab].split.as_mut().unwrap();
        split.partner.items = None;
        assert_eq!(says(&app), Some(tr("Click to show")), "not read yet");
        let (_tx, rx) = mpsc::channel();
        app.tabs[app.active_tab].split.as_mut().unwrap().partner_read = Some((base.join("a"), rx));
        assert_eq!(says(&app), Some(tr("Loading…")), "being read");

        let split = app.tabs[app.active_tab].split.as_mut().unwrap();
        split.partner_read = None;
        split.partner.items = Some(Vec::new());
        assert_eq!(says(&app), Some(tr("This folder is empty")));
        app.tabs[app.active_tab].split.as_mut().unwrap().partner_unreadable = true;
        assert_eq!(says(&app), Some(tr("This folder can't be opened")));

        let split = app.tabs[app.active_tab].split.as_mut().unwrap();
        split.partner_unreadable = false;
        split.partner.items = Some(vec![]);
        split.partner.search_query = "x".into();
        assert_eq!(says(&app), Some(tr("Click to show")), "search results are read when focused");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unreadable_partner_folder_is_marked() {
        let (mut app, base) = split_app("unreadable");
        app.toggle_split();
        let (tx, rx) = mpsc::channel();
        let split = app.tabs[app.active_tab].split.as_mut().unwrap();
        split.partner.items = None;
        split.partner_read = Some((split.partner.current_path.clone(), rx));
        tx.send(Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))).unwrap();
        app.poll_partner_listing();
        let split = app.tabs[app.active_tab].split.as_ref().unwrap();
        assert!(split.partner_unreadable);
        assert_eq!(split.partner.items.as_deref().map(<[FileItem]>::len), Some(0));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn f6_switches_from_text_fields_and_shift_tab_switches_too() {
        let (mut app, base) = split_app("f6");
        app.toggle_split();
        let ctx = app.ctx.clone();
        let press = |key, shift| egui::RawInput { events: vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers { shift, ..Default::default() } }], ..Default::default() };

        let mut raw = press(egui::Key::Tab, true);
        app.intercept_switch_pane(&ctx, &mut raw);
        assert!(raw.events.is_empty() && app.switch_pane_pending, "Shift+Tab switches back, as Tab does");

        app.is_editing_path = true;
        let mut raw = press(egui::Key::Tab, false);
        app.intercept_switch_pane(&ctx, &mut raw);
        assert_eq!(raw.events.len(), 1, "Tab stays with the path field");
        let mut raw = press(egui::Key::F6, false);
        app.intercept_switch_pane(&ctx, &mut raw);
        assert!(raw.events.is_empty() && app.switch_pane_pending, "F6 switches from anywhere");
        let before = app.tabs[app.active_tab].split.as_ref().unwrap().focused_right;
        app.handle_split_keys(&ctx);
        assert_ne!(app.tabs[app.active_tab].split.as_ref().unwrap().focused_right, before);
        assert!(!app.is_editing_path, "switching leaves the path field");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reopened_tab_comes_back_split() {
        let (mut app, base) = split_app("reopen");
        let ctx = app.ctx.clone();
        app.new_tab(base.join("a"));
        app.toggle_split();
        app.focus_other_pane();
        show(&mut app, base.join("b"));
        app.tabs[1].split.as_mut().unwrap().ratio = 0.35;
        app.close_tab(&ctx, 1);
        assert_eq!(app.tabs.len(), 1);
        assert!(!app.is_split(), "the split left with its tab");

        app.reopen_tab();
        assert_eq!(app.current_path, base.join("b"));
        let tab_id = app.tabs[app.active_tab].id;
        let split = app.tabs[app.active_tab].split.as_ref().expect("reopened split");
        assert_eq!(split.partner.current_path, base.join("a"));
        assert!(split.focused_right);
        assert_eq!(split.ratio, 0.35);
        assert_eq!(split.live_id, tab_id);
        assert_ne!(split.partner_id, tab_id);
        assert!(split.partner.items.is_none(), "read again when shown");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn click_on_a_stale_partner_keeps_what_was_clicked() {
        let (mut app, base) = split_app("stale_click");
        app.toggle_split();
        let file = base.join("a/file.txt");
        let split = app.tabs[app.active_tab].split.as_mut().unwrap();
        split.partner.stale = true;
        split.partner.selection = vec![base.join("a/inner")];
        app.focus_partner_selecting(Some(file.clone()));
        // The re-read the stale listing asked for lands
        app.reload_items();
        assert_eq!(app.selected_paths(), vec![file]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn other_clicks_on_the_partner_act_as_in_the_focused_pane() {
        let item = |app: &SkiApp, name: &str| {
            let split = app.tabs[app.active_tab].split.as_ref().unwrap();
            split.partner.items.as_ref().unwrap().iter().find(|i| i.name == name).cloned()
        };
        let pos = egui::pos2(900.0, 100.0);

        // Ctrl adds to what the pane had selected
        let (mut app, base) = split_app("other_clicks");
        let ctx = app.ctx.clone();
        app.toggle_split();
        app.tabs[app.active_tab].split.as_mut().unwrap().partner.selection = vec![base.join("a/inner")];
        let file = item(&app, "file.txt");
        app.click_partner(&ctx, PaneClick::Primary(egui::Modifiers::COMMAND), file, pos);
        assert!(app.tabs[app.active_tab].split.as_ref().unwrap().focused_right);
        let mut picked = app.selected_paths();
        picked.sort();
        assert_eq!(picked, vec![base.join("a/file.txt"), base.join("a/inner")]);

        // Right-click focuses, keeps a selection it lands in, and opens the item's menu
        app.focus_other_pane();
        app.tabs[app.active_tab].split.as_mut().unwrap().partner.selection = vec![base.join("a/inner"), base.join("a/file.txt")];
        let inner = item(&app, "inner");
        app.click_partner(&ctx, PaneClick::Secondary, inner, pos);
        assert!(app.menu.is_some(), "the item menu is open");
        assert_eq!(app.selected_paths().len(), 2);
        app.menu = None;

        // Middle-click on a folder opens it in a new tab
        app.focus_other_pane();
        let inner = item(&app, "inner");
        app.click_partner(&ctx, PaneClick::Middle, inner, pos);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.current_path, base.join("a/inner"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn f6_switches_through_the_key_handler_while_a_text_field_has_focus() {
        let (mut app, base) = split_app("f6_handler");
        let ctx = app.ctx.clone();
        app.toggle_split();
        let mut text = String::new();
        for pending in [false, false, true] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.text_edit_singleline(&mut text).request_focus();
                if pending {
                    app.switch_pane_pending = true;
                    app.handle_keyboard_inputs(ui.ctx());
                }
            });
            out.textures_delta.clear();
        }
        assert!(app.tabs[app.active_tab].split.as_ref().unwrap().focused_right, "F6 switched with a text field focused");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_rebound_switch_key_stays_out_of_text_fields() {
        let (mut app, base) = split_app("rebound");
        let ctx = app.ctx.clone();
        app.toggle_split();
        app.settings.keybinds.insert("switch_pane".into(), vec!["S".into(), "F6".into()]);
        app.is_editing_path = true;
        let mut raw = egui::RawInput { events: vec![key_event(egui::Key::S, true), key_event(egui::Key::F6, true)], ..Default::default() };
        app.intercept_switch_pane(&ctx, &mut raw);
        assert_eq!(raw.events.len(), 1, "S is typed, F6 is taken");
        assert!(matches!(raw.events[0], egui::Event::Key { key: egui::Key::S, .. }));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A folder this user can't list, or `None` when running as root, who can.
    fn unreadable_dir(base: &Path) -> Option<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let dir = base.join("locked");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::read_dir(&dir).is_err().then_some(dir)
    }

    fn unlock(dir: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
    }

    #[test]
    fn unreadable_folder_says_so_in_either_pane() {
        let (mut app, base) = split_app("unreadable_both");
        let Some(locked) = unreadable_dir(&base) else { return };
        show(&mut app, locked.clone());
        assert!(app.error_message.is_some());
        app.toggle_split();
        assert_eq!(app.partner_placeholder().map(|(_, t)| t), Some(tr("This folder can't be opened")), "split from it");

        // Focused again, it is read again and says why it is empty
        show(&mut app, base.join("a"));
        app.focus_other_pane();
        for _ in 0..400 {
            if app.error_message.is_some() {
                break;
            }
            app.poll_reload();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.current_path, locked);
        assert!(app.error_message.is_some(), "the focused pane shows the error, not an empty folder");
        unlock(&locked);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ctrl_click_on_a_stale_partner_survives_its_re_read() {
        let (mut app, base) = split_app("stale_ctrl");
        let ctx = app.ctx.clone();
        app.toggle_split();
        let split = app.tabs[app.active_tab].split.as_mut().unwrap();
        split.partner.stale = true;
        split.partner.selection = vec![base.join("a/inner")];
        let file = split.partner.items.as_ref().unwrap().iter().find(|i| i.name == "file.txt").cloned();
        app.click_partner(&ctx, PaneClick::Primary(egui::Modifiers::COMMAND), file, egui::pos2(900.0, 100.0));
        app.reload_items();
        let mut picked = app.selected_paths();
        picked.sort();
        assert_eq!(picked, vec![base.join("a/file.txt"), base.join("a/inner")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn split_session_round_trips() {
        let (mut app, base) = split_app("session");
        app.new_tab(base.join("a"));
        app.toggle_split();
        let partner_id = app.tabs[1].split.as_ref().unwrap().partner_id;
        app.focus_other_pane();
        show(&mut app, base.join("b"));
        app.tabs[1].split.as_mut().unwrap().ratio = 0.3;
        assert_eq!(app.tabs[1].split.as_ref().unwrap().live_id, partner_id);
        let (paths, active) = app.session();
        let splits = app.split_session();
        assert_eq!(splits, vec![crate::settings::SplitSession { tab: 1, partner: base.join("a"), focused_right: true, ratio: 0.3 }]);

        let ctx = egui::Context::default();
        let mut restored = SkiApp::new(paths[0].clone(), SerpantinumTheme::default(), Settings::default(), &ctx);
        restored.restore_tabs(&paths, active);
        let mut with_gone = splits.clone();
        with_gone.push(crate::settings::SplitSession { tab: 0, partner: base.join("gone"), focused_right: false, ratio: 0.5 });
        restored.restore_splits(&with_gone);
        assert_eq!(restored.active_tab, 1, "the active tab is shown again");
        assert_eq!(restored.current_path, base.join("b"));
        let split = restored.tabs[1].split.as_ref().expect("tab 1 is split again");
        assert_eq!(split.partner.current_path, base.join("a"));
        assert!(split.partner.items.is_none(), "read when shown");
        assert!(split.focused_right);
        assert_eq!(split.ratio, 0.3);
        assert!(restored.tabs[0].split.is_none(), "a split onto a folder that is gone is skipped");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn toggle_split_opens_partner_in_same_folder_and_toggles_off() {
        let (mut app, base) = split_app("toggle");
        assert!(!app.is_split());
        app.toggle_split();
        assert!(app.is_split());
        assert_eq!(partner_folder(&app), Some(base.join("a").as_path()));
        assert_eq!(app.current_path, base.join("a"));
        let partner = &app.tabs[app.active_tab].split.as_ref().unwrap().partner;
        assert!(partner.items.as_ref().is_some_and(|items| items.iter().any(|i| i.name == "file.txt")), "the partner shows at once");
        app.toggle_split();
        assert!(!app.is_split());
        assert_eq!(app.current_path, base.join("a"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn focus_swap_exchanges_folders_and_sides() {
        let (mut app, base) = split_app("swap");
        app.toggle_split();
        show(&mut app, base.join("b"));
        let (live_id, partner_id) = {
            let s = app.tabs[app.active_tab].split.as_ref().unwrap();
            assert!(!s.focused_right);
            (s.live_id, s.partner_id)
        };
        assert_eq!(app.live_pane_id(), live_id);
        app.focus_other_pane();
        assert_eq!(app.current_path, base.join("a"));
        assert_eq!(partner_folder(&app), Some(base.join("b").as_path()));
        let s = app.tabs[app.active_tab].split.as_ref().unwrap();
        assert!(s.focused_right);
        assert_eq!((s.live_id, s.partner_id), (partner_id, live_id), "each side keeps its own scroll id");
        assert!(app.items.iter().any(|i| i.name == "file.txt"), "the parked listing is shown at once");
        app.focus_other_pane();
        assert_eq!(app.current_path, base.join("b"));
        assert_eq!(partner_folder(&app), Some(base.join("a").as_path()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn each_tab_keeps_its_own_split() {
        let (mut app, base) = split_app("tabs");
        app.toggle_split();
        app.open_tab(base.join("b"), false);
        assert_eq!(app.active_tab, 1);
        assert!(!app.is_split());
        app.switch_tab(0);
        assert!(app.is_split());
        assert_eq!(partner_folder(&app), Some(base.join("a").as_path()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn closing_a_split_tab_leaves_others_unsplit() {
        let (mut app, base) = split_app("close");
        app.toggle_split();
        app.open_tab(base.join("b"), false);
        let ctx = app.ctx.clone();
        app.close_tab(&ctx, 0);
        assert_eq!(app.tabs.len(), 1);
        assert!(!app.is_split());
        assert_eq!(app.current_path, base.join("b"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn partner_listing_is_read_when_missing() {
        let (mut app, base) = split_app("read");
        app.toggle_split();
        std::fs::write(base.join("a/later.txt"), "x").unwrap();
        app.tabs[app.active_tab].split.as_mut().unwrap().partner.items = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while app.tabs[app.active_tab].split.as_ref().unwrap().partner.items.is_none() && std::time::Instant::now() < deadline {
            app.poll_partner_listing();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let items = app.tabs[app.active_tab].split.as_ref().unwrap().partner.items.clone().expect("read in the background");
        assert!(items.iter().any(|i| i.name == "later.txt"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn patching_adds_a_new_file_to_a_parked_state() {
        let (mut app, base) = split_app("patch");
        app.toggle_split();
        let mut state = app.tabs[app.active_tab].split.take().unwrap().partner;
        std::fs::write(base.join("a/new.txt"), "x").unwrap();
        let changed = BTreeMap::from([(base.join("a/new.txt"), true)]);
        watching::patch_parked_state(&mut state, &changed, false, &[], false, true, &|_| true);
        assert!(state.items.unwrap().iter().any(|i| i.name == "new.txt"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn partner_folder_removed_moves_up() {
        let (mut app, base) = split_app("gone");
        show(&mut app, base.join("a/inner"));
        app.toggle_split();
        show(&mut app, base.join("b"));
        std::fs::remove_dir_all(base.join("a/inner")).unwrap();
        app.patch_parked_tabs(&BTreeMap::new(), false, &[base.join("a/inner")]);
        assert_eq!(partner_folder(&app), Some(base.join("a").as_path()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn partner_folder_is_watched() {
        let (mut app, base) = split_app("watch");
        app.toggle_split();
        show(&mut app, base.join("b"));
        app.resync_watch();
        assert!(app.parked_watch_targets().contains(&base.join("a")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn split_rects_divides_and_clamps() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1006.0, 500.0));
        let (l, r, d) = split_rects(area, 0.5, 6.0);
        assert_eq!(l.width(), 500.0);
        assert_eq!(r.width(), 500.0);
        assert_eq!(d.width(), 6.0);
        assert_eq!(l.right(), d.left());
        assert_eq!(d.right(), r.left());
        assert_eq!((l.height(), r.height()), (500.0, 500.0));
        let (l, _, _) = split_rects(area, 0.05, 6.0);
        assert_eq!(l.width(), 200.0);
        let (l, _, _) = split_rects(area, 0.95, 6.0);
        assert_eq!(l.width(), 800.0);
    }

    #[test]
    fn partner_pane_takes_drops_for_its_folder() {
        let (mut app, base) = split_app("drop");
        app.toggle_split();
        show(&mut app, base.join("b"));
        app.focus_other_pane();
        // Focused on a (holding file.txt), partner on b
        let rect = egui::Rect::from_min_size(egui::pos2(500.0, 0.0), egui::vec2(500.0, 400.0));
        app.tabs[app.active_tab].split.as_mut().unwrap().partner_rect = rect;
        app.push_partner_drop_zones();
        let items = vec![base.join("a/file.txt")];
        assert_eq!(app.drop_target(egui::pos2(700.0, 100.0), &items).map(|t| t.0), Some(base.join("b")));
        assert!(app.drop_target(egui::pos2(100.0, 100.0), &items).is_none(), "outside the partner");

        // A folder row inside the partner targets that folder
        app.drop_zones.clear();
        std::fs::create_dir_all(base.join("b/sub")).unwrap();
        let split = app.tabs[app.active_tab].split.as_mut().unwrap();
        split.partner_rect = rect;
        let sub = FileItem::from_path(&base.join("b/sub")).unwrap();
        split.partner.items = Some(vec![sub]);
        split.partner_rows = vec![(0, egui::Rect::from_min_size(egui::pos2(500.0, 0.0), egui::vec2(500.0, 30.0)))];
        app.push_partner_drop_zones();
        assert_eq!(app.drop_target(egui::pos2(700.0, 10.0), &items).map(|t| t.0), Some(base.join("b/sub")));
        assert_eq!(app.drop_target(egui::pos2(700.0, 100.0), &items).map(|t| t.0), Some(base.join("b")));

        // A partner on the folder the files already sit in refuses them
        app.drop_zones.clear();
        app.tabs[app.active_tab].split.as_mut().unwrap().partner.current_path = base.join("a");
        app.tabs[app.active_tab].split.as_mut().unwrap().partner_rows.clear();
        app.push_partner_drop_zones();
        assert!(app.drop_target(egui::pos2(700.0, 100.0), &items).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn key_event(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn switch_pane_keys_are_taken_before_egui_sees_them() {
        let (mut app, base) = split_app("keys");
        let ctx = app.ctx.clone();
        let mut raw = egui::RawInput { events: vec![key_event(egui::Key::Tab, true), key_event(egui::Key::Tab, false), key_event(egui::Key::A, true)], ..Default::default() };
        app.intercept_switch_pane(&ctx, &mut raw);
        assert_eq!(raw.events.len(), 3, "unsplit: Tab is left alone");
        assert!(!app.switch_pane_pending);

        app.toggle_split();
        app.intercept_switch_pane(&ctx, &mut raw);
        assert_eq!(raw.events, vec![key_event(egui::Key::A, true)], "split: Tab press and release are taken");
        assert!(app.switch_pane_pending);

        let mut raw = egui::RawInput { events: vec![key_event(egui::Key::F6, true)], ..Default::default() };
        app.switch_pane_pending = false;
        app.intercept_switch_pane(&ctx, &mut raw);
        assert!(raw.events.is_empty() && app.switch_pane_pending, "F6 too");

        // The path field and the search field keep Tab, even on the frame before they take the focus
        app.switch_pane_pending = false;
        app.is_editing_path = true;
        let mut raw = egui::RawInput { events: vec![key_event(egui::Key::Tab, true)], ..Default::default() };
        app.intercept_switch_pane(&ctx, &mut raw);
        assert_eq!(raw.events.len(), 1, "path field");
        app.is_editing_path = false;
        app.focus_search = true;
        app.intercept_switch_pane(&ctx, &mut raw);
        assert_eq!(raw.events.len(), 1, "search field about to take the focus");
        app.focus_search = false;
        assert!(!app.switch_pane_pending);

        // A dialog keeps its Tab
        app.switch_pane_pending = false;
        app.menu = None;
        app.dialog = Some(Dialog::Shortcuts);
        let mut raw = egui::RawInput { events: vec![key_event(egui::Key::Tab, true)], ..Default::default() };
        app.intercept_switch_pane(&ctx, &mut raw);
        assert_eq!(raw.events.len(), 1);
        assert!(!app.switch_pane_pending);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn no_split_while_picking() {
        let (mut app, base) = split_app("chooser");
        let args: Vec<String> = ["--chooser", "--mode", "open"].iter().map(|s| s.to_string()).collect();
        app.chooser = crate::chooser::Spec::parse(&args).map(crate::chooser::Chooser::new);
        assert!(app.picking());
        app.toggle_split();
        assert!(!app.is_split());
        let _ = std::fs::remove_dir_all(&base);
    }
}
