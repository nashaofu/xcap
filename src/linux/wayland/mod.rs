use std::{
    env::{self, var_os},
    path::PathBuf,
};

pub(super) mod capture;
pub(super) mod gnome;
pub(super) mod native_video_recorder;
mod protocols;
pub(super) mod screencopy;
pub(super) mod video_recorder;
pub(super) mod window;

use crate::{XCapError, XCapResult};

pub(super) fn is_session() -> bool {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    // Respect explicit X11 sessions even if a nested compositor exported a socket.
    if session.eq_ignore_ascii_case("x11") {
        return false;
    }
    if session.eq_ignore_ascii_case("wayland") {
        // The session type remains authoritative when the socket is inaccessible.
        return true;
    }
    if screencopy::has_inherited_socket() {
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

pub(super) fn global_region(bounds: [i32; 4], region: Option<[u32; 4]>) -> XCapResult<[i32; 4]> {
    let Some([x, y, w, h]) = region else {
        return Ok(bounds);
    };
    let [left, top, width, height] = bounds;
    let invalid = || {
        XCapError::InvalidCaptureRegion(format!(
            "Region ({x}, {y}, {w}, {h}) is outside monitor bounds {bounds:?}"
        ))
    };
    if w == 0
        || h == 0
        || i64::from(x) + i64::from(w) > i64::from(width)
        || i64::from(y) + i64::from(h) > i64::from(height)
    {
        return Err(invalid());
    }
    Ok([
        left.checked_add(x as i32).ok_or_else(invalid)?,
        top.checked_add(y as i32).ok_or_else(invalid)?,
        w as i32,
        h as i32,
    ])
}

#[test]
fn validates_regions_against_the_current_output_size() {
    let bounds = [-1280, 16, 1280, 720];
    assert_eq!(global_region(bounds, None).unwrap(), bounds);
    assert_eq!(
        global_region(bounds, Some([10, 20, 100, 100])).unwrap(),
        [-1270, 36, 100, 100]
    );
    assert!(global_region(bounds, Some([0, 0, 1920, 1080])).is_err());
    assert!(global_region(bounds, Some([u32::MAX, 0, 1, 1])).is_err());
}
