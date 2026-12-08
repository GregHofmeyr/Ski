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
            self.tabs[self.active_tab].split = Some(Split { partner, partner_id, live_id, focused_right: false, ratio: 0.5 });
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
