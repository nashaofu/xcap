use image::RgbaImage;

use crate::{XCapError, XCapResult};

use super::{
    bridge,
    impl_monitor::ImplMonitor,
    wayland::{
        self, gnome, screencopy,
        window::{WaylandWindow, WindowSource},
    },
    x11::window::X11Window,
};

#[derive(Debug, Clone)]
pub(crate) enum ImplWindow {
    X11(X11Window),
    Wayland(WaylandWindow),
}

impl ImplWindow {
    pub fn all() -> XCapResult<Vec<Self>> {
        if wayland::is_session() {
            let native = match screencopy::windows() {
                Ok((windows, true)) => return Ok(Self::with_x11(windows)),
                Ok((windows, false)) => Some(windows),
                Err(XCapError::NotSupported) => None,
                Err(error) => return Err(error),
            };
            match bridge::windows() {
                Ok((windows, can_capture)) if can_capture || native.is_none() => {
                    return Ok(windows.into_iter().map(Self::Wayland).collect());
                }
                Ok(_) | Err(XCapError::NotSupported) => {}
                Err(error) => log::debug!("Desktop bridge unavailable: {error}"),
            }
            // A bridge that can capture supplies its own handles. Native window
            // handles have no portable association with bridge handles.
            if let Some(windows) = native {
                return Ok(Self::with_x11(windows));
            }
            match gnome::windows() {
                Ok(mut windows) => {
                    // Keep X11 handles for XWayland window capture when available.
                    let x11 = X11Window::all();
                    if x11.is_ok() {
                        windows.retain(|(native, _)| *native);
                    }
                    return Ok(windows
                        .into_iter()
                        .map(|(_, window)| Self::Wayland(window))
                        .chain(x11.into_iter().flatten().map(Self::X11))
                        .collect());
                }
                Err(error) => log::debug!("Desktop window enumeration unavailable: {error}"),
            }
        }
        Ok(X11Window::all()?.into_iter().map(Self::X11).collect())
    }

    // The foreign toplevel protocols report no window position or size, so use
    // the X11 window for XWayland clients.
    fn with_x11(windows: Vec<WaylandWindow>) -> Vec<Self> {
        let (windows, x11) = merge_x11_windows(windows, X11Window::all(), |window| {
            Some((window.app_name().ok()?, window.title().ok()?))
        });
        windows
            .into_iter()
            .map(Self::Wayland)
            .chain(x11.into_iter().map(Self::X11))
            .collect()
    }

    pub fn id(&self) -> XCapResult<u32> {
        match self {
            Self::X11(window) => window.id(),
            Self::Wayland(window) => Ok(window.id),
        }
    }

    pub fn app_name(&self) -> XCapResult<String> {
        match self {
            Self::X11(window) => window.app_name(),
            Self::Wayland(window) => Ok(window.app_id.clone()),
        }
    }

    pub fn title(&self) -> XCapResult<String> {
        match self {
            Self::X11(window) => window.title(),
            Self::Wayland(window) => Ok(window.title.clone()),
        }
    }

    pub fn is_focused(&self) -> XCapResult<bool> {
        match self {
            Self::X11(window) => window.is_focused(),
            Self::Wayland(window) => Ok(window.state.ok_or(XCapError::NotSupported)?.activated),
        }
    }

    pub fn is_minimized(&self) -> XCapResult<bool> {
        match self {
            Self::X11(window) => window.is_minimized(),
            Self::Wayland(window) => Ok(window.state.ok_or(XCapError::NotSupported)?.minimized),
        }
    }

    pub fn is_maximized(&self) -> XCapResult<bool> {
        match self {
            Self::X11(window) => window.is_maximized(),
            Self::Wayland(window) => Ok(window.state.ok_or(XCapError::NotSupported)?.maximized),
        }
    }

    pub fn pid(&self) -> XCapResult<u32> {
        match self {
            Self::X11(window) => window.pid(),
            Self::Wayland(window) => window.pid.ok_or(XCapError::NotSupported),
        }
    }

    pub fn current_monitor(&self) -> XCapResult<ImplMonitor> {
        match self {
            Self::X11(window) => window.current_monitor(),
            Self::Wayland(window) if matches!(window.source, WindowSource::Gnome { .. }) => {
                gnome::current_monitor(window).map(ImplMonitor::Wayland)
            }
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
            Self::X11(window) => window.x(),
            Self::Wayland(window) => window
                .position
                .map(|(x, _)| x)
                .ok_or(XCapError::NotSupported),
        }
    }

    pub fn y(&self) -> XCapResult<i32> {
        match self {
            Self::X11(window) => window.y(),
            Self::Wayland(window) => window
                .position
                .map(|(_, y)| y)
                .ok_or(XCapError::NotSupported),
        }
    }

    pub fn z(&self) -> XCapResult<i32> {
        match self {
            Self::X11(window) => window.z(),
            Self::Wayland(window) => window.z.ok_or(XCapError::NotSupported),
        }
    }

    pub fn width(&self) -> XCapResult<u32> {
        match self {
            Self::X11(window) => window.width(),
            Self::Wayland(window) => window
                .size
                .map(|(width, _)| width)
                .ok_or(XCapError::NotSupported),
        }
    }

    pub fn height(&self) -> XCapResult<u32> {
        match self {
            Self::X11(window) => window.height(),
            Self::Wayland(window) => window
                .size
                .map(|(_, height)| height)
                .ok_or(XCapError::NotSupported),
        }
    }

    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        match self {
            Self::X11(window) => window.capture_image(),
            Self::Wayland(window) => match &window.source {
                WindowSource::Bridge {
                    handle,
                    can_capture,
                } => {
                    if *can_capture {
                        bridge::capture(handle)
                    } else {
                        Err(XCapError::NotSupported)
                    }
                }
                WindowSource::ForeignToplevel => screencopy::capture_window(window.id),
                WindowSource::Gnome { shell_owner } => {
                    gnome::capture_window(shell_owner, window.id)
                }
            },
        }
    }
}

/// Splits the list into the compositor windows and the X11 windows to report,
/// so that an XWayland window appears once. A compositor window that has a
/// position is kept; otherwise its X11 window replaces it.
///
/// The protocols share no window ID, so windows are paired one to one by app
/// name and title. `identify` returns both for an X11 window. Sway sends no app
/// name for XWayland windows in ext-foreign-toplevel-list, so a compositor
/// window without one is paired by title.
fn merge_x11_windows<X>(
    windows: Vec<WaylandWindow>,
    x11: XCapResult<Vec<X>>,
    identify: impl Fn(&X) -> Option<(String, String)>,
) -> (Vec<WaylandWindow>, Vec<X>) {
    let x11 = match x11 {
        Ok(x11) => x11,
        Err(error) => {
            log::debug!("X11 window enumeration unavailable: {error}");
            return (windows, Vec::new());
        }
    };
    let identities: Vec<_> = x11.iter().map(identify).collect();
    let mut partners = vec![None; windows.len()];
    let mut paired = vec![false; x11.len()];
    // Windows without an app name go first. On Sway those are the XWayland
    // ones, so a native window with the same name must not take their partner.
    for without_app_name in [true, false] {
        for (window, partner) in windows.iter().zip(&mut partners) {
            if window.app_id.is_empty() != without_app_name {
                continue;
            }
            *partner = identities
                .iter()
                .zip(&paired)
                .position(|(identity, paired)| {
                    !paired
                        && identity.as_ref().is_some_and(|(app_name, title)| {
                            *title == window.title
                                && (without_app_name || *app_name == window.app_id)
                        })
                });
            if let Some(index) = *partner {
                paired[index] = true;
            }
        }
    }

    let mut reported = vec![true; x11.len()];
    let windows = windows
        .into_iter()
        .zip(partners)
        .filter_map(|(window, partner)| match partner {
            Some(index) if window.position.is_some() => {
                reported[index] = false;
                Some(window)
            }
            Some(_) => None,
            None => Some(window),
        })
        .collect();
    let x11 = x11
        .into_iter()
        .zip(reported)
        .filter_map(|(window, reported)| reported.then_some(window))
        .collect();
    (windows, x11)
}

#[cfg(test)]
mod tests {
    use super::*;

    type X11 = (u32, &'static str, &'static str);

    fn native(id: u32, app_id: &str, title: &str) -> WaylandWindow {
        WaylandWindow {
            id,
            source: WindowSource::ForeignToplevel,
            title: title.into(),
            app_id: app_id.into(),
            state: None,
            monitor_id: None,
            position: None,
            size: None,
            pid: None,
            z: None,
        }
    }

    fn merge(windows: Vec<WaylandWindow>, x11: XCapResult<Vec<X11>>) -> (Vec<u32>, Vec<u32>) {
        let (windows, x11) = merge_x11_windows(windows, x11, |&(_, app_name, title)| {
            Some((app_name.into(), title.into()))
        });
        (
            windows.iter().map(|window| window.id).collect(),
            x11.iter().map(|window| window.0).collect(),
        )
    }

    #[test]
    fn replaces_a_matching_window_without_a_position() {
        let windows = vec![native(1, "foot", "shell"), native(2, "XTerm", "logs")];
        assert_eq!(
            merge(windows, Ok(vec![(10, "XTerm", "logs")])),
            (vec![1], vec![10])
        );
    }

    #[test]
    fn keeps_unmatched_windows_from_both_lists_in_order() {
        let windows = vec![native(1, "foot", "logs"), native(2, "XTerm", "shell")];
        let x11 = vec![(11, "XTerm", "logs"), (10, "Gimp", "shell")];
        assert_eq!(merge(windows, Ok(x11)), (vec![1, 2], vec![11, 10]));
    }

    #[test]
    fn matches_duplicate_titles_one_to_one() {
        let windows = vec![
            native(1, "XTerm", "logs"),
            native(2, "XTerm", "logs"),
            native(3, "XTerm", "logs"),
        ];
        let x11 = vec![(11, "XTerm", "logs"), (10, "XTerm", "logs")];
        assert_eq!(merge(windows, Ok(x11)), (vec![3], vec![11, 10]));
    }

    #[test]
    fn matches_by_title_when_the_compositor_sends_no_app_name() {
        // A native XTerm window and an XWayland one, which has no app name.
        let windows = vec![native(1, "XTerm", "logs"), native(2, "", "logs")];
        assert_eq!(
            merge(windows.clone(), Ok(vec![(10, "XTerm", "logs")])),
            (vec![1], vec![10])
        );
        let x11 = vec![(11, "Gimp", "logs"), (10, "XTerm", "logs")];
        assert_eq!(merge(windows, Ok(x11)), (vec![], vec![11, 10]));
    }

    #[test]
    fn keeps_a_window_whose_position_is_known() {
        let mut positioned = native(1, "XTerm", "logs");
        positioned.position = Some((5, 6));
        let x11 = vec![(11, "XTerm", "shell"), (10, "XTerm", "logs")];
        assert_eq!(merge(vec![positioned], Ok(x11)), (vec![1], vec![11]));
    }

    #[test]
    fn keeps_the_compositor_list_without_an_x_server() {
        let windows = vec![native(1, "XTerm", "logs")];
        let error = Err(XCapError::new("no X server"));
        assert_eq!(merge(windows, error), (vec![1], vec![]));
    }
}
