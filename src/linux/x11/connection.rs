use std::env;

use xcb::{
    Connection as XcbConnection, Xid,
    randr::{GetMonitors, MonitorInfoBuf},
    x::{Atom, InternAtom},
};

use crate::{XCapError, error::XCapResult};

pub fn get_xcb_connection_and_index() -> XCapResult<(XcbConnection, i32)> {
    let display = env::var("DISPLAY").unwrap_or_else(|_| "DISPLAY:1".to_string());
    let (conn, idx) = XcbConnection::connect(Some(display.as_str()))
        .or_else(|_| XcbConnection::connect(None))
        .map_err(|e| XCapError::new(e.to_string()))?;
    Ok((conn, idx))
}

pub(crate) fn monitor_info(
    conn: &XcbConnection,
    root: xcb::x::Window,
    name: Atom,
) -> XCapResult<MonitorInfoBuf> {
    let get_monitors_cookie = conn.send_request(&GetMonitors {
        window: root,
        get_active: true,
    });

    let get_monitors_reply = conn.wait_for_reply(get_monitors_cookie)?;

    let monitor_info_iterator = get_monitors_reply.monitors();

    for monitor_info in monitor_info_iterator {
        if monitor_info.name() == name {
            return Ok(monitor_info.to_owned());
        }
    }
    Err(XCapError::new("Not found monitor"))
}

pub fn get_atom(name: &str) -> XCapResult<Atom> {
    let (conn, _) = get_xcb_connection_and_index()?;
    find_atom(&conn, name)?.ok_or_else(|| XCapError::new(format!("{name} not supported")))
}

pub(super) fn find_atom(conn: &XcbConnection, name: &str) -> XCapResult<Option<Atom>> {
    let cookie = conn.send_request(&InternAtom {
        only_if_exists: true,
        name: name.as_bytes(),
    });
    let atom = conn.wait_for_reply(cookie)?.atom();
    Ok((!atom.is_none()).then_some(atom))
}
