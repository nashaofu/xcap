use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicU64, Ordering},
};

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, backend::ObjectId, delegate_noop,
    event_created_child, protocol::wl_registry::WlRegistry,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as ext_handle, ext_foreign_toplevel_list_v1 as ext_list,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as wlr_handle, zwlr_foreign_toplevel_manager_v1 as wlr_manager,
};

use crate::{XCapError, XCapResult};

use super::{
    cosmic::metadata::{
        xcap_cosmic_window_metadata_manager_v1::XcapCosmicWindowMetadataManagerV1,
        xcap_cosmic_window_metadata_snapshot_v1 as metadata_snapshot,
    },
    cosmic::toplevel::{
        zcosmic_toplevel_handle_v1 as cosmic_handle, zcosmic_toplevel_info_v1 as cosmic_info,
    },
    cosmic::toplevel_metadata::{
        zcosmic_toplevel_metadata_manager_v1::{Property, ZcosmicToplevelMetadataManagerV1},
        zcosmic_toplevel_metadata_snapshot_v1 as toplevel_metadata,
    },
    screencopy::{Output, State},
};

#[derive(Clone, Debug)]
pub(crate) struct WaylandWindow {
    pub id: u32,
    pub title: String,
    pub app_id: String,
    pub state: Option<WindowState>,
    pub monitor_id: Option<u32>,
    pub position: Option<(i32, i32)>,
    pub size: Option<(u32, u32)>,
    pub pid: Option<u32>,
    pub z: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowState {
    pub activated: bool,
    pub minimized: bool,
    pub maximized: bool,
}

impl WindowState {
    fn from_flags(bytes: &[u8], [activated, minimized, maximized]: [u32; 3]) -> Self {
        let mut state = Self {
            activated: false,
            minimized: false,
            maximized: false,
        };
        for &entry in bytes.as_chunks::<4>().0 {
            let flag = u32::from_ne_bytes(entry);
            state.activated |= flag == activated;
            state.minimized |= flag == minimized;
            state.maximized |= flag == maximized;
        }
        state
    }
}

struct WindowEntry {
    pending: WaylandWindow,
    committed: Option<WaylandWindow>,
    outputs: HashSet<ObjectId>,
    cosmic: Option<cosmic_handle::ZcosmicToplevelHandleV1>,
    geometry: HashMap<ObjectId, [i32; 4]>,
    identifier: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum ToplevelList {
    Standard(u32),
    Wlroots(u32),
}

fn shared_window_size<'a>(
    mut geometries: impl Iterator<Item = Option<&'a [i32; 4]>>,
) -> Option<(u32, u32)> {
    let &[_, _, width, height] = geometries.next()??;
    (width > 0
        && height > 0
        && geometries
            .all(|geometry| geometry.is_some_and(|&[_, _, w, h]| (w, h) == (width, height))))
    .then_some((width as u32, height as u32))
}

impl WindowEntry {
    fn commit(&mut self, outputs: &[Output]) {
        let mut window = self.pending.clone();
        // COSMIC reports the toplevel's size and output-relative position separately for each output.
        window.size = shared_window_size(self.outputs.iter().map(|id| self.geometry.get(id)));
        if self.outputs.len() == 1 {
            let id = self.outputs.iter().next().unwrap();
            window.monitor_id = outputs.iter().find_map(|output| output.id_for_proxy(id));
            if let Some(&[x, y, ..]) = self.geometry.get(id)
                && window.size.is_some()
            {
                window.position = Some((x, y));
            }
        }
        self.committed = Some(window);
    }
}

#[derive(Default)]
pub(super) struct WindowList {
    ext_global: Option<u32>,
    wlr_global: Option<u32>,
    cosmic_global: Option<(u32, u32)>,
    cosmic_info: Option<cosmic_info::ZcosmicToplevelInfoV1>,
    metadata_global: Option<(u32, u32)>,
    metadata_manager: Option<XcapCosmicWindowMetadataManagerV1>,
    toplevel_metadata_global: Option<u32>,
    toplevel_metadata_manager: Option<ZcosmicToplevelMetadataManagerV1>,
    metadata_snapshot: Option<ObjectId>,
    metadata: HashMap<String, (u32, i32)>,
    stacking_order: HashMap<String, HashMap<u32, i32>>,
    pub(super) cosmic_requests_pending: bool,
    active: bool,
    entries: HashMap<ObjectId, WindowEntry>,
    exhausted: bool,
}

// A new handle may reuse a Wayland object ID after a close or reconnect.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl WindowList {
    pub(super) fn global(&mut self, interface: &str, name: u32, version: u32) {
        match interface {
            "ext_foreign_toplevel_list_v1" => self.ext_global = Some(name),
            "zwlr_foreign_toplevel_manager_v1" => self.wlr_global = Some(name),
            "zcosmic_toplevel_info_v1" if version >= 2 => {
                self.cosmic_global = Some((name, version.min(3)));
            }
            "xcap_cosmic_window_metadata_manager_v1" => {
                self.metadata_global = Some((name, version.min(2)));
            }
            "zcosmic_toplevel_metadata_manager_v1" => {
                self.toplevel_metadata_global = Some(name);
            }
            _ => {}
        }
    }

    pub(super) fn remove_global(&mut self, name: u32) {
        if self.ext_global == Some(name) {
            self.ext_global = None;
        }
        if self.wlr_global == Some(name) {
            self.wlr_global = None;
        }
        if self.cosmic_global.is_some_and(|(global, _)| global == name) {
            self.cosmic_global = None;
        }
        if self
            .metadata_global
            .is_some_and(|(global, _)| global == name)
        {
            self.metadata_global = None;
            self.metadata_manager = None;
            if self.toplevel_metadata_manager.is_none() {
                self.metadata_snapshot = None;
                self.metadata.clear();
            }
        }
        if self.toplevel_metadata_global == Some(name) {
            self.toplevel_metadata_global = None;
            if let Some(manager) = self.toplevel_metadata_manager.take() {
                manager.destroy();
            }
            self.metadata_snapshot = None;
            self.metadata.clear();
            self.stacking_order.clear();
        }
    }

    fn preferred_list(&self, standard_capture: bool) -> Option<ToplevelList> {
        if let Some(name) = self.ext_global
            && (standard_capture || self.wlr_global.is_none())
        {
            return Some(ToplevelList::Standard(name));
        }
        self.wlr_global.map(ToplevelList::Wlroots)
    }

    // Return true when a new subscription needs a second round trip.
    pub(super) fn subscribe(
        &mut self,
        registry: &WlRegistry,
        queue: &QueueHandle<State>,
        standard_capture: bool,
    ) -> bool {
        if self.active {
            return false;
        }
        match self.preferred_list(standard_capture) {
            Some(ToplevelList::Standard(name)) => {
                if let Some(global) = self.toplevel_metadata_global {
                    self.toplevel_metadata_manager = Some(registry.bind(global, 1, queue, ()));
                }
                if let Some((global, version)) = self.metadata_global {
                    self.metadata_manager = Some(registry.bind(global, version, queue, ()));
                }
                if self.cosmic_info.is_none()
                    && let Some((name, version)) = self.cosmic_global
                {
                    self.cosmic_info = Some(registry.bind(name, version, queue, ()));
                }
                registry.bind::<ext_list::ExtForeignToplevelListV1, _, _>(name, 1, queue, ());
            }
            Some(ToplevelList::Wlroots(name)) => {
                registry.bind::<wlr_manager::ZwlrForeignToplevelManagerV1, _, _>(
                    name,
                    1,
                    queue,
                    (),
                );
            }
            None => return false,
        }
        self.active = true;
        true
    }

    fn open(&mut self, object: ObjectId) {
        let Ok(id) = u32::try_from(NEXT_ID.fetch_add(1, Ordering::Relaxed)) else {
            self.exhausted = true;
            return;
        };
        self.entries.insert(
            object,
            WindowEntry {
                pending: WaylandWindow {
                    id,
                    title: String::new(),
                    app_id: String::new(),
                    state: None,
                    monitor_id: None,
                    position: None,
                    size: None,
                    pid: None,
                    z: None,
                },
                committed: None,
                outputs: HashSet::new(),
                cosmic: None,
                geometry: HashMap::new(),
                identifier: None,
            },
        );
    }

    pub(super) fn uses_cosmic(&self) -> bool {
        self.cosmic_info.is_some()
    }

    pub(super) fn capture_handle(
        &self,
        id: u32,
        connection: &Connection,
    ) -> XCapResult<ext_handle::ExtForeignToplevelHandleV1> {
        let (object, _) = self
            .entries
            .iter()
            .find(|(_, entry)| entry.pending.id == id)
            .ok_or_else(|| XCapError::WaylandError("Window is no longer available".into()))?;
        let handle = ext_handle::ExtForeignToplevelHandleV1::from_id(connection, object.clone())
            .map_err(|_| XCapError::NotSupported)?;
        if !handle.is_alive() {
            return Err(XCapError::WaylandError(
                "Window is no longer available".into(),
            ));
        }
        Ok(handle)
    }

    pub(super) fn request_metadata(&mut self, queue: &QueueHandle<State>) -> bool {
        self.metadata.clear();
        self.stacking_order.clear();
        self.metadata_snapshot = if let Some(manager) = &self.toplevel_metadata_manager {
            Some(
                manager
                    .get_snapshot(Property::ProcessId | Property::StackingOrder, queue, ())
                    .id(),
            )
        } else {
            self.metadata_manager
                .as_ref()
                .map(|manager| manager.get_snapshot(queue, ()).id())
        };
        self.metadata_snapshot.is_some()
    }

    pub(super) fn cosmic_initialized(&self) -> bool {
        self.entries.values().all(|entry| {
            entry.cosmic.is_none()
                || entry
                    .committed
                    .as_ref()
                    .is_some_and(|window| window.state.is_some())
        })
    }

    pub(super) fn snapshot(&self, outputs: &[Output]) -> XCapResult<Vec<WaylandWindow>> {
        if self.exhausted {
            return Err(XCapError::new("Wayland window IDs exhausted"));
        }
        if !self.active {
            return Err(XCapError::NotSupported);
        }
        let mut windows: Vec<_> = self
            .entries
            .values()
            .filter_map(|entry| {
                let mut window = entry.committed.clone()?;
                if let Some(id) = &entry.identifier {
                    if let Some(&(pid, z)) = self.metadata.get(id) {
                        window.pid = (pid != 0).then_some(pid);
                        window.z = (z >= 0).then_some(z);
                    }
                    if let Some(rank) = window
                        .monitor_id
                        .and_then(|monitor| self.stacking_order.get(id)?.get(&monitor))
                    {
                        window.z = Some(*rank);
                    }
                }
                Some(window)
            })
            .map(|mut window| {
                if let Some((x, y)) = window.position {
                    window.position = outputs.iter().find_map(|output| {
                        let (left, top) = output.logical_origin(window.monitor_id?)?;
                        Some((left.checked_add(x)?, top.checked_add(y)?))
                    });
                }
                window
            })
            .collect();
        windows.sort_unstable_by_key(|window| (Reverse(window.z), window.id));
        Ok(windows)
    }
}

impl Dispatch<ext_list::ExtForeignToplevelListV1, ()> for State {
    event_created_child!(State, ext_list::ExtForeignToplevelListV1, [
        ext_list::EVT_TOPLEVEL_OPCODE => (ext_handle::ExtForeignToplevelHandleV1, ())
    ]);

    fn event(
        state: &mut Self,
        list: &ext_list::ExtForeignToplevelListV1,
        event: ext_list::Event,
        _: &(),
        connection: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            ext_list::Event::Toplevel { toplevel } => {
                let id = toplevel.id();
                state.windows.open(id.clone());
                if let Some(info) = &state.windows.cosmic_info
                    && let Some(entry) = state.windows.entries.get_mut(&id)
                {
                    entry.cosmic = Some(info.get_cosmic_toplevel(&toplevel, queue, id));
                    state.windows.cosmic_requests_pending = true;
                }
            }
            ext_list::Event::Finished => {
                list.destroy();
                state.windows.active = false;
                state.windows.ext_global = None;
                for (id, entry) in state.windows.entries.drain() {
                    if let Some(handle) = entry.cosmic {
                        handle.destroy();
                    }
                    if let Ok(handle) =
                        ext_handle::ExtForeignToplevelHandleV1::from_id(connection, id)
                    {
                        handle.destroy();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wlr_manager::ZwlrForeignToplevelManagerV1, ()> for State {
    event_created_child!(State, wlr_manager::ZwlrForeignToplevelManagerV1, [
        wlr_manager::EVT_TOPLEVEL_OPCODE => (wlr_handle::ZwlrForeignToplevelHandleV1, ())
    ]);

    fn event(
        state: &mut Self,
        _: &wlr_manager::ZwlrForeignToplevelManagerV1,
        event: wlr_manager::Event,
        _: &(),
        connection: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wlr_manager::Event::Toplevel { toplevel } => state.windows.open(toplevel.id()),
            wlr_manager::Event::Finished => {
                state.windows.active = false;
                state.windows.wlr_global = None;
                for (id, _) in state.windows.entries.drain() {
                    if let Ok(handle) =
                        wlr_handle::ZwlrForeignToplevelHandleV1::from_id(connection, id)
                    {
                        handle.destroy();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ext_handle::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ext_handle::ExtForeignToplevelHandleV1,
        event: ext_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, ext_handle::Event::Closed) {
            if let Some(entry) = state.windows.entries.remove(&handle.id())
                && let Some(handle) = entry.cosmic
            {
                handle.destroy();
            }
            handle.destroy();
        } else if let Some(entry) = state.windows.entries.get_mut(&handle.id()) {
            match event {
                ext_handle::Event::Title { title } => entry.pending.title = title,
                ext_handle::Event::AppId { app_id } => entry.pending.app_id = app_id,
                ext_handle::Event::Identifier { identifier } => entry.identifier = Some(identifier),
                ext_handle::Event::Done => entry.commit(&state.outputs),
                _ => {}
            }
        }
    }
}

delegate_noop!(State: ignore XcapCosmicWindowMetadataManagerV1);
delegate_noop!(State: ignore ZcosmicToplevelMetadataManagerV1);

impl Dispatch<toplevel_metadata::ZcosmicToplevelMetadataSnapshotV1, ()> for State {
    fn event(
        state: &mut Self,
        snapshot: &toplevel_metadata::ZcosmicToplevelMetadataSnapshotV1,
        event: toplevel_metadata::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, toplevel_metadata::Event::Done) {
            snapshot.destroy();
        }
        if state.windows.metadata_snapshot.as_ref() != Some(&snapshot.id()) {
            return;
        }
        match event {
            toplevel_metadata::Event::ProcessId { identifier, pid } => {
                state.windows.metadata.insert(identifier, (pid, -1));
            }
            toplevel_metadata::Event::StackingOrder {
                identifier,
                output,
                index,
            } => {
                if let Some(monitor) = state
                    .outputs
                    .iter()
                    .find_map(|item| item.id_for_proxy(&output.id()))
                    && let Ok(index) = i32::try_from(index)
                {
                    state
                        .windows
                        .stacking_order
                        .entry(identifier)
                        .or_default()
                        .insert(monitor, index);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<metadata_snapshot::XcapCosmicWindowMetadataSnapshotV1, ()> for State {
    fn event(
        state: &mut Self,
        snapshot: &metadata_snapshot::XcapCosmicWindowMetadataSnapshotV1,
        event: metadata_snapshot::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, metadata_snapshot::Event::Done) {
            snapshot.destroy();
        }
        if state.windows.metadata_snapshot.as_ref() == Some(&snapshot.id())
            && let metadata_snapshot::Event::Window {
                identifier,
                pid,
                stack_index,
            } = event
        {
            state.windows.metadata.insert(
                identifier,
                (
                    pid,
                    if snapshot.version() >= 2 {
                        stack_index
                    } else {
                        -1
                    },
                ),
            );
        }
    }
}

impl Dispatch<wlr_handle::ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &wlr_handle::ZwlrForeignToplevelHandleV1,
        event: wlr_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wlr_handle::Event::Closed) {
            state.windows.entries.remove(&handle.id());
            handle.destroy();
        } else if let Some(entry) = state.windows.entries.get_mut(&handle.id()) {
            match event {
                wlr_handle::Event::Title { title } => entry.pending.title = title,
                wlr_handle::Event::AppId { app_id } => entry.pending.app_id = app_id,
                wlr_handle::Event::State { state } => {
                    entry.pending.state = Some(WindowState::from_flags(
                        &state,
                        [
                            wlr_handle::State::Activated as u32,
                            wlr_handle::State::Minimized as u32,
                            wlr_handle::State::Maximized as u32,
                        ],
                    ))
                }
                wlr_handle::Event::OutputEnter { output } => {
                    entry.outputs.insert(output.id());
                }
                wlr_handle::Event::OutputLeave { output } => {
                    entry.outputs.remove(&output.id());
                }
                wlr_handle::Event::Done => entry.commit(&state.outputs),
                _ => {}
            }
        }
    }
}

impl Dispatch<cosmic_info::ZcosmicToplevelInfoV1, ()> for State {
    event_created_child!(State, cosmic_info::ZcosmicToplevelInfoV1, [
        cosmic_info::EVT_TOPLEVEL_OPCODE => (cosmic_handle::ZcosmicToplevelHandleV1, ObjectId::null())
    ]);

    fn event(
        _: &mut Self,
        _: &cosmic_info::ZcosmicToplevelInfoV1,
        _: cosmic_info::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // ext_foreign_toplevel_handle_v1.done commits each window's changes.
    }
}

impl Dispatch<cosmic_handle::ZcosmicToplevelHandleV1, ObjectId> for State {
    fn event(
        state: &mut Self,
        _: &cosmic_handle::ZcosmicToplevelHandleV1,
        event: cosmic_handle::Event,
        id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(entry) = state.windows.entries.get_mut(id) else {
            return;
        };
        match event {
            cosmic_handle::Event::State { state } => {
                entry.pending.state = Some(WindowState::from_flags(
                    &state,
                    [
                        cosmic_handle::State::Activated as u32,
                        cosmic_handle::State::Minimized as u32,
                        cosmic_handle::State::Maximized as u32,
                    ],
                ));
            }
            cosmic_handle::Event::OutputEnter { output } => {
                entry.outputs.insert(output.id());
            }
            cosmic_handle::Event::OutputLeave { output } => {
                entry.outputs.remove(&output.id());
                entry.geometry.remove(&output.id());
            }
            cosmic_handle::Event::Geometry {
                output,
                x,
                y,
                width,
                height,
            } => {
                entry.geometry.insert(output.id(), [x, y, width, height]);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_standard_list_when_standard_window_capture_is_available() {
        let mut list = WindowList {
            ext_global: Some(1),
            wlr_global: Some(2),
            ..Default::default()
        };
        assert_eq!(list.preferred_list(true), Some(ToplevelList::Standard(1)));
        assert_eq!(list.preferred_list(false), Some(ToplevelList::Wlroots(2)));
        list.remove_global(1);
        assert_eq!(list.preferred_list(true), Some(ToplevelList::Wlroots(2)));
        list.remove_global(2);
        assert_eq!(list.preferred_list(false), None);
        list.global("ext_foreign_toplevel_list_v1", 3, 1);
        assert_eq!(list.preferred_list(false), Some(ToplevelList::Standard(3)));
    }

    #[test]
    fn snapshots_distinguish_unsupported_empty_and_closed() {
        let mut list = WindowList::default();
        assert!(matches!(list.snapshot(&[]), Err(XCapError::NotSupported)));
        list.active = true;
        assert!(list.snapshot(&[]).unwrap().is_empty());

        let object = ObjectId::null();
        list.open(object.clone());
        assert!(list.snapshot(&[]).unwrap().is_empty());

        let entry = list.entries.get_mut(&object).unwrap();
        entry.pending.title = "First".into();
        entry.committed = Some(entry.pending.clone());
        entry.pending.title = "Updated".into();
        let first = list.snapshot(&[]).unwrap().pop().unwrap();
        assert_eq!(first.title, "First");

        let entry = list.entries.get_mut(&object).unwrap();
        entry.committed = Some(entry.pending.clone());
        let updated = list.snapshot(&[]).unwrap().pop().unwrap();
        assert_eq!(updated.id, first.id);
        assert_eq!(updated.title, "Updated");

        list.entries.remove(&object);
        assert!(list.snapshot(&[]).unwrap().is_empty());
        list.open(object.clone());
        assert_ne!(list.entries[&object].pending.id, first.id);
    }

    #[test]
    fn wlr_state_decodes_known_flags_and_ignores_unknown_flags() {
        let bytes: Vec<_> = [
            wlr_handle::State::Activated as u32,
            wlr_handle::State::Minimized as u32,
            u32::MAX,
        ]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect();
        assert_eq!(
            WindowState::from_flags(
                &bytes,
                [
                    wlr_handle::State::Activated as u32,
                    wlr_handle::State::Minimized as u32,
                    wlr_handle::State::Maximized as u32
                ]
            ),
            WindowState {
                activated: true,
                minimized: true,
                maximized: false
            }
        );
    }

    #[test]
    fn metadata_is_matched_to_the_foreign_toplevel_identifier() {
        let mut list = WindowList {
            active: true,
            ..Default::default()
        };
        let object = ObjectId::null();
        list.open(object.clone());
        let entry = list.entries.get_mut(&object).unwrap();
        entry.pending.title = "Example".into();
        entry.identifier = Some("window-one".into());
        entry.commit(&[]);
        list.metadata.insert("other-window".into(), (650, 0));
        let window = list.snapshot(&[]).unwrap().pop().unwrap();
        assert_eq!((window.pid, window.z), (None, None));

        list.metadata.insert("window-one".into(), (819, 1));
        let window = list.snapshot(&[]).unwrap().pop().unwrap();
        assert_eq!((window.pid, window.z), (Some(819), Some(1)));
    }

    #[test]
    fn uses_shared_size_when_all_outputs_report_matching_dimensions() {
        let left = [100, 20, 640, 480];
        let right = [-220, 20, 640, 480];
        let different_size = [-220, 20, 320, 480];
        let invalid = [100, 20, 0, 480];
        assert_eq!(
            shared_window_size([Some(&left), Some(&right)].into_iter()),
            Some((640, 480))
        );
        assert_eq!(
            shared_window_size([Some(&left), Some(&different_size)].into_iter()),
            None
        );
        assert_eq!(shared_window_size([Some(&left), None].into_iter()), None);
        assert_eq!(shared_window_size([Some(&invalid)].into_iter()), None);
    }

    #[test]
    fn window_geometry_is_committed_and_cleared_when_output_is_left() {
        let mut list = WindowList::default();
        list.open(ObjectId::null());
        let entry = list.entries.get_mut(&ObjectId::null()).unwrap();
        let output = ObjectId::null();
        entry.outputs.insert(output.clone());
        entry.geometry.insert(output.clone(), [-20, 10, 640, 480]);
        entry.commit(&[]);

        let window = entry.committed.as_ref().unwrap();
        assert_eq!(window.position, Some((-20, 10)));
        assert_eq!(window.size, Some((640, 480)));

        entry.outputs.remove(&output);
        assert_eq!(entry.committed.as_ref().unwrap().size, Some((640, 480)));
        entry.commit(&[]);
        let window = entry.committed.as_ref().unwrap();
        assert_eq!(window.position, None);
        assert_eq!(window.size, None);
    }
}
