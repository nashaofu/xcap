//! Manual check that monitor recording recovers after Windows removes the GPU device.
//!
//! Run on Windows with something moving on the primary monitor, such as a
//! playing video. WGC only delivers frames when the screen changes.
//!
//!     cargo run --example wgc_device_lost_record --features wgc
//!
//! When asked, press Win+Ctrl+Shift+B to restart the graphics driver, wait for
//! the screen to come back, then press Enter. If no frame arrives for 3
//! seconds, the example calls `start()`, and then `stop()` and `start()`. It
//! exits with success if a frame arrives within 30 seconds after the restart.
//!
//! Run it on an unfixed build too. There, frames don't come back, which shows
//! that the restart reached this process.

use std::{
    io,
    time::{Duration, Instant},
};

use xcap::{Monitor, VideoRecorder};

const STALL: Duration = Duration::from_secs(3);
const LIMIT: Duration = Duration::from_secs(30);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let monitor = Monitor::from_point(100, 100)?;
    let (recorder, frames) = monitor.video_recorder()?;
    recorder.start()?;
    frames
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "no frame before the restart; keep the screen changing")?;
    println!("Recording.");
    println!("Press Win+Ctrl+Shift+B, wait for the screen to come back, then press Enter.");
    io::stdin().read_line(&mut String::new())?;
    while frames.try_recv().is_ok() {}

    let start = Instant::now();
    let mut stalls = 0;
    while start.elapsed() < LIMIT {
        match frames.recv_timeout(STALL) {
            Ok(_) => {
                println!("{:>3}s frames resumed", start.elapsed().as_secs());
                recorder.stop()?;
                return Ok(());
            }
            Err(_) => {
                stalls += 1;
                println!("{:>3}s no frames", start.elapsed().as_secs());
                restart(&recorder, stalls);
            }
        }
    }

    recorder.stop()?;
    Err("frames did not resume within 30 seconds".into())
}

fn restart(recorder: &VideoRecorder, stalls: u32) {
    if stalls == 1 {
        println!("start() -> {:?}", recorder.start());
        return;
    }
    println!("stop() -> {:?}", recorder.stop());
    println!("start() -> {:?}", recorder.start());
}
