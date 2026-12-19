use image::RgbaImage;

use crate::{XCapError, XCapResult};

use super::{
    impl_monitor::{ImplMonitor, logical_axis},
    impl_window::ImplWindow,
    utils::{get_current_screen_buf, get_monitor_info_buf},
    wayland_capture::wayland_capture,
    xorg_capture::xorg_capture,
};

pub fn capture_monitor(impl_monitor: &ImplMonitor) -> XCapResult<RgbaImage> {
    if impl_monitor.use_wayland {
        wayland_capture(impl_monitor, None)
    } else {
        let monitor_info_buf = get_monitor_info_buf(impl_monitor.xorg_output()?)?;
        let screen_buf = get_current_screen_buf()?;

        xorg_capture(
            screen_buf.root(),
            monitor_info_buf.x() as i32,
            monitor_info_buf.y() as i32,
            monitor_info_buf.width() as u32,
            monitor_info_buf.height() as u32,
        )
    }
}

pub fn capture_region(
    impl_monitor: &ImplMonitor,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> XCapResult<RgbaImage> {
    if impl_monitor.use_wayland {
        wayland_capture(impl_monitor, Some([x, y, width, height]))
    } else {
        let monitor_info_buf = get_monitor_info_buf(impl_monitor.xorg_output()?)?;
        let screen_buf = get_current_screen_buf()?;

        let scale = impl_monitor.randr_scale();
        let (x, width) = physical_axis(
            x,
            width,
            monitor_info_buf.x(),
            monitor_info_buf.width(),
            scale,
        )?;
        let (y, height) = physical_axis(
            y,
            height,
            monitor_info_buf.y(),
            monitor_info_buf.height(),
            scale,
        )?;
        xorg_capture(
            screen_buf.root(),
            i32::from(monitor_info_buf.x()) + x,
            i32::from(monitor_info_buf.y()) + y,
            width,
            height,
        )
    }
}

pub fn capture_window(impl_window: &ImplWindow) -> XCapResult<RgbaImage> {
    let width = impl_window.width()?;
    let height = impl_window.height()?;

    xorg_capture(impl_window.window, 0, 0, width, height)
}

// Map shared edges identically and include any remainder at the monitor boundary.
fn physical_axis(
    start: u32,
    length: u32,
    origin: i16,
    pixels: u16,
    scale: f64,
) -> XCapResult<(i32, u32)> {
    let logical = logical_axis(origin, pixels, scale).1;
    let invalid = || XCapError::InvalidCaptureRegion("Invalid X11 region after scaling".into());
    let end = start
        .checked_add(length)
        .filter(|&v| v <= logical)
        .ok_or_else(invalid)?;
    if logical == 0 || length == 0 {
        return Err(invalid());
    }
    // Below 100% adjacent logical units can share a physical pixel. Cover
    // every intersected pixel, including a fractional first or last one.
    if logical > u32::from(pixels) {
        let pixels = u64::from(pixels);
        let logical = u64::from(logical);
        let left = u64::from(start) * pixels / logical;
        let right = (u64::from(end) * pixels).div_ceil(logical);
        return Ok((left as i32, (right - left) as u32));
    }
    // Map both endpoints against the actual extent. The logical width may
    // differ by one between adjacent monitors with identical pixel widths.
    let edge = |v: u32| {
        ((u64::from(v) * u64::from(pixels) + u64::from(logical) / 2) / u64::from(logical)) as u32
    };
    let left = edge(start);
    let right = edge(end);
    if right <= left || right > u32::from(pixels) {
        return Err(invalid());
    }
    Ok((left as i32, right - left))
}

#[test]
fn scales_shared_edges_and_full_extent() {
    assert_eq!(physical_axis(0, 1200, 0, 1920, 1.6).unwrap(), (0, 1920));
    assert_eq!(physical_axis(0, 1920, 0, 3840, 2.0).unwrap(), (0, 3840));
    assert_eq!(physical_axis(1, 2, 0, 10, 1.5).unwrap(), (2, 3));
    assert_eq!(physical_axis(3, 3, 0, 10, 1.5).unwrap(), (5, 5));
    assert!(physical_axis(3, 4, 0, 10, 1.5).is_err());
    assert!(physical_axis(u32::MAX, 2, 0, 10, 1.5).is_err());
}

#[test]
fn fractional_monitors_share_edges_and_capture_all_pixels() {
    let mut previous_end = None;
    for origin in [-1366, 0, 1366, 2732] {
        let (left, width) = logical_axis(origin, 1366, 1.5);
        if let Some(end) = previous_end {
            assert_eq!(left, end);
        }
        previous_end = Some(left + width as i32);
        assert_eq!(
            physical_axis(0, width, origin, 1366, 1.5).unwrap(),
            (0, 1366)
        );
        let (start, len) = physical_axis(width - 1, 1, origin, 1366, 1.5).unwrap();
        assert_eq!(start as u32 + len, 1366);
        assert!(physical_axis(width, 1, origin, 1366, 1.5).is_err());
    }
}

#[test]
fn sub_unity_scale_covers_every_logical_unit() {
    for scale in [0.75, 0.9375] {
        for origin in [-1920, 0, 1920] {
            let logical = logical_axis(origin, 1920, scale).1;
            for x in 0..logical {
                let (left, width) = physical_axis(x, 1, origin, 1920, scale).unwrap();
                assert!(width > 0 && left >= 0 && left as u32 + width <= 1920);
            }
            assert_eq!(
                physical_axis(0, logical, origin, 1920, scale).unwrap(),
                (0, 1920)
            );
            assert!(physical_axis(logical, 1, origin, 1920, scale).is_err());
            assert!(physical_axis(0, 0, origin, 1920, scale).is_err());
        }
    }
    assert_eq!(physical_axis(2, 1, 0, 1920, 0.75).unwrap(), (1, 2));
}

pub(super) fn global_region(bounds: [i32; 4], region: Option<[u32; 4]>) -> XCapResult<[i32; 4]> {
    let Some([x, y, w, h]) = region else {
        return Ok(bounds);
    };
    let [left, top, width, height] = bounds;
    let invalid = || {
        XCapError::InvalidCaptureRegion(format!(
            "Region ({x}, {y}, {w}, {h}) is outside monitor bounds {bounds:?}"
        ))
    };
    if w == 0
        || h == 0
        || i64::from(x) + i64::from(w) > i64::from(width)
        || i64::from(y) + i64::from(h) > i64::from(height)
    {
        return Err(invalid());
    }
    Ok([
        left.checked_add(x as i32).ok_or_else(invalid)?,
        top.checked_add(y as i32).ok_or_else(invalid)?,
        w as i32,
        h as i32,
    ])
}

#[test]
fn validates_regions_against_the_current_output_size() {
    let bounds = [-1280, 16, 1280, 720];
    assert_eq!(global_region(bounds, None).unwrap(), bounds);
    assert_eq!(
        global_region(bounds, Some([10, 20, 100, 100])).unwrap(),
        [-1270, 36, 100, 100]
    );
    assert!(global_region(bounds, Some([0, 0, 1920, 1080])).is_err());
    assert!(global_region(bounds, Some([u32::MAX, 0, 1, 1])).is_err());
}
