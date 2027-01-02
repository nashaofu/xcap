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
    /// prefers ext-foreign-toplevel-list when standard shared-memory window
    /// capture is advertised. Otherwise it tries wlr-foreign-toplevel-management
    /// before ext-foreign-toplevel-list. With the standard list, XCap also uses
    /// COSMIC toplevel info v2 or later when available.
    /// XCap can use the optional desktop bridge when native enumeration or
    /// capture is unavailable. The KWin backend enumerates both native Wayland
    /// and XWayland windows. XCap can also use the `xcap@nashaofu` GNOME Shell
    /// extension or enumerate XWayland windows through X11.
    /// The foreign toplevel protocols report no position or size. With them,
    /// XCap lists XWayland windows through X11 instead, after the other
    /// windows and in X11 stacking order. The two lists are matched by app name
    /// and title. Connecting to the X server can start XWayland.
    ///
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
    /// The GNOME extension reports GNOME Shell's window sequence number.
    pub fn id(&self) -> XCapResult<u32> {
        self.impl_window.id()
    }
    /// The window process ID.
    ///
    /// For X11 and XWayland windows, prefers the local client PID reported by
    /// the X server via X-Resource 1.2. If unavailable, reads the client-provided
    /// `_NET_WM_PID` property. The fallback value is unverified.
    ///
    /// On native COSMIC Wayland, the optional XCap metadata extension reports
    /// the PID of the Wayland client in the compositor's PID namespace.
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
    /// If the title keeps growing during the read, this method can return
    /// an error after a limited number of retries.
    pub fn title(&self) -> XCapResult<String> {
        self.impl_window.title()
    }
    /// The window current monitor.
    ///
    /// On Wayland, this uses the output reported by the compositor.
    /// If the compositor reports zero or multiple outputs, this returns
    /// [`crate::XCapError::NotSupported`].
    /// With the GNOME extension, this uses the output with the largest positive
    /// overlap with the window's logical frame. Equal overlaps are ambiguous.
    pub fn current_monitor(&self) -> XCapResult<Monitor> {
        Ok(Monitor::new(self.impl_window.current_monitor()?))
    }
    /// The window x coordinate.
    ///
    /// On COSMIC Wayland, with the GNOME extension, and with the KWin bridge,
    /// this is a global logical coordinate.
    pub fn x(&self) -> XCapResult<i32> {
        self.impl_window.x()
    }
    /// The window y coordinate.
    ///
    /// On COSMIC Wayland, with the GNOME extension, and with the KWin bridge,
    /// this is a global logical coordinate.
    pub fn y(&self) -> XCapResult<i32> {
        self.impl_window.y()
    }
    /// The window z coordinate.
    ///
    /// On COSMIC, the optional toplevel metadata extension reports
    /// stacking order within the active workspace of a single output.
    /// The GNOME extension reports a rank within its window list snapshot.
    /// On KDE Plasma, the KWin bridge reports the compositor's stacking order.
    /// Higher values are closer to the front. Windows without a rank return
    /// [`crate::XCapError::NotSupported`].
    pub fn z(&self) -> XCapResult<i32> {
        self.impl_window.z()
    }
    /// The window pixel width.
    ///
    /// On COSMIC Wayland, this is the width in logical units. For a window
    /// spanning multiple outputs, the reported dimensions must agree.
    /// The GNOME extension and KWin bridge report the frame width in logical units.
    pub fn width(&self) -> XCapResult<u32> {
        self.impl_window.width()
    }
    /// The window pixel height.
    ///
    /// On COSMIC Wayland, this is the height in logical units. For a window
    /// spanning multiple outputs, the reported dimensions must agree.
    /// The GNOME extension and KWin bridge report the frame height in logical units.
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
    /// The window is focused. On Wayland, supported backends report activation.
    pub fn is_focused(&self) -> XCapResult<bool> {
        self.impl_window.is_focused()
    }
}

impl Window {
    /// Capture an image of this window.
    ///
    /// For native Wayland capture, the compositor must expose the foreign toplevel capture
    /// source and image copy capture protocols and offer a supported
    /// shared-memory format. The window must still be open in its enumeration
    /// session. The image size is in pixels.
    /// Windows listed through the GNOME extension can be captured when
    /// window capture is allowed in the extension preferences.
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
    ///
    /// On KDE Plasma Wayland, KWin window capture requires the optional XCap
    /// bridge with ScreenShot2 permission. The returned image uses physical pixels.
    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        self.impl_window.capture_image()
    }
}
