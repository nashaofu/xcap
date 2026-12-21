use std::error::Error;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() -> Result<(), Box<dyn Error>> {
    Err("HDR monitor capture is supported on macOS and Windows".into())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() -> Result<(), Box<dyn Error>> {
    use std::fs;
    use xcap::Monitor;

    let monitor = Monitor::all()?
        .into_iter()
        .find(|monitor| monitor.is_primary().unwrap_or(false))
        .ok_or("no primary monitor found")?;

    let output_dir = "target/hdr";
    fs::create_dir_all(output_dir)?;

    let image = monitor.capture_image_hdr()?;
    let raw_path = format!("{output_dir}/capture.scRGB");
    fs::write(&raw_path, image.as_bytes())?;

    let image_preview_path = format!("{output_dir}/capture-sdr-from-image.png");
    image.to_sdr().save(&image_preview_path)?;

    let capture = monitor.capture_image_hdr_with_preview()?;
    let preview_raw_path = format!("{output_dir}/capture-preview.scRGB");
    fs::write(&preview_raw_path, capture.hdr.as_bytes())?;

    let rgba_path = format!("{output_dir}/capture-sdr-rgba.png");
    capture.rgba.save(&rgba_path)?;

    let bgra_path = format!("{output_dir}/capture-sdr.bgra");
    fs::write(&bgra_path, &capture.bgra)?;

    println!(
        "Basic API: {}x{} HDR pixels (reference white: {:.1} nits, highlights: {}).\nscRGB data: {}\nSDR preview from HdrImage: {}\nPreview API: {}x{} HDR pixels (highlights: {}).\nscRGB data: {}\nSDR RGBA preview: {}\nSDR BGRA bytes: {}",
        image.width(),
        image.height(),
        image.reference_white_nits(),
        image.has_highlights(),
        raw_path,
        image_preview_path,
        capture.hdr.width(),
        capture.hdr.height(),
        capture.has_highlights,
        preview_raw_path,
        rgba_path,
        bgra_path,
    );

    Ok(())
}
