use image::RgbaImage;
use xcb::{
    Connection,
    x::{
        Drawable, GetImage, GetWindowAttributes, ImageFormat, ImageOrder, QueryColors, VisualClass,
        Window,
    },
};

use crate::error::{XCapError, XCapResult};

use super::monitor::{X11Monitor, logical_axis};

fn color_component(pixel: u32, mask: u32) -> u8 {
    let shift = mask.trailing_zeros();
    let value = u64::from((pixel & mask) >> shift);
    let max = u64::from(mask >> shift);
    ((value * 255 + max / 2) / max) as u8
}

/// Shifts of the red, green and blue channels when each is exactly 8 bits wide.
/// Such channels need no scaling, so the division in `color_component` can be skipped.
fn byte_channel_shifts(masks: [u32; 3]) -> Option<[u32; 3]> {
    masks
        .iter()
        .all(|&mask| mask != 0 && mask >> mask.trailing_zeros() == 0xff)
        .then(|| masks.map(u32::trailing_zeros))
}

fn append_byte_channel_row(rgba: &mut Vec<u8>, row: &[u8], shifts: [u32; 3]) {
    let start = rgba.len();
    rgba.resize(start + row.len(), 255);
    let (outputs, _) = rgba[start..].as_chunks_mut::<4>();
    let (inputs, _) = row.as_chunks::<4>();
    for (output, input) in outputs.iter_mut().zip(inputs) {
        let pixel = u32::from_le_bytes(*input);
        let [r, g, b] = shifts.map(|shift| (pixel >> shift) as u8);
        *output = [r, g, b, 255];
    }
}

pub fn x11_capture(
    window: Window,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> XCapResult<RgbaImage> {
    let (conn, _) = Connection::connect(None)?;
    capture_on(&conn, window, x, y, width, height)
}

pub(super) fn capture_on(
    conn: &Connection,
    window: Window,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> XCapResult<RgbaImage> {
    let setup = conn.get_setup();

    let invalid_geometry = |_| XCapError::new("Capture geometry is outside the X11 protocol range");
    let x = i16::try_from(x).map_err(invalid_geometry)?;
    let y = i16::try_from(y).map_err(invalid_geometry)?;
    let capture_width = u16::try_from(width).map_err(invalid_geometry)?;
    let capture_height = u16::try_from(height).map_err(invalid_geometry)?;
    if width == 0 || height == 0 {
        return Err(XCapError::new("X11 capture dimensions must be positive"));
    }
    let get_image_cookie = conn.send_request(&GetImage {
        format: ImageFormat::ZPixmap,
        drawable: Drawable::Window(window),
        x,
        y,
        width: capture_width,
        height: capture_height,
        plane_mask: u32::MAX,
    });

    let get_image_reply = conn.wait_for_reply(get_image_cookie)?;
    let bytes = get_image_reply.data();
    let depth = get_image_reply.depth();

    let pixmap_format = setup
        .pixmap_formats()
        .iter()
        .find(|item| item.depth() == depth)
        .ok_or(XCapError::new("Not found pixmap format"))?;

    let bytes_per_pixel = match pixmap_format.bits_per_pixel() {
        bits @ (8 | 16 | 24 | 32) => usize::from(bits / 8),
        _ => return Err(XCapError::NotSupported),
    };
    let visual = setup
        .roots()
        .flat_map(|screen| screen.allowed_depths())
        .flat_map(|depth| depth.visuals())
        .find(|visual| visual.visual_id() == get_image_reply.visual())
        .ok_or_else(|| XCapError::new("Missing X11 image visual"))?;
    let masks = [visual.red_mask(), visual.green_mask(), visual.blue_mask()];
    let palette = if visual.class() == VisualClass::TrueColor {
        if masks.contains(&0) {
            return Err(XCapError::NotSupported);
        }
        None
    } else if bytes_per_pixel == 1 && depth <= 8 {
        let attributes = conn.wait_for_reply(conn.send_request(&GetWindowAttributes { window }))?;
        let pixels: Vec<_> = (0..1_u32 << depth).collect();
        let reply = conn.wait_for_reply(conn.send_request(&QueryColors {
            cmap: attributes.colormap(),
            pixels: &pixels,
        }))?;
        let colors: Vec<_> = reply
            .colors()
            .iter()
            .map(|color| [color.red(), color.green(), color.blue()].map(|value| (value >> 8) as u8))
            .collect();
        Some(colors)
    } else {
        return Err(XCapError::NotSupported);
    };
    let bit_order = setup.image_byte_order();
    let scanline_pad = usize::from(pixmap_format.scanline_pad()) / 8;
    if scanline_pad == 0 {
        return Err(XCapError::new("Invalid X11 scanline padding"));
    }
    let stride = (width as usize * bytes_per_pixel).div_ceil(scanline_pad) * scanline_pad;
    let length = stride
        .checked_mul(height as usize)
        .filter(|&len| len <= bytes.len())
        .ok_or_else(|| XCapError::new("Incomplete X11 image data"))?;
    let rgba_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| XCapError::new("X11 image size overflow"))?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len).map_err(XCapError::new)?;
    let byte_shifts =
        if palette.is_none() && bytes_per_pixel == 4 && bit_order == ImageOrder::LsbFirst {
            byte_channel_shifts(masks)
        } else {
            None
        };
    for row in bytes[..length].chunks_exact(stride) {
        let row = &row[..width as usize * bytes_per_pixel];
        if let Some(shifts) = byte_shifts {
            append_byte_channel_row(&mut rgba, row, shifts);
            continue;
        }
        for bytes in row.chunks_exact(bytes_per_pixel) {
            if let Some(colors) = &palette {
                let [r, g, b] = *colors
                    .get(usize::from(bytes[0]))
                    .ok_or_else(|| XCapError::new("Missing X11 colormap entry"))?;
                rgba.extend_from_slice(&[r, g, b, 255]);
                continue;
            }
            let mut pixel = [0; 4];
            let value = if bit_order == ImageOrder::LsbFirst {
                pixel[..bytes_per_pixel].copy_from_slice(bytes);
                u32::from_le_bytes(pixel)
            } else {
                pixel[4 - bytes_per_pixel..].copy_from_slice(bytes);
                u32::from_be_bytes(pixel)
            };
            let [r, g, b] = masks.map(|mask| color_component(value, mask));
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }

    RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| XCapError::new("RgbaImage::from_raw failed"))
}

// Map shared edges identically and include any remainder at the monitor boundary.
fn physical_axis(
    start: u32,
    length: u32,
    origin: i16,
    pixels: u16,
    scale: f64,
) -> XCapResult<(i32, u32)> {
    let logical = logical_axis(origin, pixels, scale).1;
    let invalid = || XCapError::InvalidCaptureRegion("Invalid X11 region after scaling".into());
    let end = start
        .checked_add(length)
        .filter(|&v| v <= logical)
        .ok_or_else(invalid)?;
    if logical == 0 || length == 0 {
        return Err(invalid());
    }
    // Below 100% adjacent logical units can share a physical pixel. Cover
    // every intersected pixel, including a fractional first or last one.
    if logical > u32::from(pixels) {
        let pixels = u64::from(pixels);
        let logical = u64::from(logical);
        let left = u64::from(start) * pixels / logical;
        let right = (u64::from(end) * pixels).div_ceil(logical);
        return Ok((left as i32, (right - left) as u32));
    }
    // Map both endpoints against the actual extent. The logical width may
    // differ by one between adjacent monitors with identical pixel widths.
    let edge = |v: u32| {
        ((u64::from(v) * u64::from(pixels) + u64::from(logical) / 2) / u64::from(logical)) as u32
    };
    let left = edge(start);
    let right = edge(end);
    if right <= left || right > u32::from(pixels) {
        return Err(invalid());
    }
    Ok((left as i32, right - left))
}

#[test]
fn byte_channels_match_the_scaled_conversion() {
    let pixels = [0, 0x0012_3456, 0x80ff_7f01, 0xfedc_ba98, u32::MAX];
    let row: Vec<_> = pixels
        .iter()
        .flat_map(|pixel| pixel.to_le_bytes())
        .collect();
    for masks in [
        [0x00ff_0000, 0x0000_ff00, 0x0000_00ff],
        [0x0000_00ff, 0x0000_ff00, 0x00ff_0000],
        [0xff00_0000, 0x00ff_0000, 0x0000_ff00],
    ] {
        let expected: Vec<_> = pixels
            .iter()
            .flat_map(|&pixel| {
                let [r, g, b] = masks.map(|mask| color_component(pixel, mask));
                [r, g, b, 255]
            })
            .collect();
        // An earlier row must stay as it is.
        let mut rgba = vec![1, 2, 3, 4];
        append_byte_channel_row(&mut rgba, &row, byte_channel_shifts(masks).unwrap());
        assert_eq!(rgba[..4], [1, 2, 3, 4]);
        assert_eq!(rgba[4..], expected);
    }
}

#[test]
fn other_channel_widths_keep_the_scaled_conversion() {
    // 30-bit colour, RGB565 and a missing channel.
    for masks in [
        [0x3ff0_0000, 0x000f_fc00, 0x0000_03ff],
        [0xf800, 0x07e0, 0x001f],
        [0x00ff_0000, 0x0000_ff00, 0],
    ] {
        assert_eq!(byte_channel_shifts(masks), None);
    }
}

#[test]
fn scales_shared_edges_and_full_extent() {
    assert_eq!(physical_axis(0, 1200, 0, 1920, 1.6).unwrap(), (0, 1920));
    assert_eq!(physical_axis(0, 1920, 0, 3840, 2.0).unwrap(), (0, 3840));
    assert_eq!(physical_axis(1, 2, 0, 10, 1.5).unwrap(), (2, 3));
    assert_eq!(physical_axis(3, 3, 0, 10, 1.5).unwrap(), (5, 5));
    assert!(physical_axis(3, 4, 0, 10, 1.5).is_err());
    assert!(physical_axis(u32::MAX, 2, 0, 10, 1.5).is_err());
}

#[test]
fn fractional_monitors_share_edges_and_capture_all_pixels() {
    let mut previous_end = None;
    for origin in [-1366, 0, 1366, 2732] {
        let (left, width) = logical_axis(origin, 1366, 1.5);
        if let Some(end) = previous_end {
            assert_eq!(left, end);
        }
        previous_end = Some(left + width as i32);
        assert_eq!(
            physical_axis(0, width, origin, 1366, 1.5).unwrap(),
            (0, 1366)
        );
        let (start, len) = physical_axis(width - 1, 1, origin, 1366, 1.5).unwrap();
        assert_eq!(start as u32 + len, 1366);
        assert!(physical_axis(width, 1, origin, 1366, 1.5).is_err());
    }
}

#[test]
fn sub_unity_scale_covers_every_logical_unit() {
    for scale in [0.75, 0.9375] {
        for origin in [-1920, 0, 1920] {
            let logical = logical_axis(origin, 1920, scale).1;
            for x in 0..logical {
                let (left, width) = physical_axis(x, 1, origin, 1920, scale).unwrap();
                assert!(width > 0 && left >= 0 && left as u32 + width <= 1920);
            }
            assert_eq!(
                physical_axis(0, logical, origin, 1920, scale).unwrap(),
                (0, 1920)
            );
            assert!(physical_axis(logical, 1, origin, 1920, scale).is_err());
            assert!(physical_axis(0, 0, origin, 1920, scale).is_err());
        }
    }
    assert_eq!(physical_axis(2, 1, 0, 1920, 0.75).unwrap(), (1, 2));
}

pub(crate) fn capture_monitor(
    monitor: &X11Monitor,
    region: Option<[u32; 4]>,
) -> XCapResult<RgbaImage> {
    let info = monitor.info()?;
    let (x, y, width, height) = if let Some([x, y, width, height]) = region {
        let scale = monitor.scale();
        let (x, width) = physical_axis(x, width, info.x(), info.width(), scale)?;
        let (y, height) = physical_axis(y, height, info.y(), info.height(), scale)?;
        (x, y, width, height)
    } else {
        (0, 0, info.width().into(), info.height().into())
    };
    x11_capture(
        monitor.root,
        i32::from(info.x()) + x,
        i32::from(info.y()) + y,
        width,
        height,
    )
}
