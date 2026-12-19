use std::{
    error::Error,
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};
use xcap::{FrameReceiver, Monitor, image::RgbaImage};

fn receive_frames(frames: &FrameReceiver, save_first: bool) -> Result<usize, Box<dyn Error>> {
    let first = frames.recv_timeout(Duration::from_secs(10))?;
    if save_first {
        let image = RgbaImage::from_raw(first.width, first.height, first.raw)
            .ok_or("invalid RGBA frame")?;
        std::fs::create_dir_all("target")?;
        image.save("target/monitor_recorded.png")?;
        println!("saved first frame: target/monitor_recorded.png");
    }

    // Static desktops may deliver only one frame.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut count = 1;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match frames.recv_timeout(remaining) {
            Ok(_) => count += 1,
            Err(RecvTimeoutError::Timeout) => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(count)
}

fn main() -> Result<(), Box<dyn Error>> {
    let monitor = Monitor::from_point(100, 100)?;
    let (recorder, frames) = monitor.video_recorder()?;
    for cycle in 1..=2 {
        recorder.start()?;
        let result = receive_frames(&frames, cycle == 1);
        let stopped = recorder.stop();
        let count = result?;
        stopped?;
        println!("recording {cycle}: received {count} frames");
    }
    Ok(())
}
