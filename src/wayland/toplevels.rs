use std::collections::HashMap;

use wayland_client::{
    Proxy, QueueHandle, backend::ObjectId, globals::GlobalList, protocol::wl_seat::WlSeat,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

use crate::state::{AppState, ToplevelInfo};
use crate::wayland::WaylandState;

/// Action chosen when left-clicking a taskbar entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleAction {
    Minimize,
    UnminimizeAndActivate,
    Activate,
}

/// Decides what request(s) to send on a taskbar left-click given the window's flags.
pub fn decide_toggle_action(activated: bool, minimized: bool) -> ToggleAction {
    if activated {
        ToggleAction::Minimize
    } else if minimized {
        ToggleAction::UnminimizeAndActivate
    } else {
        ToggleAction::Activate
    }
}

/// Parses a `zwlr_foreign_toplevel_handle_v1::Event::State` byte slice into `(activated, minimized)`.
///
/// Each entry in the Wayland array is a native-endian `u32` enum discriminant; trailing partial
/// bytes are ignored safely.
pub fn parse_toplevel_state(bytes: &[u8]) -> (bool, bool) {
    let mut activated = false;
    let mut minimized = false;
    for chunk in bytes.chunks_exact(4) {
        let raw = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        match zwlr_foreign_toplevel_handle_v1::State::try_from(raw) {
            Ok(zwlr_foreign_toplevel_handle_v1::State::Activated) => activated = true,
            Ok(zwlr_foreign_toplevel_handle_v1::State::Minimized) => minimized = true,
            _ => {}
        }
    }
    (activated, minimized)
}

#[derive(Debug, Clone)]
struct StagedToplevel {
    id: u32,
    app_id: String,
    title: String,
    activated: bool,
    minimized: bool,
    workspace: Option<u32>,
    done_once: bool,
}

/// Pure, compositor-independent staging tracker for `zwlr_foreign_toplevel_manager_v1` handles.
///
/// Updates are staged per handle and only published into `AppState.toplevels` on `Done` or `Closed`
/// (and only once a handle has received its initial `Done`).
///
/// No protocol says which workspace a window is on, so the tracker works it out. Compositors open
/// windows on the current workspace and only focus windows there, switching workspace first if
/// needed. A window that moves to another workspace unfocused is therefore filed under its old one
/// until it is focused again.
#[derive(Debug, Clone)]
pub struct ToplevelTracker<K = ObjectId> {
    next_id: u32,
    entries: Vec<(K, StagedToplevel)>,
    /// Whether windows that show up from now on were just opened.
    started: bool,
}

impl<K: PartialEq> Default for ToplevelTracker<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: PartialEq> ToplevelTracker<K> {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            entries: Vec::new(),
            started: false,
        }
    }

    /// Call once the windows that were already open have been announced.
    pub fn mark_started(&mut self) {
        self.started = true;
    }

    /// Registers a new toplevel handle key and returns its stable client-side `id`.
    pub fn add_handle(&mut self, key: K) -> u32 {
        if let Some((_, entry)) = self.entries.iter().find(|(k, _)| k == &key) {
            return entry.id;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.entries.push((
            key,
            StagedToplevel {
                id,
                app_id: String::new(),
                title: String::new(),
                activated: false,
                minimized: false,
                workspace: None,
                done_once: false,
            },
        ));
        id
    }

    pub fn set_title(&mut self, key: &K, title: String) {
        if let Some(entry) = self.find_mut(key) {
            entry.title = title;
        }
    }

    pub fn set_app_id(&mut self, key: &K, app_id: String) {
        if let Some(entry) = self.find_mut(key) {
            entry.app_id = app_id;
        }
    }

    pub fn set_state(&mut self, key: &K, activated: bool, minimized: bool) {
        if let Some(entry) = self.find_mut(key) {
            entry.activated = activated;
            entry.minimized = minimized;
        }
    }

    /// Marks `key` initialized and publishes the snapshot into `target` if it changed.
    ///
    /// A window that was just opened is filed under `current_workspace`.
    pub fn mark_done(
        &mut self,
        key: &K,
        current_workspace: Option<u32>,
        target: &mut Vec<ToplevelInfo>,
    ) -> bool {
        let started = self.started;
        let Some(entry) = self.find_mut(key) else {
            return false;
        };
        if started && !entry.done_once {
            entry.workspace = current_workspace;
        }
        entry.done_once = true;
        self.publish_if_changed(target)
    }

    /// Files window `id` under `workspace` and publishes the snapshot if it changed.
    pub fn set_workspace(
        &mut self,
        id: u32,
        workspace: u32,
        target: &mut Vec<ToplevelInfo>,
    ) -> bool {
        if let Some((_, entry)) = self.entries.iter_mut().find(|(_, entry)| entry.id == id) {
            entry.workspace = Some(workspace);
        }
        self.publish_if_changed(target)
    }

    /// Removes `key` on `Closed` and publishes the updated snapshot into `target` if it changed.
    pub fn remove_closed(
        &mut self,
        key: &K,
        target: &mut Vec<ToplevelInfo>,
    ) -> (Option<u32>, bool) {
        let Some(pos) = self.entries.iter().position(|(k, _)| k == key) else {
            return (None, false);
        };
        let (_, removed) = self.entries.remove(pos);
        let changed = self.publish_if_changed(target);
        (Some(removed.id), changed)
    }

    /// Returns the staged `(activated, minimized)` flags for client-side `id`.
    pub fn state_flags(&self, id: u32) -> Option<(bool, bool)> {
        self.entries
            .iter()
            .find(|(_, entry)| entry.id == id)
            .map(|(_, entry)| (entry.activated, entry.minimized))
    }

    /// Clears all staged entries (used on manager `Finished`).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns all initialized (`done_once`) toplevels in insertion order.
    pub fn snapshot(&self) -> Vec<ToplevelInfo> {
        self.entries
            .iter()
            .map(|(_, entry)| entry)
            .filter(|entry| entry.done_once)
            .map(|entry| ToplevelInfo {
                id: entry.id,
                app_id: entry.app_id.clone(),
                title: entry.title.clone(),
                activated: entry.activated,
                minimized: entry.minimized,
                workspace: entry.workspace,
            })
            .collect()
    }

    fn publish_if_changed(&self, target: &mut Vec<ToplevelInfo>) -> bool {
        let next = self.snapshot();
        if *target != next {
            *target = next;
            true
        } else {
            false
        }
    }

    fn find_mut(&mut self, key: &K) -> Option<&mut StagedToplevel> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, entry)| entry)
    }
}

/// Live Wayland proxy container for optional `zwlr_foreign_toplevel_manager_v1` integration.
pub struct ToplevelsState {
    manager: Option<ZwlrForeignToplevelManagerV1>,
    handles: HashMap<u32, ZwlrForeignToplevelHandleV1>,
    tracker: ToplevelTracker<ObjectId>,
}

impl ToplevelsState {
    /// Optionally binds `zwlr_foreign_toplevel_manager_v1` (v1..=3). Returns a no-op state if absent.
    pub fn bind(globals: &GlobalList, qh: &QueueHandle<WaylandState>) -> Self {
        let manager: Option<ZwlrForeignToplevelManagerV1> = globals.bind(qh, 1..=3, ()).ok();
        if manager.is_none() {
            log::debug!("zwlr_foreign_toplevel_manager_v1 not advertised; taskbar disabled");
        }
        Self {
            manager,
            handles: HashMap::new(),
            tracker: ToplevelTracker::new(),
        }
    }

    pub fn handle_manager_event(
        &mut self,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        app: &mut AppState,
    ) {
        match event {
            zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } => {
                let id = self.tracker.add_handle(toplevel.id());
                self.handles.insert(id, toplevel);
            }
            zwlr_foreign_toplevel_manager_v1::Event::Finished => {
                self.manager = None;
                for (_, handle) in self.handles.drain() {
                    handle.destroy();
                }
                self.tracker.clear();
                if !app.toplevels.is_empty() {
                    app.toplevels.clear();
                    app.bar_dirty = true;
                }
            }
            _ => {}
        }
    }

    pub fn handle_toplevel_event(
        &mut self,
        proxy: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        app: &mut AppState,
    ) {
        let key = proxy.id();
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                self.tracker.set_title(&key, title);
            }
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                self.tracker.set_app_id(&key, app_id);
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state } => {
                let (activated, minimized) = parse_toplevel_state(&state);
                self.tracker.set_state(&key, activated, minimized);
            }
            zwlr_foreign_toplevel_handle_v1::Event::Done => {
                let current = app.current_workspace();
                if self.tracker.mark_done(&key, current, &mut app.toplevels) {
                    app.bar_dirty = true;
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                let (removed_id, changed) = self.tracker.remove_closed(&key, &mut app.toplevels);
                if let Some(id) = removed_id {
                    self.handles.remove(&id);
                }
                proxy.destroy();
                if changed {
                    app.bar_dirty = true;
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::OutputEnter { .. }
            | zwlr_foreign_toplevel_handle_v1::Event::OutputLeave { .. }
            | zwlr_foreign_toplevel_handle_v1::Event::Parent { .. } => {}
            _ => {}
        }
    }

    /// Windows announced from now on were just opened, not already there.
    pub fn mark_started(&mut self) {
        self.tracker.mark_started();
    }

    /// Files the focused window under the current workspace.
    ///
    /// Only call this when the compositor has sent all of a focus or workspace change. Halfway, the
    /// new workspace can already be active while the window left behind still counts as focused.
    pub fn file_focused(&mut self, app: &mut AppState) {
        if let Some((id, workspace)) = app.focused_toplevel() {
            if self
                .tracker
                .set_workspace(id, workspace, &mut app.toplevels)
            {
                app.bar_dirty = true;
            }
        }
    }

    /// Toggles minimize/focus for toplevel `id` based on its current `(activated, minimized)` state.
    pub fn toggle_toplevel(&self, id: u32, seat: &WlSeat) {
        let (Some(handle), Some((activated, minimized))) =
            (self.handles.get(&id), self.tracker.state_flags(id))
        else {
            return;
        };
        match decide_toggle_action(activated, minimized) {
            ToggleAction::Minimize => handle.set_minimized(),
            ToggleAction::UnminimizeAndActivate => {
                handle.unset_minimized();
                handle.activate(seat);
            }
            ToggleAction::Activate => handle.activate(seat),
        }
    }

    /// Requests closing toplevel `id`.
    pub fn close_toplevel(&self, id: u32) {
        if let Some(handle) = self.handles.get(&id) {
            handle.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_states(states: &[u32]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(states.len() * 4);
        for state in states {
            bytes.extend_from_slice(&state.to_ne_bytes());
        }
        bytes
    }

    #[test]
    fn parse_state_bytes_handles_empty_valid_unknown_and_partial_slices() {
        assert_eq!(parse_toplevel_state(&[]), (false, false));
        assert_eq!(parse_toplevel_state(&[1, 2]), (false, false));

        let maximized = zwlr_foreign_toplevel_handle_v1::State::Maximized as u32;
        let minimized = zwlr_foreign_toplevel_handle_v1::State::Minimized as u32;
        let activated = zwlr_foreign_toplevel_handle_v1::State::Activated as u32;
        let fullscreen = zwlr_foreign_toplevel_handle_v1::State::Fullscreen as u32;

        assert_eq!(
            parse_toplevel_state(&encode_states(&[maximized, activated, fullscreen])),
            (true, false)
        );
        assert_eq!(
            parse_toplevel_state(&encode_states(&[minimized, 999])),
            (false, true)
        );

        let mut with_tail = encode_states(&[activated, minimized]);
        with_tail.extend_from_slice(&[0xff, 0xee, 0xdd]);
        assert_eq!(parse_toplevel_state(&with_tail), (true, true));
    }

    #[test]
    fn toggle_action_matches_focus_and_minimize_rules() {
        assert_eq!(decide_toggle_action(true, false), ToggleAction::Minimize);
        assert_eq!(decide_toggle_action(true, true), ToggleAction::Minimize);
        assert_eq!(
            decide_toggle_action(false, true),
            ToggleAction::UnminimizeAndActivate
        );
        assert_eq!(decide_toggle_action(false, false), ToggleAction::Activate);
    }

    #[test]
    fn staging_waits_for_done_and_removes_on_close() {
        let mut tracker = ToplevelTracker::new();
        let mut published = Vec::new();

        let id1 = tracker.add_handle(100);
        tracker.set_app_id(&100, "foot".into());
        tracker.set_title(&100, "terminal".into());
        tracker.set_state(&100, true, false);
        assert!(published.is_empty());

        assert!(tracker.mark_done(&100, None, &mut published));
        assert_eq!(
            published,
            vec![ToplevelInfo {
                id: id1,
                app_id: "foot".into(),
                title: "terminal".into(),
                activated: true,
                minimized: false,
                workspace: None,
            }]
        );

        // Redundant done does not report a change.
        assert!(!tracker.mark_done(&100, None, &mut published));

        // Second handle is hidden until its own Done arrives, even when handle 100 receives Done.
        let id2 = tracker.add_handle(200);
        tracker.set_app_id(&200, "firefox".into());
        tracker.set_title(&200, "Browser".into());
        assert!(!tracker.mark_done(&100, None, &mut published));
        assert_eq!(published.len(), 1);

        assert!(tracker.mark_done(&200, None, &mut published));
        assert_eq!(
            published.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![id1, id2]
        );

        // Staged title edit does not mutate published snapshot before Done.
        tracker.set_title(&100, "vim".into());
        assert_eq!(published[0].title, "terminal");
        assert!(tracker.mark_done(&100, None, &mut published));
        assert_eq!(published[0].title, "vim");

        // Closing handle 100 removes it and reports change.
        assert_eq!(
            tracker.remove_closed(&100, &mut published),
            (Some(id1), true)
        );
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].id, id2);
        assert_eq!(tracker.state_flags(id1), None);

        // Closing an uninitialized handle removes it without reporting a snapshot change.
        let id3 = tracker.add_handle(300);
        assert_eq!(
            tracker.remove_closed(&300, &mut published),
            (Some(id3), false)
        );
        assert_eq!(published.len(), 1);
    }

    #[test]
    fn windows_are_filed_under_the_workspace_they_open_or_get_focused_on() {
        let mut tracker = ToplevelTracker::new();
        let mut published = Vec::new();
        let workspace_of = |published: &[ToplevelInfo], id| {
            let window = published.iter().find(|tl| tl.id == id).expect("window");
            window.workspace
        };

        // Already open when labbar starts: could be anywhere.
        let old = tracker.add_handle(100);
        tracker.mark_done(&100, Some(1), &mut published);
        assert_eq!(workspace_of(&published, old), None);

        // Opened later: on the current workspace.
        tracker.mark_started();
        let new = tracker.add_handle(200);
        tracker.mark_done(&200, Some(1), &mut published);
        assert_eq!(workspace_of(&published, new), Some(1));

        // Later updates, such as a new title, do not move a window.
        tracker.set_title(&200, "renamed".into());
        assert!(tracker.mark_done(&200, Some(2), &mut published));
        assert_eq!(workspace_of(&published, new), Some(1));
        assert!(!tracker.mark_done(&100, Some(2), &mut published));

        assert!(tracker.set_workspace(old, 3, &mut published));
        assert_eq!(workspace_of(&published, old), Some(3));
        assert!(!tracker.set_workspace(old, 3, &mut published));
    }
}
