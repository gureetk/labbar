use std::collections::HashMap;

use wayland_client::{Proxy, QueueHandle, WEnum, backend::ObjectId, globals::GlobalList};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
    ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};

use crate::state::{AppState, WorkspaceInfo};
use crate::wayland::WaylandState;

/// Decodes `ext_workspace_handle_v1::State` bitflags into `(active, urgent, hidden)`.
pub fn decode_workspace_state(raw: WEnum<ext_workspace_handle_v1::State>) -> (bool, bool, bool) {
    let bits = match raw {
        WEnum::Value(bits) => bits,
        WEnum::Unknown(val) => ext_workspace_handle_v1::State::from_bits_truncate(val),
    };
    (
        bits.contains(ext_workspace_handle_v1::State::Active),
        bits.contains(ext_workspace_handle_v1::State::Urgent),
        bits.contains(ext_workspace_handle_v1::State::Hidden),
    )
}

/// Parses a Wayland `wl_array` of native-endian `u32` coordinates, ignoring trailing partial bytes.
pub fn parse_coordinates(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

#[derive(Debug, Clone)]
struct StagedWorkspace {
    id: u32,
    protocol_id: Option<String>,
    name: String,
    coordinates: Vec<u32>,
    active: bool,
    urgent: bool,
    hidden: bool,
    removed: bool,
    insertion_order: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum WorkspaceSortKey<'a> {
    Coordinates(&'a [u32], u64),
    Numeric(u64, u64),
    Insertion(u64),
}

impl StagedWorkspace {
    fn sort_key(&self) -> WorkspaceSortKey<'_> {
        if !self.coordinates.is_empty() {
            WorkspaceSortKey::Coordinates(&self.coordinates, self.insertion_order)
        } else if let Ok(num) = self.name.trim().parse::<u64>() {
            WorkspaceSortKey::Numeric(num, self.insertion_order)
        } else {
            WorkspaceSortKey::Insertion(self.insertion_order)
        }
    }
}

/// Pure, compositor-independent staging tracker for `ext_workspace_v1` handles.
///
/// Mutations are buffered per handle and only published into `AppState.workspaces` when
/// [`WorkspaceTracker::commit_done`] runs on `ext_workspace_manager_v1::Event::Done`.
#[derive(Debug, Clone)]
pub struct WorkspaceTracker<K = ObjectId> {
    next_id: u32,
    next_order: u64,
    entries: Vec<(K, StagedWorkspace)>,
}

impl<K: PartialEq> Default for WorkspaceTracker<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: PartialEq> WorkspaceTracker<K> {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            next_order: 0,
            entries: Vec::new(),
        }
    }

    /// Registers a new workspace handle key and returns its stable client-side `id`.
    pub fn add_handle(&mut self, key: K) -> u32 {
        if let Some((_, ws)) = self.entries.iter().find(|(k, _)| k == &key) {
            return ws.id;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let insertion_order = self.next_order;
        self.next_order = self.next_order.wrapping_add(1);
        self.entries.push((
            key,
            StagedWorkspace {
                id,
                protocol_id: None,
                name: String::new(),
                coordinates: Vec::new(),
                active: false,
                urgent: false,
                hidden: false,
                removed: false,
                insertion_order,
            },
        ));
        id
    }

    pub fn set_protocol_id(&mut self, key: &K, protocol_id: String) {
        if let Some(ws) = self.find_mut(key) {
            ws.protocol_id = Some(protocol_id);
        }
    }

    pub fn protocol_id(&self, key: &K) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, ws)| ws.protocol_id.as_deref())
    }

    pub fn set_name(&mut self, key: &K, name: String) {
        if let Some(ws) = self.find_mut(key) {
            ws.name = name;
        }
    }

    pub fn set_coordinates(&mut self, key: &K, coordinates: Vec<u32>) {
        if let Some(ws) = self.find_mut(key) {
            ws.coordinates = coordinates;
        }
    }

    pub fn set_state(&mut self, key: &K, active: bool, urgent: bool, hidden: bool) {
        if let Some(ws) = self.find_mut(key) {
            ws.active = active;
            ws.urgent = urgent;
            ws.hidden = hidden;
        }
    }

    /// Marks a workspace handle as removed (deferred from the published snapshot until `Done`).
    pub fn mark_removed(&mut self, key: &K) -> Option<u32> {
        let ws = self.find_mut(key)?;
        ws.removed = true;
        Some(ws.id)
    }

    /// Clears all staged entries (used on manager `Finished`).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Produces the sorted, visible workspace snapshot without modifying staged entries.
    pub fn snapshot(&self) -> Vec<WorkspaceInfo> {
        let mut visible: Vec<&StagedWorkspace> = self
            .entries
            .iter()
            .map(|(_, ws)| ws)
            .filter(|ws| !ws.hidden && !ws.removed)
            .collect();
        visible.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
        visible
            .into_iter()
            .map(|ws| WorkspaceInfo {
                id: ws.id,
                name: ws.name.clone(),
                active: ws.active,
                urgent: ws.urgent,
                hidden: false,
                coordinates: ws.coordinates.clone(),
            })
            .collect()
    }

    /// Atomically publishes staged updates into `target` and prunes removed handles.
    ///
    /// Returns `true` if `target` changed (caller should mark `AppState.bar_dirty = true`).
    pub fn commit_done(&mut self, target: &mut Vec<WorkspaceInfo>) -> bool {
        let next = self.snapshot();
        self.entries.retain(|(_, ws)| !ws.removed);
        if *target != next {
            *target = next;
            true
        } else {
            false
        }
    }

    fn find_mut(&mut self, key: &K) -> Option<&mut StagedWorkspace> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, ws)| ws)
    }
}

/// Live Wayland proxy container for optional `ext_workspace_v1` integration.
pub struct WorkspacesState {
    manager: Option<ExtWorkspaceManagerV1>,
    handles: HashMap<u32, ExtWorkspaceHandleV1>,
    tracker: WorkspaceTracker<ObjectId>,
}

impl WorkspacesState {
    /// Optionally binds `ext_workspace_manager_v1` (v1). Returns a no-op state if absent.
    pub fn bind(globals: &GlobalList, qh: &QueueHandle<WaylandState>) -> Self {
        let manager: Option<ExtWorkspaceManagerV1> = globals.bind(qh, 1..=1, ()).ok();
        if manager.is_none() {
            log::debug!("ext_workspace_manager_v1 not advertised; workspaces disabled");
        }
        Self {
            manager,
            handles: HashMap::new(),
            tracker: WorkspaceTracker::new(),
        }
    }

    pub fn handle_manager_event(
        &mut self,
        event: ext_workspace_manager_v1::Event,
        app: &mut AppState,
    ) {
        match event {
            ext_workspace_manager_v1::Event::WorkspaceGroup { .. } => {}
            ext_workspace_manager_v1::Event::Workspace { workspace } => {
                let id = self.tracker.add_handle(workspace.id());
                self.handles.insert(id, workspace);
            }
            ext_workspace_manager_v1::Event::Done => {
                if self.tracker.commit_done(&mut app.workspaces) {
                    app.bar_dirty = true;
                }
            }
            ext_workspace_manager_v1::Event::Finished => {
                self.manager = None;
                for (_, handle) in self.handles.drain() {
                    handle.destroy();
                }
                self.tracker.clear();
                if self.tracker.commit_done(&mut app.workspaces) {
                    app.bar_dirty = true;
                }
            }
            _ => {}
        }
    }

    pub fn handle_group_event(
        &mut self,
        proxy: &ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
    ) {
        if matches!(event, ext_workspace_group_handle_v1::Event::Removed) {
            proxy.destroy();
        }
    }

    pub fn handle_workspace_event(
        &mut self,
        proxy: &ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
    ) {
        let key = proxy.id();
        match event {
            ext_workspace_handle_v1::Event::Id { id } => {
                self.tracker.set_protocol_id(&key, id);
            }
            ext_workspace_handle_v1::Event::Name { name } => {
                self.tracker.set_name(&key, name);
            }
            ext_workspace_handle_v1::Event::Coordinates { coordinates } => {
                self.tracker
                    .set_coordinates(&key, parse_coordinates(&coordinates));
            }
            ext_workspace_handle_v1::Event::State { state } => {
                let (active, urgent, hidden) = decode_workspace_state(state);
                self.tracker.set_state(&key, active, urgent, hidden);
            }
            ext_workspace_handle_v1::Event::Removed => {
                if let Some(id) = self.tracker.mark_removed(&key) {
                    self.handles.remove(&id);
                }
                proxy.destroy();
            }
            ext_workspace_handle_v1::Event::Capabilities { .. } => {}
            _ => {}
        }
    }

    /// Requests activation of workspace `id` followed immediately by `manager.commit()`.
    pub fn activate_workspace(&self, id: u32) {
        let (Some(manager), Some(handle)) = (self.manager.as_ref(), self.handles.get(&id)) else {
            return;
        };
        handle.activate();
        manager.commit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_does_not_publish_until_commit_done_and_reports_diff() {
        let mut tracker = WorkspaceTracker::new();
        let mut published = Vec::new();

        let id1 = tracker.add_handle(10);
        tracker.set_protocol_id(&10, "ws-alpha".into());
        tracker.set_name(&10, "1".into());
        tracker.set_state(&10, true, false, false);
        assert_eq!(tracker.protocol_id(&10), Some("ws-alpha"));
        assert!(published.is_empty());

        assert!(tracker.commit_done(&mut published));
        assert_eq!(
            published,
            vec![WorkspaceInfo {
                id: id1,
                name: "1".into(),
                active: true,
                urgent: false,
                hidden: false,
                coordinates: vec![],
            }]
        );

        // Redundant commit with identical state reports no change.
        assert!(!tracker.commit_done(&mut published));

        // Mutating staged fields does not leak into published snapshot before Done.
        tracker.set_name(&10, "renamed".into());
        tracker.set_state(&10, false, true, false);
        assert_eq!(published[0].name, "1");
        assert!(published[0].active);
        assert!(!published[0].urgent);

        assert!(tracker.commit_done(&mut published));
        assert_eq!(published[0].name, "renamed");
        assert!(!published[0].active);
        assert!(published[0].urgent);
    }

    #[test]
    fn sorts_by_coordinates_then_numeric_name_then_insertion_order() {
        let mut tracker = WorkspaceTracker::new();
        let mut published = Vec::new();

        let id_misc_a = tracker.add_handle("misc-a");
        tracker.set_name(&"misc-a", "web".into());

        let id_num_10 = tracker.add_handle("num-10");
        tracker.set_name(&"num-10", "10".into());

        let id_num_2 = tracker.add_handle("num-2");
        tracker.set_name(&"num-2", "2".into());

        let id_coord_1 = tracker.add_handle("coord-1");
        tracker.set_name(&"coord-1", "99".into());
        tracker.set_coordinates(&"coord-1", vec![1, 0]);

        let id_coord_0 = tracker.add_handle("coord-0");
        tracker.set_name(&"coord-0", "terms".into());
        tracker.set_coordinates(&"coord-0", vec![0, 5]);

        let id_misc_b = tracker.add_handle("misc-b");
        tracker.set_name(&"misc-b", "chat".into());

        assert!(tracker.commit_done(&mut published));
        let ids: Vec<u32> = published.iter().map(|w| w.id).collect();
        assert_eq!(
            ids,
            vec![
                id_coord_0, id_coord_1, id_num_2, id_num_10, id_misc_a, id_misc_b
            ]
        );

        // Clearing coordinates falls back to numeric name sort.
        tracker.set_coordinates(&"coord-1", vec![]);
        assert!(tracker.commit_done(&mut published));
        let ids_after: Vec<u32> = published.iter().map(|w| w.id).collect();
        assert_eq!(
            ids_after,
            vec![
                id_coord_0, id_num_2, id_num_10, id_coord_1, id_misc_a, id_misc_b
            ]
        );
    }

    #[test]
    fn hidden_and_removed_workspaces_are_filtered_and_removed_pruned_on_done() {
        let mut tracker = WorkspaceTracker::new();
        let mut published = Vec::new();

        let id1 = tracker.add_handle(1);
        tracker.set_name(&1, "1".into());
        tracker.set_state(&1, true, false, false);

        let _id2 = tracker.add_handle(2);
        tracker.set_name(&2, "2".into());
        tracker.set_state(&2, false, true, true); // hidden

        let id3 = tracker.add_handle(3);
        tracker.set_name(&3, "3".into());

        assert!(tracker.commit_done(&mut published));
        assert_eq!(
            published.iter().map(|w| w.id).collect::<Vec<_>>(),
            vec![id1, id3]
        );

        // Unhiding makes workspace 2 appear on next Done.
        tracker.set_state(&2, false, true, false);
        assert!(tracker.commit_done(&mut published));
        assert_eq!(published.len(), 3);
        assert!(published[1].urgent);
        assert!(!published[1].hidden);

        // Removing is staged until Done.
        assert_eq!(tracker.mark_removed(&1), Some(id1));
        assert_eq!(published.len(), 3);
        assert!(tracker.commit_done(&mut published));
        assert_eq!(published.len(), 2);
        assert!(published.iter().all(|w| w.id != id1));

        // Second mark_removed confirms entry was pruned during commit_done.
        assert_eq!(tracker.mark_removed(&1), None);
    }

    #[test]
    fn decode_state_and_parse_coordinates() {
        let flags = ext_workspace_handle_v1::State::Active | ext_workspace_handle_v1::State::Urgent;
        assert_eq!(
            decode_workspace_state(WEnum::Value(flags)),
            (true, true, false)
        );
        assert_eq!(
            decode_workspace_state(WEnum::Unknown(0b101 | 0b1000_0000)),
            (true, false, true)
        );

        let mut bytes = Vec::new();
        bytes.extend_from_slice(&2u32.to_ne_bytes());
        bytes.extend_from_slice(&7u32.to_ne_bytes());
        bytes.extend_from_slice(&[0xaa, 0xbb]); // trailing partial bytes ignored
        assert_eq!(parse_coordinates(&bytes), vec![2, 7]);
        assert_eq!(parse_coordinates(&[]), Vec::<u32>::new());
    }
}
