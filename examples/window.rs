#[path = "support/window_info.rs"]
mod window_info;

use xcap::{Window, XCapResult};

fn main() -> XCapResult<()> {
    for window in Window::all()? {
        window_info::print_window("Window", &window, window.is_focused());
    }
    Ok(())
}
