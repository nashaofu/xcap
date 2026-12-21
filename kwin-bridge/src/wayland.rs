use std::{
    collections::HashMap,
    io::ErrorKind,
    time::{Duration, Instant},
};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::Serialize;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    backend::WaylandError,
    protocol::{wl_callback, wl_output, wl_registry},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_plasma::plasma_window_management::client::{
    org_kde_plasma_stacking_order as stacking, org_kde_plasma_window as window,
    org_kde_plasma_window_management as management,
};

type SnapshotError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default, Serialize)]
struct Window {
    title: String,
    app: String,
    pid: i32,
    output: Option<String>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    z: Option<i32>,
    active: bool,
    minimized: bool,
    maximized: bool,
}

#[derive(Serialize)]
struct WindowRecord {
    handle: String,
    #[serde(flatten)]
    window: Window,
}

#[derive(Default)]
struct Output {
    proxy: Option<wl_output::WlOutput>,
    name: Option<String>,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
}

impl Output {
    fn overlap(&self, window: &Window) -> Option<i64> {
        let (x, y) = self.position?;
        let (width, height) = self.size?;
        let (x, y) = (i64::from(x), i64::from(y));
        let (wx, wy) = (i64::from(window.x), i64::from(window.y));
        let right = (x + i64::from(width)).min(wx + i64::from(window.width));
        let bottom = (y + i64::from(height)).min(wy + i64::from(window.height));
        let width = right - x.max(wx);
        let height = bottom - y.max(wy);
        (width > 0 && height > 0).then(|| width * height)
    }
}

#[derive(Default)]
struct State {
    manager: Option<management::OrgKdePlasmaWindowManagement>,
    output_manager: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    outputs: HashMap<u32, Output>,
    windows: HashMap<String, (Window, bool)>,
    stacking: Vec<String>,
    synced: bool,
}

pub(super) fn snapshot() -> Result<String, SnapshotError> {
    let deadline = Instant::now() + Duration::from_millis(1500);
    let connection = Connection::connect_to_env()?;
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let _registry = connection.display().get_registry(&qh, ());
    let mut state = State::default();
    sync(&connection, &mut queue, &mut state, deadline)?;

    let manager = state.manager.as_ref().ok_or(
        "KWin window management is unavailable. Check the Wayland session and the bridge desktop entry",
    )?;
    if let Some(output_manager) = &state.output_manager {
        for (&name, output) in &state.outputs {
            if let Some(proxy) = &output.proxy {
                output_manager.get_xdg_output(proxy, &qh, name);
            }
        }
    }
    manager.get_stacking_order(&qh, ());
    // Sync after binding the manager to receive its window announcements,
    // then sync again for the initial state of each requested window.
    sync(&connection, &mut queue, &mut state, deadline)?;
    while state.windows.values().any(|(_, initialized)| !initialized) {
        sync(&connection, &mut queue, &mut state, deadline)?;
    }

    let ranks: HashMap<_, _> = state
        .stacking
        .iter()
        .enumerate()
        .filter_map(|(index, handle)| Some((handle.as_str(), i32::try_from(index).ok()?)))
        .collect();
    let windows: Vec<_> = state
        .windows
        .into_iter()
        .map(|(handle, (mut window, _))| {
            window.z = ranks.get(handle.as_str()).copied();
            let mut best_overlap = 0;
            let mut best_output = None;
            for output in state.outputs.values() {
                if let Some(overlap) = output.overlap(&window) {
                    if overlap > best_overlap {
                        best_overlap = overlap;
                        best_output = output.name.as_ref();
                    } else if overlap == best_overlap {
                        best_output = None;
                    }
                }
            }
            window.output = best_output.cloned();
            WindowRecord { handle, window }
        })
        .collect();
    Ok(serde_json::to_string(&windows)?)
}

fn sync(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
) -> Result<(), SnapshotError> {
    state.synced = false;
    connection.display().sync(&queue.handle(), ());
    loop {
        if Instant::now() >= deadline {
            return Err("Timed out waiting for KWin window state".into());
        }
        queue.dispatch_pending(state)?;
        if state.synced {
            return Ok(());
        }
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let events = match connection.flush() {
            Ok(()) => PollFlags::IN,
            Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {
                PollFlags::IN | PollFlags::OUT
            }
            Err(error) => return Err(error.into()),
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        let time = Timespec {
            tv_sec: remaining.as_secs() as _,
            tv_nsec: remaining.subsec_nanos() as _,
        };
        let mut fds = [PollFd::new(connection, events)];
        match poll(&mut fds, Some(&time)) {
            Ok(0) => return Err("Timed out waiting for KWin window state".into()),
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
        let ready = fds[0].revents();
        if ready.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
            return Err("Wayland connection closed".into());
        }
        if ready.contains(PollFlags::IN) {
            match read.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "org_kde_plasma_window_management" if version >= 17 => {
                    state.manager = Some(registry.bind(name, version.min(18), qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    state.output_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_output" => {
                    state.outputs.insert(
                        name,
                        Output {
                            proxy: Some(registry.bind(name, version.min(4), qh, name)),
                            ..Output::default()
                        },
                    );
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.outputs.remove(&name);
            }
            _ => {}
        }
    }
}

impl Dispatch<management::OrgKdePlasmaWindowManagement, ()> for State {
    fn event(
        state: &mut Self,
        manager: &management::OrgKdePlasmaWindowManagement,
        event: management::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let management::Event::WindowWithUuid { uuid, .. } = event {
            manager.get_window_by_uuid(uuid.clone(), qh, uuid.clone());
            state.windows.insert(uuid, (Window::default(), false));
        }
    }
}

impl Dispatch<window::OrgKdePlasmaWindow, String> for State {
    fn event(
        state: &mut Self,
        proxy: &window::OrgKdePlasmaWindow,
        event: window::Event,
        handle: &String,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let window::Event::Unmapped = event {
            state.windows.remove(handle);
            proxy.destroy();
            return;
        }
        let Some((window, initialized)) = state.windows.get_mut(handle) else {
            return;
        };
        match event {
            window::Event::TitleChanged { title } => window.title = title,
            window::Event::AppIdChanged { app_id } => window.app = app_id,
            window::Event::PidChanged { pid } => window.pid = i32::try_from(pid).unwrap_or(0),
            window::Event::Geometry {
                x,
                y,
                width,
                height,
            } => {
                (window.x, window.y, window.width, window.height) = (x, y, width, height);
            }
            window::Event::StateChanged { flags } => {
                window.active = flags & management::State::Active as u32 != 0;
                window.minimized = flags & management::State::Minimized as u32 != 0;
                window.maximized = flags & management::State::Maximized as u32 != 0;
            }
            window::Event::InitialState => *initialized = true,
            _ => {}
        }
    }
}

impl Dispatch<stacking::OrgKdePlasmaStackingOrder, ()> for State {
    fn event(
        state: &mut Self,
        _: &stacking::OrgKdePlasmaStackingOrder,
        event: stacking::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let stacking::Event::Window { uuid } = event {
            state.stacking.push(uuid);
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(output) = state.outputs.get_mut(id)
        {
            output.name = Some(name);
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(output) = state.outputs.get_mut(id) {
            match event {
                zxdg_output_v1::Event::LogicalPosition { x, y } => output.position = Some((x, y)),
                zxdg_output_v1::Event::LogicalSize { width, height } => {
                    output.size = Some((width, height));
                }
                zxdg_output_v1::Event::Name { name } => output.name = Some(name),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.synced = true;
    }
}

wayland_client::delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
