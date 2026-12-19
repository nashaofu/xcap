use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, backend::ObjectId, event_created_child,
    protocol::wl_registry::WlRegistry,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as ext_handle, ext_foreign_toplevel_list_v1 as ext_list,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as wlr_handle, zwlr_foreign_toplevel_manager_v1 as wlr_manager,
};

use crate::{XCapError, XCapResult};

use super::screencopy::State;

#[derive(Clone, Debug)]
pub(crate) struct WaylandWindow {
    pub id: u32,
    pub title: String,
    pub app_id: String,
    pub state: Option<WindowState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowState {
    pub activated: bool,
    pub minimized: bool,
    pub maximized: bool,
}

impl WindowState {
    fn from_wlr(bytes: &[u8]) -> Self {
        let mut state = Self {
            activated: false,
            minimized: false,
            maximized: false,
        };
        for &entry in bytes.as_chunks::<4>().0 {
            match wlr_handle::State::try_from(u32::from_ne_bytes(entry)) {
                Ok(wlr_handle::State::Activated) => state.activated = true,
                Ok(wlr_handle::State::Minimized) => state.minimized = true,
                Ok(wlr_handle::State::Maximized) => state.maximized = true,
                _ => {}
            }
        }
        state
    }
}

struct WindowEntry {
    pending: WaylandWindow,
    committed: Option<WaylandWindow>,
}

#[derive(Default)]
pub(super) struct WindowList {
    ext_global: Option<u32>,
    wlr_global: Option<u32>,
    active: bool,
    entries: HashMap<ObjectId, WindowEntry>,
    exhausted: bool,
}

// A new handle may reuse a Wayland object ID after a close or reconnect.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl WindowList {
    pub(super) fn global(&mut self, interface: &str, name: u32) {
        match interface {
            "ext_foreign_toplevel_list_v1" => self.ext_global = Some(name),
            "zwlr_foreign_toplevel_manager_v1" => self.wlr_global = Some(name),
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
    }

    // Return true when a new subscription needs a second round trip.
    pub(super) fn subscribe(&mut self, registry: &WlRegistry, queue: &QueueHandle<State>) -> bool {
        if self.active {
            return false;
        }
        if let Some(name) = self.ext_global {
            registry.bind::<ext_list::ExtForeignToplevelListV1, _, _>(name, 1, queue, ());
        } else if let Some(name) = self.wlr_global {
            registry.bind::<wlr_manager::ZwlrForeignToplevelManagerV1, _, _>(name, 1, queue, ());
        } else {
            return false;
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
                },
                committed: None,
            },
        );
    }

    pub(super) fn snapshot(&self) -> XCapResult<Vec<WaylandWindow>> {
        if self.exhausted {
            return Err(XCapError::new("Wayland window IDs exhausted"));
        }
        if !self.active {
            return Err(XCapError::NotSupported);
        }
        let mut windows: Vec<_> = self
            .entries
            .values()
            .filter_map(|entry| entry.committed.clone())
            .collect();
        windows.sort_unstable_by_key(|window| window.id);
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
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_list::Event::Toplevel { toplevel } => state.windows.open(toplevel.id()),
            ext_list::Event::Finished => {
                list.destroy();
                state.windows.active = false;
                state.windows.ext_global = None;
                for (id, _) in state.windows.entries.drain() {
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
            state.windows.entries.remove(&handle.id());
            handle.destroy();
        } else if let Some(entry) = state.windows.entries.get_mut(&handle.id()) {
            match event {
                ext_handle::Event::Title { title } => entry.pending.title = title,
                ext_handle::Event::AppId { app_id } => entry.pending.app_id = app_id,
                ext_handle::Event::Done => entry.committed = Some(entry.pending.clone()),
                _ => {}
            }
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
                    entry.pending.state = Some(WindowState::from_wlr(&state))
                }
                wlr_handle::Event::Done => entry.committed = Some(entry.pending.clone()),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_distinguish_unsupported_empty_and_closed() {
        let mut list = WindowList::default();
        assert!(matches!(list.snapshot(), Err(XCapError::NotSupported)));
        list.active = true;
        assert!(list.snapshot().unwrap().is_empty());

        let object = ObjectId::null();
        list.open(object.clone());
        assert!(list.snapshot().unwrap().is_empty());

        let entry = list.entries.get_mut(&object).unwrap();
        entry.pending.title = "First".into();
        entry.committed = Some(entry.pending.clone());
        entry.pending.title = "Updated".into();
        let first = list.snapshot().unwrap().pop().unwrap();
        assert_eq!(first.title, "First");

        let entry = list.entries.get_mut(&object).unwrap();
        entry.committed = Some(entry.pending.clone());
        let updated = list.snapshot().unwrap().pop().unwrap();
        assert_eq!(updated.id, first.id);
        assert_eq!(updated.title, "Updated");

        list.entries.remove(&object);
        assert!(list.snapshot().unwrap().is_empty());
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
            WindowState::from_wlr(&bytes),
            WindowState {
                activated: true,
                minimized: true,
                maximized: false
            }
        );
    }
}
