use std::{error::Error, fs};

use xcap::Monitor;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() -> Result<(), Box<dyn Error>> {
    Err("HDR monitor capture is supported on macOS and Windows".into())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() -> Result<(), Box<dyn Error>> {
    let monitor = Monitor::all()?
        .into_iter()
        .find(|monitor| monitor.is_primary().unwrap_or(false))
        .ok_or("no primary monitor found")?;

    let image = monitor.capture_image_hdr()?;
    let output_dir = "target/hdr";
    fs::create_dir_all(output_dir)?;

    let raw_path = format!("{output_dir}/capture.scRGB");
    fs::write(&raw_path, image.as_bytes())?;

    let preview_path = format!("{output_dir}/capture-sdr.png");
    image.to_sdr().save(&preview_path)?;

    println!(
        "Captured {}x{} HDR pixels (reference white: {:.1} nits, highlights: {}).\nscRGB data: {}\nSDR preview: {}",
        image.width(),
        image.height(),
        image.reference_white_nits(),
        image.has_highlights(),
        raw_path,
        preview_path,
    );

    Ok(())
}
