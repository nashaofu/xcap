use image::RgbaImage;

use crate::error::XCapResult;

use super::{
    impl_monitor::ImplMonitor,
    impl_window::ImplWindow,
    utils::{get_current_screen_buf, get_monitor_info_buf, wayland_detect},
    wayland_capture::wayland_capture,
    xorg_capture::xorg_capture,
};

pub fn capture_monitor(impl_monitor: &ImplMonitor) -> XCapResult<RgbaImage> {
    if wayland_detect() {
        wayland_capture(
            impl_monitor.x()?,
            impl_monitor.y()?,
            i32::try_from(impl_monitor.width()?).map_err(|_| {
                crate::XCapError::InvalidCaptureRegion(
                    "Monitor width exceeds supported bounds".into(),
                )
            })?,
            i32::try_from(impl_monitor.height()?).map_err(|_| {
                crate::XCapError::InvalidCaptureRegion(
                    "Monitor height exceeds supported bounds".into(),
                )
            })?,
        )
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
    if wayland_detect() {
        let global_x = (impl_monitor.x()? as i64 + i64::from(x))
            .try_into()
            .map_err(|_| crate::XCapError::InvalidCaptureRegion("X coordinate overflow".into()))?;
        let global_y = (impl_monitor.y()? as i64 + i64::from(y))
            .try_into()
            .map_err(|_| crate::XCapError::InvalidCaptureRegion("Y coordinate overflow".into()))?;
        let width = i32::try_from(width).map_err(|_| {
            crate::XCapError::InvalidCaptureRegion("Width exceeds supported bounds".into())
        })?;
        let height = i32::try_from(height).map_err(|_| {
            crate::XCapError::InvalidCaptureRegion("Height exceeds supported bounds".into())
        })?;
        wayland_capture(global_x, global_y, width, height)
    } else {
        let monitor_info_buf = get_monitor_info_buf(impl_monitor.xorg_output()?)?;
        let screen_buf = get_current_screen_buf()?;

        xorg_capture(
            screen_buf.root(),
            monitor_info_buf.x() as i32 + x as i32,
            monitor_info_buf.y() as i32 + y as i32,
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
