use image::RgbaImage;

use crate::{FrameReceiver, XCapError, XCapResult};

use super::{
    impl_video_recorder::ImplVideoRecorder,
    wayland::{
        self,
        capture::wayland_capture,
        screencopy::{self, MonitorInfo},
    },
    xorg::{
        capture::capture_monitor,
        monitor::{XorgMonitor, logical_axis},
    },
};

#[derive(Debug, Clone)]
pub(crate) enum ImplMonitor {
    Xorg(XorgMonitor),
    Wayland(MonitorInfo),
    // XRandR provides metadata, while capture still goes through Wayland.
    XWayland(XorgMonitor),
}

impl ImplMonitor {
    pub fn all() -> XCapResult<Vec<Self>> {
        let wayland = wayland::is_session();
        if wayland && let Ok(monitors) = screencopy::monitors() {
            return Ok(monitors.into_iter().map(Self::Wayland).collect());
        }
        let wrap = if wayland { Self::XWayland } else { Self::Xorg };
        Ok(XorgMonitor::all()?.into_iter().map(wrap).collect())
    }

    pub(super) fn from_xorg_monitor(monitor: XorgMonitor) -> XCapResult<Self> {
        if !wayland::is_session() {
            return Ok(Self::Xorg(monitor));
        }
        let Ok(monitors) = screencopy::monitors() else {
            return Ok(Self::XWayland(monitor));
        };
        let name = monitor.name()?;
        monitors
            .into_iter()
            .find(|info| !name.is_empty() && info.name == name)
            .map(Self::Wayland)
            .ok_or_else(|| {
                XCapError::new(format!(
                    "Cannot match XRandR output {name} to a Wayland monitor"
                ))
            })
    }

    pub fn from_point(x: i32, y: i32) -> XCapResult<Self> {
        for monitor in Self::all()? {
            let (left, width) = monitor.horizontal_axis()?;
            let left = i64::from(left);
            if !(left..left + i64::from(width)).contains(&i64::from(x)) {
                continue;
            }
            let (top, height) = monitor.vertical_axis()?;
            let top = i64::from(top);
            if (top..top + i64::from(height)).contains(&i64::from(y)) {
                return Ok(monitor);
            }
        }
        Err(XCapError::new("Not found monitor"))
    }

    pub fn id(&self) -> XCapResult<u32> {
        Ok(match self {
            Self::Wayland(info) => info.id,
            Self::Xorg(monitor) | Self::XWayland(monitor) => monitor.id(),
        })
    }

    pub fn name(&self) -> XCapResult<String> {
        match self {
            Self::Wayland(info) => Ok(info.name.clone()),
            Self::Xorg(monitor) | Self::XWayland(monitor) => monitor.name(),
        }
    }

    pub fn friendly_name(&self) -> XCapResult<String> {
        self.name()
    }

    fn horizontal_axis(&self) -> XCapResult<(i32, u32)> {
        match self {
            Self::Wayland(info) => Ok((info.x, info.width)),
            Self::Xorg(monitor) | Self::XWayland(monitor) => {
                let info = monitor.info()?;
                Ok(logical_axis(info.x(), info.width(), self.scale()))
            }
        }
    }

    fn vertical_axis(&self) -> XCapResult<(i32, u32)> {
        match self {
            Self::Wayland(info) => Ok((info.y, info.height)),
            Self::Xorg(monitor) | Self::XWayland(monitor) => {
                let info = monitor.info()?;
                Ok(logical_axis(info.y(), info.height(), self.scale()))
            }
        }
    }

    pub fn x(&self) -> XCapResult<i32> {
        Ok(self.horizontal_axis()?.0)
    }

    pub fn y(&self) -> XCapResult<i32> {
        Ok(self.vertical_axis()?.0)
    }

    pub fn width(&self) -> XCapResult<u32> {
        Ok(self.horizontal_axis()?.1)
    }

    pub fn height(&self) -> XCapResult<u32> {
        Ok(self.vertical_axis()?.1)
    }

    pub fn rotation(&self) -> XCapResult<f32> {
        match self {
            Self::Wayland(info) => Ok(info.rotation),
            Self::Xorg(monitor) | Self::XWayland(monitor) => Ok(monitor.rotation_frequency()?.0),
        }
    }

    fn scale(&self) -> f64 {
        match self {
            Self::Xorg(_) => XorgMonitor::scale(),
            Self::XWayland(_) => 1.0,
            Self::Wayland(info) => f64::from(info.scale),
        }
    }

    pub fn scale_factor(&self) -> XCapResult<f32> {
        Ok(self.scale() as f32)
    }

    pub fn frequency(&self) -> XCapResult<f32> {
        match self {
            Self::Wayland(info) => Ok(info.frequency),
            Self::Xorg(monitor) | Self::XWayland(monitor) => Ok(monitor.rotation_frequency()?.1),
        }
    }

    pub fn is_primary(&self) -> XCapResult<bool> {
        match self {
            Self::Xorg(monitor) | Self::XWayland(monitor) => Ok(monitor.info()?.primary()),
            Self::Wayland(info) => {
                let monitors = XorgMonitor::all().map_err(|_| XCapError::NotSupported)?;
                for monitor in monitors {
                    if !info.name.is_empty() && monitor.name()? == info.name {
                        return Ok(monitor.info()?.primary());
                    }
                }
                Err(XCapError::NotSupported)
            }
        }
    }

    pub fn is_builtin(&self) -> XCapResult<bool> {
        match self {
            Self::Wayland(info) => {
                Ok(info.name.starts_with("eDP") || info.name.starts_with("LVDS"))
            }
            Self::Xorg(monitor) | Self::XWayland(monitor) => monitor.is_builtin(),
        }
    }

    pub(crate) fn current_wayland_bounds(&self) -> XCapResult<[i32; 4]> {
        match self {
            Self::Wayland(info) => info.current_bounds(),
            Self::XWayland(monitor) => {
                let info = monitor.info()?;
                Ok([
                    info.x().into(),
                    info.y().into(),
                    info.width().into(),
                    info.height().into(),
                ])
            }
            Self::Xorg(_) => Err(XCapError::NotSupported),
        }
    }

    fn capture(&self, region: Option<[u32; 4]>) -> XCapResult<RgbaImage> {
        match self {
            Self::Xorg(monitor) => capture_monitor(monitor, region),
            Self::Wayland(_) | Self::XWayland(_) => wayland_capture(self, region),
        }
    }

    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        self.capture(None)
    }

    pub fn capture_region(&self, x: u32, y: u32, width: u32, height: u32) -> XCapResult<RgbaImage> {
        self.capture(Some([x, y, width, height]))
    }

    pub fn video_recorder(&self) -> XCapResult<(ImplVideoRecorder, FrameReceiver)> {
        ImplVideoRecorder::new(self.clone())
    }
}
