use image::RgbaImage;

use crate::{Monitor, error::XCapResult, platform::impl_window::ImplWindow};

#[derive(Debug, Clone)]
pub struct Window {
    pub(crate) impl_window: ImplWindow,
}

impl Window {
    pub(crate) fn new(impl_window: ImplWindow) -> Window {
        Window { impl_window }
    }
}

impl Window {
    /// List windows, sorted by z coordinate where the backend provides it.
    ///
    /// On Wayland, the compositor controls which windows it exposes. XCap
    /// prefers ext-foreign-toplevel-list, then wlr-foreign-toplevel-management.
    /// If neither is available, this lists XWayland windows via X11.
    /// Native Wayland window properties are snapshots. Call this method again
    /// to refresh them. Properties unavailable through the protocol, including
    /// z order, return [`crate::XCapError::NotSupported`].
    ///
    /// On Windows, this includes eligible windows owned by the current process,
    /// including tool windows with no title.
    pub fn all() -> XCapResult<Vec<Window>> {
        Ok(ImplWindow::all()?.into_iter().map(Self::new).collect())
    }
}

impl Window {
    /// The window ID.
    ///
    /// Native Wayland IDs are local to the process and stable while the
    /// window and its enumeration session remain open.
    pub fn id(&self) -> XCapResult<u32> {
        self.impl_window.id()
    }
    /// The window process ID.
    ///
    /// For X11 and XWayland windows, prefers the local client PID reported by
    /// the X server via X-Resource 1.2. If unavailable, reads the client-provided
    /// `_NET_WM_PID` property. The fallback value is unverified.
    pub fn pid(&self) -> XCapResult<u32> {
        self.impl_window.pid()
    }
    /// The window app name
    pub fn app_name(&self) -> XCapResult<String> {
        self.impl_window.app_name()
    }
    /// The window title
    ///
    /// On Windows, reading the title of a window owned by the current process
    /// can synchronously call its window procedure. Reads from another thread
    /// can return an error if the window does not respond in time. Keep the
    /// window's owning thread free to process messages. Windows ignores the
    /// timeout when the caller and the window share a message queue.
    pub fn title(&self) -> XCapResult<String> {
        self.impl_window.title()
    }
    /// The window current monitor
    pub fn current_monitor(&self) -> XCapResult<Monitor> {
        Ok(Monitor::new(self.impl_window.current_monitor()?))
    }
    /// The window x coordinate.
    pub fn x(&self) -> XCapResult<i32> {
        self.impl_window.x()
    }
    /// The window y coordinate.
    pub fn y(&self) -> XCapResult<i32> {
        self.impl_window.y()
    }
    /// The window z coordinate.
    pub fn z(&self) -> XCapResult<i32> {
        self.impl_window.z()
    }
    /// The window pixel width.
    pub fn width(&self) -> XCapResult<u32> {
        self.impl_window.width()
    }
    /// The window pixel height.
    pub fn height(&self) -> XCapResult<u32> {
        self.impl_window.height()
    }
    /// The window is minimized.
    pub fn is_minimized(&self) -> XCapResult<bool> {
        self.impl_window.is_minimized()
    }
    /// The window is maximized.
    pub fn is_maximized(&self) -> XCapResult<bool> {
        self.impl_window.is_maximized()
    }
    /// The window is focused. On Wayland, the wlr backend reports activation.
    pub fn is_focused(&self) -> XCapResult<bool> {
        self.impl_window.is_focused()
    }
}

impl Window {
    /// Capture an image of this window.
    ///
    /// On Windows, the GDI backend uses the thread DPI API to crop invisible
    /// window borders in physical coordinates. On older systems, it crops
    /// when the process is per-monitor DPI aware or when both the target
    /// display and the caller report 100% scaling.
    /// Otherwise, it resizes the full bitmap to the visible window dimensions,
    /// which can leave invisible borders in the image.
    ///
    /// When capturing a window owned by another thread in the current process,
    /// GDI copies the window's device context without asking the owner thread
    /// to repaint. A window that is obscured or has not painted may produce
    /// incomplete pixels.
    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        self.impl_window.capture_image()
    }
}
