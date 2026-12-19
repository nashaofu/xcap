use image::RgbaImage;
use xcb::{
    Connection, Xid, res,
    x::{
        ATOM_ATOM, ATOM_CARDINAL, ATOM_NONE, ATOM_STRING, ATOM_WM_CLASS, ATOM_WM_NAME, Atom,
        Drawable, GetGeometry, GetProperty, GetPropertyReply, QueryExtension, QueryPointer,
        TranslateCoordinates, Window,
    },
};

use crate::{XCapError, XCapResult, platform::impl_monitor::ImplMonitor};

use super::{
    capture::xorg_capture,
    connection::{get_atom, get_xcb_connection_and_index},
    monitor::XorgMonitor,
};

#[derive(Debug, Clone)]
pub(crate) struct XorgWindow {
    window: Window,
}

fn get_window_property(
    window: Window,
    property: Atom,
    r#type: Atom,
    long_offset: u32,
    long_length: u32,
) -> XCapResult<GetPropertyReply> {
    let (conn, _) = get_xcb_connection_and_index()?;

    let window_property_cookie = conn.send_request(&GetProperty {
        delete: false,
        window,
        property,
        r#type,
        long_offset,
        long_length,
    });

    let window_property_reply = conn.wait_for_reply(window_property_cookie)?;

    Ok(window_property_reply)
}

fn xres_window_pid(conn: &Connection, window: Window) -> XCapResult<Option<u32>> {
    // XID zero is a wildcard in QueryClientIds, so never query it here.
    if window.is_none() {
        return Ok(None);
    }

    let extension = conn.wait_for_reply(conn.send_request(&QueryExtension {
        name: b"X-Resource",
    }))?;
    if !extension.present() {
        return Ok(None);
    }

    let version = conn.wait_for_reply(conn.send_request(&res::QueryVersion {
        client_major: 1,
        client_minor: 2,
    }))?;
    if (version.server_major(), version.server_minor()) < (1, 2) {
        return Ok(None);
    }

    let reply = conn.wait_for_reply(conn.send_request(&res::QueryClientIds {
        specs: &[res::ClientIdSpec {
            client: window.resource_id(),
            mask: res::ClientIdMask::LOCAL_CLIENT_PID,
        }],
    }))?;
    Ok(reply.ids().find_map(|id| {
        if id.spec().mask.contains(res::ClientIdMask::LOCAL_CLIENT_PID)
            && let [pid] = id.value()
            && *pid > 0
        {
            return Some(*pid);
        }
        None
    }))
}

pub fn get_window_pid(window: &Window) -> XCapResult<u32> {
    let (conn, _) = get_xcb_connection_and_index()?;
    match xres_window_pid(&conn, *window) {
        Ok(Some(pid)) => return Ok(pid),
        Ok(None) => {}
        Err(error) => log::debug!("XRes PID lookup failed: {error}"),
    }

    let wm_pid_atom = get_atom("_NET_WM_PID")?;
    let reply = get_window_property(*window, wm_pid_atom, ATOM_CARDINAL, 0, 1)?;
    if reply.r#type() == ATOM_CARDINAL
        && reply.format() == 32
        && let Some(&pid) = reply.value::<u32>().first()
        && pid > 0
    {
        return Ok(pid);
    }
    Err(XCapError::new("Get window pid failed"))
}

fn get_active_window_id() -> XCapResult<u32> {
    let (conn, _) = get_xcb_connection_and_index()?;
    let active_window_atom = get_atom("_NET_ACTIVE_WINDOW")?;
    let setup = conn.get_setup();

    for screen in setup.roots() {
        let root_window = screen.root();
        let active_window_id =
            get_window_property(root_window, active_window_atom, ATOM_NONE, 0, 4)?;
        if let Some(&active_window_id) = active_window_id.value::<u32>().first() {
            return Ok(active_window_id);
        }
    }

    Err(XCapError::new("Get active window id failed"))
}

fn get_position_and_size(window: &Window) -> XCapResult<(i32, i32, u32, u32)> {
    let (conn, _) = get_xcb_connection_and_index()?;
    let get_geometry_cookie = conn.send_request(&GetGeometry {
        drawable: Drawable::Window(*window),
    });
    let get_geometry_reply = conn.wait_for_reply(get_geometry_cookie)?;

    let translate_coordinates_cookie = conn.send_request(&TranslateCoordinates {
        dst_window: get_geometry_reply.root(),
        src_window: *window,
        src_x: get_geometry_reply.x(),
        src_y: get_geometry_reply.y(),
    });
    let translate_coordinates_reply = conn.wait_for_reply(translate_coordinates_cookie)?;

    Ok((
        (translate_coordinates_reply.dst_x() - get_geometry_reply.x()) as i32,
        (translate_coordinates_reply.dst_y() - get_geometry_reply.y()) as i32,
        get_geometry_reply.width() as u32,
        get_geometry_reply.height() as u32,
    ))
}

fn get_window_state(window: &Window) -> XCapResult<(bool, bool)> {
    // https://specifications.freedesktop.org/wm-spec/1.3/ar01s05.html
    let wm_state_atom = get_atom("_NET_WM_STATE")?;
    let wm_state_hidden_atom = get_atom("_NET_WM_STATE_HIDDEN")?;
    let wm_state_maximized_vert_atom = get_atom("_NET_WM_STATE_MAXIMIZED_VERT")?;
    let wm_state_maximized_horz_atom = get_atom("_NET_WM_STATE_MAXIMIZED_HORZ")?;

    let wm_state_reply = get_window_property(*window, wm_state_atom, ATOM_ATOM, 0, 12)?;
    let wm_state = wm_state_reply.value::<Atom>();

    let is_minimized = wm_state.contains(&wm_state_hidden_atom);

    let is_maximized_vert = wm_state.contains(&wm_state_maximized_vert_atom);

    let is_maximized_horz = wm_state.contains(&wm_state_maximized_horz_atom);

    Ok((
        is_minimized,
        !is_minimized && is_maximized_vert && is_maximized_horz,
    ))
}

impl XorgWindow {
    fn new(window: Window) -> Self {
        Self { window }
    }

    pub fn all() -> XCapResult<Vec<Self>> {
        let (conn, _) = get_xcb_connection_and_index()?;

        let setup = conn.get_setup();

        // https://github.com/rust-x-bindings/rust-xcb/blob/main/examples/get_all_windows.rs
        // https://specifications.freedesktop.org/wm-spec/1.5/ar01s03.html#id-1.4.4
        // list all windows by stacking order
        let client_list_atom = get_atom("_NET_CLIENT_LIST_STACKING")?;

        let mut impl_windows = Vec::new();

        for screen in setup.roots() {
            let root_window = screen.root();

            let query_pointer_cookie = conn.send_request(&QueryPointer {
                window: root_window,
            });
            let query_pointer_reply = match conn.wait_for_reply(query_pointer_cookie) {
                Ok(query_pointer_reply) => query_pointer_reply,
                _ => continue,
            };

            if query_pointer_reply.same_screen() {
                let list_window_reply =
                    match get_window_property(root_window, client_list_atom, ATOM_NONE, 0, 1024) {
                        Ok(list_window_reply) => list_window_reply,
                        _ => continue,
                    };

                for &window in list_window_reply.value::<Window>() {
                    impl_windows.push(Self::new(window));
                }
            }
        }

        // 按照z轴顺序排序，z值越大，窗口越靠前
        impl_windows.reverse();

        Ok(impl_windows)
    }

    pub fn id(&self) -> XCapResult<u32> {
        Ok(self.window.resource_id())
    }

    pub fn pid(&self) -> XCapResult<u32> {
        get_window_pid(&self.window)
    }

    pub fn app_name(&self) -> XCapResult<String> {
        let get_class_reply =
            get_window_property(self.window, ATOM_WM_CLASS, ATOM_STRING, 0, 1024)?;

        let wm_class = String::from_utf8_lossy(get_class_reply.value()).into_owned();

        // WM_CLASS contains two strings: instance name and class name
        // We want the class name (second string)
        let app_name = wm_class
            .split('\u{0}')
            .nth(1) // Take the second string (class name)
            .unwrap_or("")
            .to_string();

        Ok(app_name)
    }

    pub fn title(&self) -> XCapResult<String> {
        // First try _NET_WM_NAME with UTF8_STRING type
        let net_wm_name_atom = get_atom("_NET_WM_NAME")?;
        let utf8_string_atom = get_atom("UTF8_STRING")?;
        let get_title_reply =
            get_window_property(self.window, net_wm_name_atom, utf8_string_atom, 0, 1024)?;
        let title = String::from_utf8_lossy(get_title_reply.value()).into_owned();

        // If _NET_WM_NAME is empty, fall back to WM_NAME with COMPOUND_TEXT type
        if title.is_empty() {
            let compound_text_atom = get_atom("COMPOUND_TEXT")?;
            let get_title_reply =
                get_window_property(self.window, ATOM_WM_NAME, compound_text_atom, 0, 1024)?;
            let title = String::from_utf8_lossy(get_title_reply.value()).into_owned();

            // If both are empty, try to get the parent window
            if title.is_empty() {
                let (conn, _) = get_xcb_connection_and_index()?;
                let query_tree_cookie = conn.send_request(&xcb::x::QueryTree {
                    window: self.window,
                });
                if let Ok(query_tree_reply) = conn.wait_for_reply(query_tree_cookie) {
                    let parent = query_tree_reply.parent();
                    if parent.resource_id() != 0 {
                        // Try to get title from parent window
                        let parent_window = XorgWindow::new(parent);
                        return parent_window.title();
                    }
                }
            }

            return Ok(title);
        }

        Ok(title)
    }

    pub fn current_monitor(&self) -> XCapResult<ImplMonitor> {
        let impl_monitors = XorgMonitor::all()?;
        let mut find_result = impl_monitors
            .first()
            .ok_or(XCapError::new("Get screen info failed"))?
            .to_owned();

        let (x, y, width, height) = get_position_and_size(&self.window)?;

        let (x, y, width, height) = (
            i64::from(x),
            i64::from(y),
            i64::from(width),
            i64::from(height),
        );
        let mut max_area = 0;
        // window与哪一个monitor交集最大就属于那个monitor
        for impl_monitor in impl_monitors {
            let monitor_info = impl_monitor.info()?;
            let monitor_x = i64::from(monitor_info.x());
            let monitor_y = i64::from(monitor_info.y());
            let monitor_width = i64::from(monitor_info.width());
            let monitor_height = i64::from(monitor_info.height());

            let left = x.max(monitor_x);
            let top = y.max(monitor_y);
            let right = (x + width).min(monitor_x + monitor_width);
            let bottom = (y + height).min(monitor_y + monitor_height);

            // 与0比较，如果小于0则表示两个矩形无交集
            let width = (right - left).max(0);
            let height = (bottom - top).max(0);

            let overlap_area = width * height;
            // 获取最大的面积
            if overlap_area > max_area {
                max_area = overlap_area;
                find_result = impl_monitor;
            }
        }

        ImplMonitor::from_xorg_monitor(find_result)
    }

    pub fn x(&self) -> XCapResult<i32> {
        let (x, _, _, _) = get_position_and_size(&self.window)?;

        Ok(x)
    }

    pub fn y(&self) -> XCapResult<i32> {
        let (_, y, _, _) = get_position_and_size(&self.window)?;

        Ok(y)
    }

    pub fn z(&self) -> XCapResult<i32> {
        let impl_windows = XorgWindow::all()?;
        let mut z = impl_windows.len() as i32;
        for impl_window in impl_windows {
            z -= 1;
            if impl_window.window == self.window {
                break;
            }
        }

        Ok(z)
    }

    pub fn width(&self) -> XCapResult<u32> {
        let (_, _, width, _) = get_position_and_size(&self.window)?;

        Ok(width)
    }

    pub fn height(&self) -> XCapResult<u32> {
        let (_, _, _, height) = get_position_and_size(&self.window)?;

        Ok(height)
    }

    pub fn is_minimized(&self) -> XCapResult<bool> {
        let (is_minimized, _) = get_window_state(&self.window)?;

        Ok(is_minimized)
    }

    pub fn is_maximized(&self) -> XCapResult<bool> {
        let (_, is_maximized) = get_window_state(&self.window)?;
        Ok(is_maximized)
    }

    pub fn is_focused(&self) -> XCapResult<bool> {
        let active_window_id = get_active_window_id()?;

        Ok(active_window_id == self.id()?)
    }

    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        xorg_capture(self.window, 0, 0, self.width()?, self.height()?)
    }
}

#[test]
#[ignore = "requires a local X server with X-Resource 1.2"]
fn reads_server_pid_without_window_property() -> XCapResult<()> {
    let (conn, screen_index) = get_xcb_connection_and_index()?;
    let setup = conn.get_setup();
    let screen = setup.roots().nth(screen_index as usize).unwrap();
    let window = conn.generate_id();
    conn.send_and_check_request(&xcb::x::CreateWindow {
        depth: xcb::x::COPY_FROM_PARENT as u8,
        wid: window,
        parent: screen.root(),
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        border_width: 0,
        class: xcb::x::WindowClass::InputOutput,
        visual: screen.root_visual(),
        value_list: &[],
    })
    .map_err(xcb::Error::from)?;

    assert_eq!(
        crate::Window::new(crate::platform::impl_window::ImplWindow::Xorg(
            XorgWindow::new(window)
        ))
        .pid()?,
        std::process::id()
    );
    Ok(())
}
