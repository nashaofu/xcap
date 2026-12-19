use image::RgbaImage;
use xcb::{
    Connection,
    x::{Drawable, GetImage, ImageFormat, ImageOrder, Window},
};

use crate::error::{XCapError, XCapResult};

use super::{
    connection::get_current_screen_buf,
    monitor::{XorgMonitor, logical_axis},
};

fn get_pixel8_rgba(bytes: &[u8], index: usize, _: ImageOrder) -> (u8, u8, u8, u8) {
    let pixel = bytes[index];
    let r = (pixel >> 6) as f32 / 3.0 * 255.0;
    let g = ((pixel >> 2) & 7) as f32 / 7.0 * 255.0;
    let b = (pixel & 3) as f32 / 3.0 * 255.0;

    (r as u8, g as u8, b as u8, 255)
}

fn get_pixel16_rgba(bytes: &[u8], index: usize, bit_order: ImageOrder) -> (u8, u8, u8, u8) {
    let pixel = if bit_order == ImageOrder::LsbFirst {
        bytes[index] as u16 | ((bytes[index + 1] as u16) << 8)
    } else {
        ((bytes[index] as u16) << 8) | bytes[index + 1] as u16
    };

    let r = (pixel >> 11) as f32 / 31.0 * 255.0;
    let g = ((pixel >> 5) & 63) as f32 / 63.0 * 255.0;
    let b = (pixel & 31) as f32 / 31.0 * 255.0;

    (r as u8, g as u8, b as u8, 255)
}

fn get_pixel24_32_rgba(bytes: &[u8], index: usize, bit_order: ImageOrder) -> (u8, u8, u8, u8) {
    if bit_order == ImageOrder::LsbFirst {
        (bytes[index + 2], bytes[index + 1], bytes[index], 255)
    } else {
        (bytes[index], bytes[index + 1], bytes[index + 2], 255)
    }
}

pub fn xorg_capture(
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

    let bytes_per_pixel = match (depth, pixmap_format.bits_per_pixel()) {
        (8, 8) => 1,
        (16, 16) => 2,
        (24, 24) => 3,
        (24 | 32, 32) => 4,
        _ => {
            return Err(XCapError::new(format!(
                "Unsupported X11 pixel format for depth {depth}"
            )));
        }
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
    let get_pixel_rgba: fn(&[u8], usize, ImageOrder) -> (u8, u8, u8, u8) = match depth {
        8 => get_pixel8_rgba,
        16 => get_pixel16_rgba,
        _ => get_pixel24_32_rgba,
    };
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len).map_err(XCapError::new)?;
    for row in bytes[..length].chunks_exact(stride) {
        for x in 0..width as usize {
            let offset = x * bytes_per_pixel
                + usize::from(bytes_per_pixel == 4 && bit_order == ImageOrder::MsbFirst);
            let (r, g, b, a) = get_pixel_rgba(row, offset, bit_order);
            rgba.extend_from_slice(&[r, g, b, a]);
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
    monitor: &XorgMonitor,
    region: Option<[u32; 4]>,
) -> XCapResult<RgbaImage> {
    let info = monitor.info()?;
    let screen = get_current_screen_buf()?;
    let (x, y, width, height) = if let Some([x, y, width, height]) = region {
        let scale = XorgMonitor::scale();
        let (x, width) = physical_axis(x, width, info.x(), info.width(), scale)?;
        let (y, height) = physical_axis(y, height, info.y(), info.height(), scale)?;
        (x, y, width, height)
    } else {
        (0, 0, info.width().into(), info.height().into())
    };
    xorg_capture(
        screen.root(),
        i32::from(info.x()) + x,
        i32::from(info.y()) + y,
        width,
        height,
    )
}
