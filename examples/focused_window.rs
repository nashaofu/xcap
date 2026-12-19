#[path = "support/window_info.rs"]
mod window_info;

use std::{thread, time::Duration};
use xcap::{Window, XCapResult};

fn main() -> XCapResult<()> {
    let once = std::env::args().any(|arg| arg == "--once");
    loop {
        for window in Window::all()? {
            match window.is_focused() {
                Ok(true) => window_info::print_window("Focused Window", &window, Ok(true)),
                Ok(false) => {}
                Err(error) => eprintln!("Skipping window with unknown focus: {error}"),
            }
        }
        if once {
            return Ok(());
        }
        thread::sleep(Duration::from_secs(1));
    }
}
