//! Exercise ScreenCaptureKit on a real display without saving captured pixels.

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("This example requires macOS and an active desktop session.");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::{sync::mpsc::TryRecvError, time::Duration};
    use xcap::{CaptureRegion, FrameBufferPool, Monitor, VideoRecorderOptions};

    let monitor = Monitor::all()?
        .into_iter()
        .find(|monitor| monitor.is_primary().unwrap_or(false))
        .ok_or("no primary display found")?;
    let pool = FrameBufferPool::new(2);
    let options = VideoRecorderOptions::default()
        .region(CaptureRegion {
            x: 0,
            y: 0,
            width: 320.min(monitor.width()?),
            height: 240.min(monitor.height()?),
        })
        .fps(15)
        .channel_capacity(1)
        .buffer_pool(pool.clone());
    let (recorder, frames) = monitor.video_recorder_with_options(options)?;

    let mut last_timestamp = None;
    for cycle in 1..=2 {
        recorder.start()?;
        recorder.start()?; // A repeated start should leave the current stream running.
        let frame = frames
            .recv_timeout(Duration::from_secs(5))
            .map_err(|error| {
                format!("cycle {cycle}: no ScreenCaptureKit frame received: {error}")
            })?;
        if frame.width == 0
            || frame.height == 0
            || frame.raw.len() != frame.width as usize * frame.height as usize * 4
        {
            return Err(format!("cycle {cycle}: invalid RGBA dimensions or buffer length").into());
        }
        if last_timestamp.is_some_and(|last| frame.timestamp <= last) {
            return Err("the restarted recorder did not yield a newer frame".into());
        }
        last_timestamp = Some(frame.timestamp);
        println!(
            "cycle {cycle}: received {}x{} RGBA at {:?}",
            frame.width, frame.height, frame.timestamp,
        );
        pool.recycle(frame.raw);

        recorder.stop()?;
        recorder.stop()?;
        if !matches!(frames.try_recv(), Err(TryRecvError::Empty)) {
            return Err(
                format!("cycle {cycle}: receiver should be open and empty after stop").into(),
            );
        }
    }

    println!("ScreenCaptureKit start, receive, stop, and restart passed");
    Ok(())
}
