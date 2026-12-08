//! Split view: a tab can show two folders side by side. The focused side lives in the `SkiApp`
//! fields like any shown tab; the other side is parked in `TabSlot::split` and swapped in on focus.
use super::*;
use tabs::TabState;

/// Narrowest and widest share of the width the left pane can take.
pub(super) const SPLIT_RATIO_MIN: f32 = 0.2;
pub(super) const SPLIT_RATIO_MAX: f32 = 0.8;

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
    /// The partner's folder being read in the background, when it had no listing or a stale one.
    partner_read: Option<(PathBuf, mpsc::Receiver<std::io::Result<Vec<FileItem>>>)>,
}

impl SkiApp {
    /// The tab on screen shows two folders.
    pub(super) fn is_split(&self) -> bool {
        self.tabs[self.active_tab].split.is_some()
    }

    /// The folder the side that is not focused shows.
    pub(super) fn partner_folder(&self) -> Option<&Path> {
        self.tabs[self.active_tab].split.as_ref().map(|s| s.partner.current_path.as_path())
    }

    /// Split the tab on screen, the new side opening on the same folder; or go back to one folder,
    /// keeping the focused side.
    pub(super) fn toggle_split(&mut self) {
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
            let (partner_id, live_id) = (self.next_tab_id, self.next_tab_id + 1);
            self.next_tab_id += 2;
            self.tabs[self.active_tab].split = Some(Split { partner, partner_id, live_id, focused_right: false, ratio: 0.5, partner_read: None });
        }
        self.resync_watch();
    }

    /// Focus the other side: the two swap places the way tabs do when switched.
    pub(super) fn focus_other_pane(&mut self) {
        let Some(mut split) = self.tabs[self.active_tab].split.take() else { return };
        let live = self.take_tab_state();
        let shown = std::mem::replace(&mut split.partner, live);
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
                        // A folder that can't be read shows as empty rather than being read again every frame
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

    /// Show `dir` in the focused pane without recording it in the desktop's recent files.
    fn show(app: &mut SkiApp, dir: PathBuf) {
        app.current_path = dir;
        app.reload_items();
    }

    #[test]
    fn toggle_split_opens_partner_in_same_folder_and_toggles_off() {
        let (mut app, base) = split_app("toggle");
        assert!(!app.is_split());
        app.toggle_split();
        assert!(app.is_split());
        assert_eq!(app.partner_folder(), Some(base.join("a").as_path()));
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
        assert_eq!(app.partner_folder(), Some(base.join("b").as_path()));
        let s = app.tabs[app.active_tab].split.as_ref().unwrap();
        assert!(s.focused_right);
        assert_eq!((s.live_id, s.partner_id), (partner_id, live_id), "each side keeps its own scroll id");
        assert!(app.items.iter().any(|i| i.name == "file.txt"), "the parked listing is shown at once");
        app.focus_other_pane();
        assert_eq!(app.current_path, base.join("b"));
        assert_eq!(app.partner_folder(), Some(base.join("a").as_path()));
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
        assert_eq!(app.partner_folder(), Some(base.join("a").as_path()));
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
        assert_eq!(app.partner_folder(), Some(base.join("a").as_path()));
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
