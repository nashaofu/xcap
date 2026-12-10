//! Record a region to an H.264 MP4 using FFmpeg and verify recorder restart.

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() -> std::process::ExitCode {
    eprintln!("This example requires video recorder options, supported on macOS and Windows.");
    std::process::ExitCode::FAILURE
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::{
        fs,
        io::Write,
        path::PathBuf,
        process::{Command, Stdio},
        sync::mpsc::{RecvTimeoutError, TryRecvError},
        time::{Duration, Instant},
    };
    use xcap::{CaptureRegion, FrameBufferPool, Monitor, VideoRecorderOptions};

    const FPS: u32 = 15;
    const FRAME_COUNT: u32 = 3 * FPS;

    let mut args = std::env::args_os().skip(1).peekable();
    let require_live_frames = args.next_if(|arg| arg == "--require-live-frames").is_some();
    let output = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/examples/monitor_record_smoke.mp4"));
    if args.next().is_some() {
        return Err("usage: monitor_record_smoke [--require-live-frames] [output.mp4]".into());
    }
    if output.exists() {
        return Err(format!("output already exists: {}", output.display()).into());
    }
    if let Some(parent) = output.parent().filter(|path| !path.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }

    let output = std::path::absolute(output)?;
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
        .fps(FPS)
        .channel_capacity(1)
        .buffer_pool(pool.clone());
    let (recorder, frames) = monitor.video_recorder_with_options(options)?;

    recorder.start()?;
    recorder.start()?;
    let next_frame = || {
        frames
            .recv_timeout(Duration::from_secs(5))
            .map_err(|error| match error {
                RecvTimeoutError::Timeout => {
                    "timed out waiting for a frame; try moving a window on the primary display"
                }
                RecvTimeoutError::Disconnected => "the capture frame stream disconnected",
            })
    };
    let first = next_frame()?;
    let (width, height) = (first.width, first.height);
    let frame_len = width as usize * height as usize * 4;
    if width < 2 || height < 2 || first.raw.len() != frame_len {
        return Err("invalid RGBA frame from the recorder".into());
    }

    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let staging_dir = output.with_file_name(format!(".xcap-smoke-{}-{run_id}", std::process::id()));
    fs::create_dir(&staging_dir)?;
    let staging_dir = scopeguard::guard(staging_dir, |dir| {
        let _ = fs::remove_file(dir.join("capture.mp4"));
        let _ = fs::remove_dir(dir);
    });
    let staged_output = staging_dir.join("capture.mp4");

    let encoder = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-n", "-f", "rawvideo"])
        .args(["-pixel_format", "rgba", "-video_size"])
        .arg(format!("{width}x{height}"))
        .arg("-framerate")
        .arg(FPS.to_string())
        .args([
            "-i",
            "pipe:0",
            "-an",
            "-vf",
            "pad=ceil(iw/2)*2:ceil(ih/2)*2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ])
        .arg(&staged_output)
        .stdin(Stdio::piped())
        .spawn();
    let mut encoder = match encoder {
        Ok(encoder) => encoder,
        Err(error) => {
            let _ = recorder.stop();
            if error.kind() == std::io::ErrorKind::NotFound {
                return Err(
                    "FFmpeg is required; install a build with libx264 and put it on PATH".into(),
                );
            }
            return Err(error.into());
        }
    };
    let mut input = encoder.stdin.take().expect("encoder stdin is piped");

    let recording = (|| -> Result<_, Box<dyn std::error::Error>> {
        let started = Instant::now();
        let mut latest = first;
        let mut captured = 1;
        let mut pixels_changed = false;
        for slot in 0..FRAME_COUNT {
            let offset = Duration::from_secs_f64(f64::from(slot) / f64::from(FPS));
            while let Some(remaining) = offset.checked_sub(started.elapsed()) {
                let frame = match frames.recv_timeout(remaining) {
                    Ok(frame) => frame,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(error) => return Err(error.into()),
                };
                if (frame.width, frame.height) != (width, height) || frame.raw.len() != frame_len {
                    return Err("frame dimensions changed during recording".into());
                }
                if require_live_frames && frame.timestamp <= latest.timestamp {
                    return Err("capture frame timestamps did not advance".into());
                }
                if require_live_frames && !pixels_changed && frame.raw != latest.raw {
                    pixels_changed = true;
                }
                captured += 1;
                pool.recycle(std::mem::replace(&mut latest, frame).raw);
            }
            // Rawvideo has a fixed cadence. Repeat the last image if the desktop is idle.
            input.write_all(&latest.raw)?;
        }

        let last_timestamp = latest.timestamp;
        pool.recycle(latest.raw);
        Ok((last_timestamp, captured, pixels_changed))
    })();
    drop(input);
    let stopped = recorder.stop();
    if recording.is_err() {
        let _ = encoder.kill();
    }
    let status = encoder.wait()?;
    let (last_timestamp, captured, pixels_changed) = recording?;
    stopped?;
    if !status.success() {
        return Err(format!("MP4 encoder exited with {status}").into());
    }
    if require_live_frames && captured < 2 {
        return Err("capture did not advance; keep the recorded region moving".into());
    }
    if require_live_frames && !pixels_changed {
        return Err("captured pixels did not change; keep the recorded region moving".into());
    }

    recorder.stop()?;
    if !matches!(frames.try_recv(), Err(TryRecvError::Empty)) {
        return Err("receiver should be open and empty after stop".into());
    }
    recorder.start()?;
    let restarted = next_frame();
    recorder.stop()?;
    if restarted?.timestamp <= last_timestamp {
        return Err("the restarted recorder did not yield a newer frame".into());
    }

    publish(&staged_output, &output)?;

    println!("Encoded {FRAME_COUNT} frames to {}", output.display());
    println!("Received {captured} capture frames before restart");
    println!("Recorder restart check passed");
    Ok(())
}

#[cfg(target_os = "macos")]
fn publish(staged: &std::path::Path, output: &std::path::Path) -> std::io::Result<()> {
    std::fs::hard_link(staged, output)
}

#[cfg(target_os = "windows")]
fn publish(
    staged: &std::path::Path,
    output: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::{fs, io};
    use widestring::U16CString;
    use windows::{Win32::Storage::FileSystem::MoveFileW, core::PCWSTR};

    let output_name = output
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "output must name a file"))?;
    let output_dir = output.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "output must have a parent directory",
        )
    })?;
    // On Windows, canonicalize returns extended-length paths. Resolve the
    // destination directory because the final file may not exist yet.
    let staged = U16CString::from_os_str(fs::canonicalize(staged)?)?;
    let output = U16CString::from_os_str(fs::canonicalize(output_dir)?.join(output_name))?;
    // SAFETY: Both pointers refer to NUL-terminated strings alive through the call.
    // The staging directory is beside the output, so MoveFileW renames within
    // the same volume and fails if the destination already exists.
    unsafe { MoveFileW(PCWSTR(staged.as_ptr()), PCWSTR(output.as_ptr()))? };
    Ok(())
}
