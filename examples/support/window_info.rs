mod display;

use display::show;
use xcap::{Window, XCapResult};

// A window may disappear or omit individual properties such as _NET_WM_PID.
pub fn print_window(label: &str, window: &Window, focused: XCapResult<bool>) {
    println!(
        "{label}:\n id: {}\n pid: {}\n app_name: {}\n title: {}\n monitor: {}\n position: ({}, {}, {})\n size: ({}, {})\n minimized: {}\n maximized: {}\n focused: {}\n",
        show(window.id()),
        show(window.pid()),
        show(window.app_name()),
        show(window.title()),
        show(window.current_monitor().and_then(|m| m.friendly_name())),
        show(window.x()),
        show(window.y()),
        show(window.z()),
        show(window.width()),
        show(window.height()),
        show(window.is_minimized()),
        show(window.is_maximized()),
        show(focused),
    );
}
