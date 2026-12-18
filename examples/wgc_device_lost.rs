//! Manual check that window capture recovers after Windows removes the GPU device.
//!
//! Run on Windows with a visible window whose title contains TITLE:
//!
//!     cargo run --example wgc_device_lost --features wgc -- "TITLE"
//!
//! When asked, press Win+Ctrl+Shift+B to restart the graphics driver, wait for
//! the screen to come back, then press Enter. The example exits with success if
//! a capture works within 30 seconds after the restart.
//!
//! Run it on an unfixed build too. There, every capture after the restart
//! fails, which shows that the restart reached this process.

use std::{
    io, thread,
    time::{Duration, Instant},
};

use xcap::Window;

const INTERVAL: Duration = Duration::from_secs(2);
const LIMIT: Duration = Duration::from_secs(30);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let title = std::env::args()
        .nth(1)
        .ok_or("usage: wgc_device_lost <window title substring>")?;
    let window = Window::all()?
        .into_iter()
        .find(|window| window.title().is_ok_and(|text| text.contains(&title)))
        .ok_or_else(|| format!("no window title contains {title:?}"))?;

    let image = window.capture_image()?;
    println!("Before the restart: ok {:?}", image.dimensions());
    println!("Press Win+Ctrl+Shift+B, wait for the screen to come back, then press Enter.");
    io::stdin().read_line(&mut String::new())?;

    let start = Instant::now();
    let mut failures = 0;
    while start.elapsed() < LIMIT {
        let elapsed = start.elapsed().as_secs();
        match window.capture_image() {
            Ok(image) => {
                println!("{elapsed:>3}s ok {:?}", image.dimensions());
                println!("Capture works after the restart ({failures} failed first).");
                return Ok(());
            }
            Err(error) => {
                failures += 1;
                println!("{elapsed:>3}s failed: {error}");
            }
        }
        thread::sleep(INTERVAL);
    }
    Err(format!("capture still fails after {failures} attempt(s)").into())
}
