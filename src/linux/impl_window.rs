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

    fn xorg(&self) -> XCapResult<&XorgWindow> {
        match self {
            Self::Xorg(window) => Ok(window),
            Self::Wayland(_) => Err(XCapError::NotSupported),
        }
    }

    pub fn pid(&self) -> XCapResult<u32> {
        self.xorg()?.pid()
    }

    pub fn current_monitor(&self) -> XCapResult<ImplMonitor> {
        self.xorg()?.current_monitor()
    }

    pub fn x(&self) -> XCapResult<i32> {
        self.xorg()?.x()
    }

    pub fn y(&self) -> XCapResult<i32> {
        self.xorg()?.y()
    }

    pub fn z(&self) -> XCapResult<i32> {
        self.xorg()?.z()
    }

    pub fn width(&self) -> XCapResult<u32> {
        self.xorg()?.width()
    }

    pub fn height(&self) -> XCapResult<u32> {
        self.xorg()?.height()
    }

    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        self.xorg()?.capture_image()
    }
}
