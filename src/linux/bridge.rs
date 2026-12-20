use std::{
    cmp::Reverse,
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};

use ashpd::zbus;
use serde::Deserialize;

use crate::{XCapError, XCapResult};

use super::wayland::window::{WaylandWindow, WindowSource, WindowState};

const SERVICE: &str = "org.nashaofu.XCap.Bridge1";
const PATH: &str = "/org/nashaofu/XCap/Bridge1";
const INTERFACE: &str = "org.nashaofu.XCap.Bridge1";
const WINDOWS: &str = "org.nashaofu.XCap.Bridge1.Windows";

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct WindowHandle {
    owner: String,
    handle: String,
}

fn bridge_error(error: zbus::Error) -> XCapError {
    match &error {
        zbus::Error::MethodError(name, _, _)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.nashaofu.XCap.Bridge1.Error.NotSupported"
            ) =>
        {
            XCapError::NotSupported
        }
        _ => XCapError::new(error),
    }
}

struct WindowIds {
    next: Option<u32>,
    entries: HashMap<WindowHandle, (u32, Weak<WindowHandle>)>,
    latest: Vec<Arc<WindowHandle>>,
}

static IDS: LazyLock<Mutex<WindowIds>> = LazyLock::new(|| Mutex::new(WindowIds::new()));

impl WindowIds {
    fn new() -> Self {
        Self {
            next: Some(u32::MAX),
            entries: HashMap::new(),
            latest: Vec::new(),
        }
    }

    fn finish_snapshot(&mut self, latest: Vec<Arc<WindowHandle>>) {
        self.latest = latest;
        self.entries
            .retain(|_, (_, handle)| handle.strong_count() > 0);
    }

    fn resolve(&mut self, handle: WindowHandle) -> XCapResult<(u32, Arc<WindowHandle>)> {
        if let Some((id, handle)) = self.entries.get(&handle)
            && let Some(handle) = handle.upgrade()
        {
            return Ok((*id, handle));
        }
        let id = self
            .next
            .ok_or_else(|| XCapError::new("Bridge window IDs exhausted"))?;
        self.next = id.checked_sub(1);
        let handle = Arc::new(handle);
        self.entries
            .insert((*handle).clone(), (id, Arc::downgrade(&handle)));
        Ok((id, handle))
    }
}

#[derive(Deserialize)]
struct WindowRecord {
    handle: String,
    title: String,
    app: String,
    pid: i32,
    output: Option<String>,
    x: i32,
    y: i32,
    z: Option<i32>,
    width: u32,
    height: u32,
    active: bool,
    minimized: bool,
    maximized: bool,
}

pub(super) fn windows() -> XCapResult<(Vec<WaylandWindow>, bool)> {
    let (owner, capabilities, payload) = pollster::block_on(async {
        let connection = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(3))
            .build()
            .await?;
        let owner: String = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetNameOwner",
                &(SERVICE,),
            )
            .await?
            .body()
            .deserialize()?;
        let capabilities: Vec<String> = connection
            .call_method(
                Some(owner.as_str()),
                PATH,
                Some(INTERFACE),
                "GetCapabilities",
                &(),
            )
            .await?
            .body()
            .deserialize()?;
        let payload = if capabilities
            .iter()
            .any(|capability| capability == "windows.list")
        {
            Some(
                connection
                    .call_method(Some(owner.as_str()), PATH, Some(WINDOWS), "List", &())
                    .await?
                    .body()
                    .deserialize::<String>()?,
            )
        } else {
            None
        };
        Ok((owner, capabilities, payload))
    })
    .map_err(bridge_error)?;
    let payload = payload.ok_or(XCapError::NotSupported)?;
    let can_capture = capabilities
        .iter()
        .any(|capability| capability == "windows.capture");
    let mut records: Vec<WindowRecord> = serde_json::from_str(&payload).map_err(XCapError::new)?;
    records.sort_by_key(|record| Reverse(record.z));
    let monitors = super::wayland::screencopy::monitors().ok();
    let mut ids = IDS.lock()?;
    let mut latest = Vec::with_capacity(records.len());
    let windows = records
        .into_iter()
        .map(|record| {
            let handle = WindowHandle {
                owner: owner.clone(),
                handle: record.handle,
            };
            let (id, handle) = ids.resolve(handle)?;
            latest.push(handle.clone());
            Ok(WaylandWindow {
                id,
                source: WindowSource::Bridge {
                    handle,
                    can_capture,
                },
                title: record.title,
                app_id: record.app,
                state: Some(WindowState {
                    activated: record.active,
                    minimized: record.minimized,
                    maximized: record.maximized,
                }),
                monitor_id: monitors.as_ref().and_then(|items| {
                    let output = record.output.as_deref().filter(|name| !name.is_empty())?;
                    items
                        .iter()
                        .find(|monitor| monitor.name == output)
                        .map(|monitor| monitor.id)
                }),
                position: Some((record.x, record.y)),
                size: (record.width > 0 && record.height > 0)
                    .then_some((record.width, record.height)),
                pid: u32::try_from(record.pid).ok().filter(|&pid| pid != 0),
                z: record.z,
            })
        })
        .collect::<XCapResult<_>>()?;
    // Keep IDs for the latest snapshot and for windows still held by callers.
    ids.finish_snapshot(latest);
    Ok((windows, can_capture))
}

pub(super) fn capture(handle: &WindowHandle) -> XCapResult<image::RgbaImage> {
    use std::{fs::File, os::unix::fs::FileExt};

    let (width, height, stride, format, fd): (u32, u32, u32, String, zbus::OwnedFd) =
        pollster::block_on(async {
            let connection = zbus::connection::Builder::session()
                .method_timeout(Duration::from_secs(12))
                .build()
                .await?;
            connection
                .call_method(
                    Some(handle.owner.as_str()),
                    PATH,
                    Some(WINDOWS),
                    "Capture",
                    &(&handle.handle,),
                )
                .await?
                .body()
                .deserialize()
        })
        .map_err(bridge_error)?;

    let length = u64::from(stride) * u64::from(height);
    if width == 0
        || height == 0
        || u64::from(width) * 4 != u64::from(stride)
        || length > 128 * 1024 * 1024
        || format != "rgba8"
    {
        return Err(XCapError::new("invalid bridge screenshot metadata"));
    }
    let file = File::from(std::os::fd::OwnedFd::from(fd));
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != length {
        return Err(XCapError::new("invalid bridge screenshot buffer"));
    }
    let mut pixels = vec![0; length as usize];
    file.read_exact_at(&mut pixels, 0)?;
    image::RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| XCapError::new("invalid bridge screenshot buffer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_ids_follow_snapshots_and_live_handles() {
        let mut ids = WindowIds::new();
        let before = WindowHandle {
            owner: ":1.1".into(),
            handle: "window".into(),
        };
        let after = WindowHandle {
            owner: ":1.2".into(),
            ..before.clone()
        };
        let (first_id, first) = ids.resolve(before.clone()).unwrap();
        ids.finish_snapshot(vec![first]);
        let (same_id, held_by_caller) = ids.resolve(before.clone()).unwrap();
        assert_eq!(same_id, first_id);

        let (new_id, new_handle) = ids.resolve(after).unwrap();
        ids.finish_snapshot(vec![new_handle]);
        assert_ne!(first_id, new_id);
        assert_eq!(ids.entries.len(), 2);

        drop(held_by_caller);
        ids.finish_snapshot(Vec::new());
        assert!(ids.entries.is_empty());
        assert_ne!(ids.resolve(before).unwrap().0, first_id);
    }
}
