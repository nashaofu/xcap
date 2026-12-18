//! Manual check that monitor recording recovers after Windows removes the GPU device.
//!
//! Run on Windows with something moving on the primary monitor, such as a
//! playing video. WGC only delivers frames when the screen changes.
//!
//!     cargo run --example wgc_device_lost_record --features wgc
//!
//! After frames start, press Win+Ctrl+Shift+B to restart the graphics driver.
//! When frames stop for 3 seconds, the example calls `start()`, and then
//! `stop()` and `start()` if frames still don't arrive. It exits with success
//! when frames arrive after a restart, and with an error after 2 minutes.

use std::time::{Duration, Instant};

use xcap::{Monitor, VideoRecorder};

const STALL: Duration = Duration::from_secs(3);
const LIMIT: Duration = Duration::from_secs(120);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let monitor = Monitor::from_point(100, 100)?;
    let (recorder, frames) = monitor.video_recorder()?;
    recorder.start()?;
    println!("Recording. Press Win+Ctrl+Shift+B after frames start.");

    let start = Instant::now();
    let mut received = 0;
    let mut restarted = false;
    let mut stalls = 0;
    while start.elapsed() < LIMIT {
        match frames.recv_timeout(STALL) {
            Ok(_) if restarted => {
                println!(
                    "{:>3}s frames resumed after the restart",
                    start.elapsed().as_secs()
                );
                recorder.stop()?;
                return Ok(());
            }
            Ok(_) => {
                received += 1;
                if received == 1 {
                    println!("{:>3}s first frame", start.elapsed().as_secs());
                }
            }
            Err(_) if received == 0 => println!("No frames yet; keep the screen changing."),
            Err(_) => {
                stalls += 1;
                restarted = true;
                println!("{:>3}s frames stopped", start.elapsed().as_secs());
                restart(&recorder, stalls)?;
            }
        }
    }

    recorder.stop()?;
    Err("frames did not resume within 2 minutes".into())
}

fn restart(recorder: &VideoRecorder, stalls: u32) -> Result<(), Box<dyn std::error::Error>> {
    if stalls == 1 {
        let result = recorder.start();
        println!("start() -> {result:?}");
        return Ok(());
    }
    let stopped = recorder.stop();
    println!("stop() -> {stopped:?}");
    let started = recorder.start();
    println!("start() -> {started:?}");
    Ok(())
}
