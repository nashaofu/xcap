use std::time::Duration;

use ashpd::zbus;
use image::RgbaImage;

use crate::{XCapError, XCapResult};

use super::{
    screencopy::{self, MonitorInfo},
    window::{WaylandWindow, WindowSource, WindowState},
};

// ListV1 returns GNOME's stable sequence, PID, app ID, title, frame rectangle,
// native Wayland flag, and minimized, maximized and focused flags.
type WindowRecord = (
    u32,
    u32,
    String,
    String,
    (i32, i32, u32, u32),
    bool,
    bool,
    bool,
    bool,
);

const XCAP_PATH: &str = "/org/nashaofu/XCap";
const XCAP_INTERFACE: &str = "org.nashaofu.XCap";

pub(in crate::platform) fn windows() -> zbus::Result<Vec<(bool, WaylandWindow)>> {
    pollster::block_on(async {
        let connection = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(2))
            .build()
            .await?;
        let reply = connection
            .call_method(
                Some("org.gnome.Shell"),
                XCAP_PATH,
                Some(XCAP_INTERFACE),
                "ListV1",
                &(),
            )
            .await?;
        let shell_owner = reply
            .header()
            .sender()
            .ok_or_else(|| zbus::Error::Failure("GNOME window reply has no sender".into()))?
            .as_str()
            .to_owned();
        let records: Vec<WindowRecord> = reply.body().deserialize()?;
        // ListV1 returns windows from front to back. Keep that order and
        // assign the highest index to the frontmost window.
        let ranks = (0..records.len()).rev();
        Ok(records
            .into_iter()
            .zip(ranks)
            .map(
                |(
                    (
                        id,
                        pid,
                        app_id,
                        title,
                        (x, y, width, height),
                        native,
                        minimized,
                        maximized,
                        activated,
                    ),
                    rank,
                )| {
                    let window = WaylandWindow {
                        id,
                        source: WindowSource::Gnome {
                            shell_owner: shell_owner.clone(),
                        },
                        title,
                        app_id,
                        state: Some(WindowState {
                            activated,
                            minimized,
                            maximized,
                        }),
                        monitor_id: None,
                        position: Some((x, y)),
                        size: (width > 0 && height > 0).then_some((width, height)),
                        pid: (pid > 0).then_some(pid),
                        z: i32::try_from(rank).ok(),
                    };
                    (native, window)
                },
            )
            .collect())
    })
}

pub(in crate::platform) fn capture_window(
    shell_owner: &str,
    sequence: u32,
) -> XCapResult<RgbaImage> {
    let png = pollster::block_on(async {
        let connection = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(5))
            .build()
            .await?;
        // Window sequence numbers belong to the Shell instance that listed them.
        connection
            .call_method(
                Some(shell_owner),
                XCAP_PATH,
                Some(XCAP_INTERFACE),
                "CaptureV1",
                &sequence,
            )
            .await
            .map_err(zbus::fdo::Error::from)?
            .body()
            .deserialize::<Vec<u8>>()
            .map_err(zbus::fdo::Error::from)
    })
    .map_err(|error| match error {
        zbus::fdo::Error::AccessDenied(_) => XCapError::NotSupported,
        error if missing_method(&error) => XCapError::NotSupported,
        error => XCapError::new(format!("GNOME window capture failed: {error}")),
    })?;
    Ok(image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgba8())
}

fn missing_method(error: &zbus::fdo::Error) -> bool {
    matches!(
        error,
        zbus::fdo::Error::UnknownMethod(_)
            | zbus::fdo::Error::UnknownObject(_)
            | zbus::fdo::Error::UnknownInterface(_)
    )
}

pub(in crate::platform) fn current_monitor(window: &WaylandWindow) -> XCapResult<MonitorInfo> {
    let position = window.position.ok_or(XCapError::NotSupported)?;
    let size = window.size.ok_or(XCapError::NotSupported)?;
    monitor_with_largest_overlap(position, size, screencopy::monitors()?)
        .ok_or(XCapError::NotSupported)
}

fn monitor_with_largest_overlap(
    (x, y): (i32, i32),
    (width, height): (u32, u32),
    monitors: Vec<MonitorInfo>,
) -> Option<MonitorInfo> {
    let (left, top) = (i64::from(x), i64::from(y));
    let (right, bottom) = (left + i64::from(width), top + i64::from(height));
    let mut best_area = 0;
    let mut best_monitor = None;
    for monitor in monitors {
        let (mx, my) = (i64::from(monitor.x), i64::from(monitor.y));
        let overlap_width = (right.min(mx + i64::from(monitor.width)) - left.max(mx)).max(0);
        let overlap_height = (bottom.min(my + i64::from(monitor.height)) - top.max(my)).max(0);
        let area = overlap_width as u64 * overlap_height as u64;
        if area > best_area {
            best_area = area;
            best_monitor = Some(monitor);
        } else if area == best_area {
            best_monitor = None;
        }
    }
    best_monitor
}

#[test]
fn resolves_a_window_to_the_unique_monitor_with_the_largest_overlap() {
    let left = MonitorInfo {
        id: 1,
        name: "DP-1".into(),
        x: -1920,
        y: 0,
        width: 1920,
        height: 1080,
        pixel_height: 1080,
        scale: 1.0,
        rotation: 0.0,
        frequency: 60.0,
    };
    let right = MonitorInfo {
        id: 2,
        name: "DP-2".into(),
        x: 0,
        scale: 1.5,
        pixel_height: 1620,
        ..left.clone()
    };
    let monitors = vec![left, right];
    assert_eq!(
        monitor_with_largest_overlap((-50, 100), (250, 100), monitors.clone())
            .unwrap()
            .id,
        2
    );
    assert!(monitor_with_largest_overlap((-50, 100), (100, 100), monitors.clone()).is_none());
    assert!(monitor_with_largest_overlap((50, -200), (100, 100), monitors).is_none());
}
