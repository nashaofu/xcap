use image::RgbaImage;

use crate::{XCapError, XCapResult};

use super::{
    impl_monitor::ImplMonitor,
    wayland::{self, screencopy, window::WaylandWindow},
    xorg::window::XorgWindow,
};

#[derive(Debug, Clone)]
pub(crate) enum ImplWindow {
    Xorg(XorgWindow),
    Wayland(WaylandWindow),
}

impl ImplWindow {
    pub fn all() -> XCapResult<Vec<Self>> {
        if wayland::is_session() {
            match screencopy::windows() {
                Ok(windows) => return Ok(windows.into_iter().map(Self::Wayland).collect()),
                Err(XCapError::NotSupported) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(XorgWindow::all()?.into_iter().map(Self::Xorg).collect())
    }

    pub fn id(&self) -> XCapResult<u32> {
        match self {
            Self::Xorg(window) => window.id(),
            Self::Wayland(window) => Ok(window.id),
        }
    }

    pub fn app_name(&self) -> XCapResult<String> {
        match self {
            Self::Xorg(window) => window.app_name(),
            Self::Wayland(window) => Ok(window.app_id.clone()),
        }
    }

    pub fn title(&self) -> XCapResult<String> {
        match self {
            Self::Xorg(window) => window.title(),
            Self::Wayland(window) => Ok(window.title.clone()),
        }
    }

    pub fn is_focused(&self) -> XCapResult<bool> {
        match self {
            Self::Xorg(window) => window.is_focused(),
            Self::Wayland(window) => Ok(window.state.ok_or(XCapError::NotSupported)?.activated),
        }
    }

    pub fn is_minimized(&self) -> XCapResult<bool> {
        match self {
            Self::Xorg(window) => window.is_minimized(),
            Self::Wayland(window) => Ok(window.state.ok_or(XCapError::NotSupported)?.minimized),
        }
    }

    pub fn is_maximized(&self) -> XCapResult<bool> {
        match self {
            Self::Xorg(window) => window.is_maximized(),
            Self::Wayland(window) => Ok(window.state.ok_or(XCapError::NotSupported)?.maximized),
        }
    }

    pub fn pid(&self) -> XCapResult<u32> {
        match self {
            Self::Xorg(window) => window.pid(),
            Self::Wayland(window) => window.pid.ok_or(XCapError::NotSupported),
        }
    }

    pub fn current_monitor(&self) -> XCapResult<ImplMonitor> {
        match self {
            Self::Xorg(window) => window.current_monitor(),
            Self::Wayland(window) => {
                let id = window.monitor_id.ok_or(XCapError::NotSupported)?;
                screencopy::monitors()?
                    .into_iter()
                    .find(|monitor| monitor.id == id)
                    .map(ImplMonitor::Wayland)
                    .ok_or(XCapError::NotSupported)
            }
        }
    }

    pub fn x(&self) -> XCapResult<i32> {
        match self {
            Self::Xorg(window) => window.x(),
            Self::Wayland(window) => window
                .position
                .map(|(x, _)| x)
                .ok_or(XCapError::NotSupported),
        }
    }

    pub fn y(&self) -> XCapResult<i32> {
        match self {
            Self::Xorg(window) => window.y(),
            Self::Wayland(window) => window
                .position
                .map(|(_, y)| y)
                .ok_or(XCapError::NotSupported),
        }
    }

    pub fn z(&self) -> XCapResult<i32> {
        match self {
            Self::Xorg(window) => window.z(),
            Self::Wayland(window) => window.z.ok_or(XCapError::NotSupported),
        }
    }

    pub fn width(&self) -> XCapResult<u32> {
        match self {
            Self::Xorg(window) => window.width(),
            Self::Wayland(window) => window
                .size
                .map(|(width, _)| width)
                .ok_or(XCapError::NotSupported),
        }
    }

    pub fn height(&self) -> XCapResult<u32> {
        match self {
            Self::Xorg(window) => window.height(),
            Self::Wayland(window) => window
                .size
                .map(|(_, height)| height)
                .ok_or(XCapError::NotSupported),
        }
    }

    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        match self {
            Self::Xorg(window) => window.capture_image(),
            Self::Wayland(window) => screencopy::capture_window(window.id),
        }
    }
}
