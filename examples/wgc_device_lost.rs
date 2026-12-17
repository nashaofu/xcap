//! Manual check that window capture recovers after Windows removes the GPU device.
//!
//! Run on Windows with a visible window whose title contains TITLE:
//!
//!     cargo run --example wgc_device_lost --features wgc -- "TITLE"
//!
//! While it captures every 2 seconds, press Win+Ctrl+Shift+B to restart the
//! graphics driver. The example exits with success after a failed capture is
//! followed by a successful one, and with an error after 2 minutes otherwise.

use std::{
    thread,
    time::{Duration, Instant},
};

use xcap::Window;

const INTERVAL: Duration = Duration::from_secs(2);
const LIMIT: Duration = Duration::from_secs(120);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let title = std::env::args()
        .nth(1)
        .ok_or("usage: wgc_device_lost <window title substring>")?;
    let window = Window::all()?
        .into_iter()
        .find(|window| window.title().is_ok_and(|text| text.contains(&title)))
        .ok_or_else(|| format!("no window title contains {title:?}"))?;
    println!(
        "Capturing {:?}. Press Win+Ctrl+Shift+B now.",
        window.title()?
    );

    let start = Instant::now();
    let mut failures = 0;
    while start.elapsed() < LIMIT {
        let elapsed = start.elapsed().as_secs();
        match window.capture_image() {
            Ok(image) if failures > 0 => {
                println!("{elapsed:>3}s ok {:?}", image.dimensions());
                println!("Recovered after {failures} failed capture(s).");
                return Ok(());
            }
            Ok(image) => println!("{elapsed:>3}s ok {:?}", image.dimensions()),
            Err(error) => {
                failures += 1;
                println!("{elapsed:>3}s failed: {error}");
            }
        }
        thread::sleep(INTERVAL);
    }

    if failures == 0 {
        Err("no capture failed; the driver restart did not reach this process".into())
    } else {
        Err(format!("still failing after {failures} attempt(s)").into())
    }
}
