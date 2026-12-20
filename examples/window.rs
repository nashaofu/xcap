#[path = "support/window_info.rs"]
mod window_info;

use xcap::{Window, XCapResult};

fn main() -> XCapResult<()> {
    let windows = Window::all()?;
    if windows.is_empty() {
        eprintln!("No windows available to XCap.");
        if std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|session| session.eq_ignore_ascii_case("wayland"))
        {
            eprintln!(
                "Native Wayland window enumeration requires a compositor window-list protocol or desktop integration (the XCap KWin bridge on KDE Plasma 6 or the active xcap@nashaofu extension on GNOME). XCap can also list XWayland windows."
            );
        }
    }
    for window in windows {
        window_info::print_window("Window", &window, window.is_focused());
    }
    Ok(())
}
