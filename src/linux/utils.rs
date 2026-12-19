use std::{
    env::{self, var_os},
    path::PathBuf,
};

use percent_encoding::percent_decode_str;
use url::Url;
use xcb::{
    Connection as XcbConnection, Xid,
    randr::{GetMonitors, MonitorInfoBuf, Output},
    x::{Atom, InternAtom, ScreenBuf},
};

use crate::{XCapError, error::XCapResult};

pub fn get_xcb_connection_and_index() -> XCapResult<(XcbConnection, i32)> {
    let display = env::var("DISPLAY").unwrap_or_else(|_| "DISPLAY:1".to_string());
    let (conn, idx) = XcbConnection::connect(Some(display.as_str()))
        .or_else(|_| XcbConnection::connect(None))
        .map_err(|e| XCapError::new(e.to_string()))?;
    Ok((conn, idx))
}

pub fn wayland_detect() -> bool {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    // Respect explicit X11 sessions even if a nested compositor exported a socket.
    if session.eq_ignore_ascii_case("x11") {
        return false;
    }
    if session.eq_ignore_ascii_case("wayland") {
        // Portal capture can work even without a directly accessible socket.
        return true;
    }
    if super::wayland_screencopy::has_inherited_socket() {
        return true;
    }
    let Some(name) = var_os("WAYLAND_DISPLAY").filter(|s| !s.is_empty()) else {
        return false;
    };
    let mut path = PathBuf::from(name);
    if path.is_relative() {
        let Some(runtime) = var_os("XDG_RUNTIME_DIR") else {
            return false;
        };
        path = PathBuf::from(runtime).join(path);
    }
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

pub fn get_current_screen_buf() -> XCapResult<ScreenBuf> {
    let (conn, index) = get_xcb_connection_and_index()?;

    let setup = conn.get_setup();

    let screen = setup
        .roots()
        .nth(index as usize)
        .ok_or_else(|| XCapError::new("Not found screen"))?;

    Ok(screen.to_owned())
}

pub fn get_monitor_info_buf(output: Output) -> XCapResult<MonitorInfoBuf> {
    let (conn, _) = get_xcb_connection_and_index()?;

    let screen_buf = get_current_screen_buf()?;
    monitor_info(&conn, screen_buf.root(), output)
}

pub(super) fn monitor_info(
    conn: &XcbConnection,
    root: xcb::x::Window,
    output: Output,
) -> XCapResult<MonitorInfoBuf> {
    let get_monitors_cookie = conn.send_request(&GetMonitors {
        window: root,
        get_active: true,
    });

    let get_monitors_reply = conn.wait_for_reply(get_monitors_cookie)?;

    let monitor_info_iterator = get_monitors_reply.monitors();

    for monitor_info in monitor_info_iterator {
        for &item in monitor_info.outputs() {
            if item == output {
                return Ok(monitor_info.to_owned());
            }
        }
    }
    Err(XCapError::new("Not found monitor"))
}

pub fn get_atom(name: &str) -> XCapResult<Atom> {
    let (conn, _) = get_xcb_connection_and_index()?;
    let atom_cookie = conn.send_request(&InternAtom {
        only_if_exists: true,
        name: name.as_bytes(),
    });
    let atom_reply = conn.wait_for_reply(atom_cookie)?;
    let atom = atom_reply.atom();

    if atom.is_none() {
        return Err(XCapError::new(format!("{name} not supported")));
    }

    Ok(atom)
}

/// uri 转换为 path
pub(super) fn safe_uri_to_path(uri: &str) -> XCapResult<PathBuf> {
    let url = Url::parse(uri)?;

    if url.scheme() != "file" || url.host_str().is_some_and(|host| host != "localhost") {
        return Err(XCapError::new("Uri scheme is not file"));
    }

    // 获取已解码的路径
    let decoded_path = percent_decode_str(url.path())
        .decode_utf8_lossy()
        .to_string();

    let path = PathBuf::from(&decoded_path);

    Ok(path)
}
