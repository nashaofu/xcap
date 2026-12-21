use std::{sync::Mutex, time::Duration};

use image::RgbaImage;

use crate::{XCapError, XCapResult, platform::impl_monitor::ImplMonitor};

use super::{global_region, screencopy, video_recorder::WaylandVideoRecorder};

static SCREENSHOT_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn wayland_capture(
    monitor: &ImplMonitor,
    region: Option<[u32; 4]>,
) -> XCapResult<RgbaImage> {
    match screencopy::capture(monitor, region) {
        Ok(image) => return Ok(image),
        Err(error @ XCapError::InvalidCaptureRegion(_)) => return Err(error),
        Err(error) => log::debug!("Wayland screencopy failed: {error}"),
    }

    // Serialize fallback captures so concurrent requests do not open multiple pickers.
    let _lock = SCREENSHOT_LOCK.lock()?;
    let bounds = monitor.current_wayland_bounds()?;
    let [_, _, width, height] = bounds;
    let [x, y, w, h] = global_region([0, 0, width, height], region)?;

    let (recorder, receiver) = WaylandVideoRecorder::new(monitor.clone())?;
    recorder.start()?;
    let frame = receiver
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| XCapError::new(format!("Wayland screenshot frame: {error}")))?;
    drop(receiver);
    drop(recorder);

    if monitor.current_wayland_bounds()? != bounds {
        return Err(XCapError::WaylandError(
            "Monitor layout changed during screenshot".into(),
        ));
    }

    let image = RgbaImage::from_raw(frame.width, frame.height, frame.raw)
        .ok_or_else(|| XCapError::new("Invalid Wayland screenshot frame"))?;
    if region.is_none() {
        return Ok(image);
    }

    // Scale both edges independently so adjacent regions share a pixel boundary.
    let edge = |value: i32, logical: i32, pixels: u32| {
        ((u64::from(value as u32) * u64::from(pixels) + logical as u64 / 2) / logical as u64) as u32
    };
    let left = edge(x, width, image.width());
    let top = edge(y, height, image.height());
    let right = edge(x + w, width, image.width());
    let bottom = edge(y + h, height, image.height());
    if left == right || top == bottom {
        return Err(XCapError::InvalidCaptureRegion(
            "Region rounds to zero pixels".into(),
        ));
    }
    Ok(image::imageops::crop_imm(&image, left, top, right - left, bottom - top).to_image())
}

#[test]
fn screnshot_multithreaded() {
    fn make_screenshots() {
        let monitors = crate::monitor::Monitor::all().unwrap();
        for monitor in monitors {
            monitor.capture_image().unwrap();
        }
    }
    // Try making screenshots in paralel. If this times out, then this means that there is a threading issue.
    const PARALELISM: usize = 10;
    let handles: Vec<_> = (0..PARALELISM)
        .map(|_| {
            std::thread::spawn(|| {
                make_screenshots();
            })
        })
        .collect();
    make_screenshots();
    handles
        .into_iter()
        .for_each(|handle| handle.join().unwrap());
}
