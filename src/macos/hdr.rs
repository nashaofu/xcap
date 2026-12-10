//! HDR display capture through ScreenCaptureKit.
//!
//! The synchronous CoreGraphics grabs used for the normal freeze cannot see
//! extended-range pixels. macOS 15 introduced HDR screenshots through
//! `SCScreenshotManager` with an `SCStreamConfiguration` HDR preset. The API is
//! limited to Apple Silicon; below macOS 15 the caller keeps the 8-bit path.

use std::sync::{OnceLock, mpsc::sync_channel};
use std::time::Duration;

use block2::RcBlock;
use image::RgbaImage;
use objc2::{AnyThread, rc::Retained};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorSpace, CGDataProvider, CGDirectDisplayID, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGImageComponentInfo, CGImagePixelFormatInfo,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
    SCStreamConfigurationPreset,
};

use crate::{
    HdrCapture, HdrImage,
    error::{XCapError, XCapResult},
    hdr_image::{f16_to_f32, f32_to_f16_bits, srgb_encode_table},
};

/// How long to wait for the screenshot completion handler.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(5);

struct HdrDecode {
    hdr: HdrImage,
    rgba: Option<RgbaImage>,
    bgra: Option<Vec<u8>>,
    has_highlights: bool,
}

/// Whether this Mac can capture HDR screenshots and streams.
pub fn supported() -> bool {
    cfg!(target_arch = "aarch64") && objc2::available!(macos = 15.0)
}

fn error_message(error: &NSError) -> String {
    error.localizedDescription().to_string()
}

fn shareable_content() -> XCapResult<Retained<SCShareableContent>> {
    let (tx, rx) = sync_channel::<Result<Retained<SCShareableContent>, String>>(1);
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let result = if !error.is_null() {
                Err(error_message(unsafe { &*error }))
            } else if content.is_null() {
                Err("ScreenCaptureKit returned no shareable content".into())
            } else {
                Ok(unsafe { Retained::retain(content) }.expect("shareable content is not null"))
            };
            let _ = tx.send(result);
        },
    );
    // Same narrow enumeration as the video recorder: only `displays()` is
    // used here, but the full window list still costs ~15 ms to marshal.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &handler,
        )
    };

    match rx.recv_timeout(CAPTURE_TIMEOUT) {
        Ok(Ok(content)) => Ok(content),
        Ok(Err(message)) => Err(XCapError::new(message)),
        Err(_) => Err(XCapError::new(
            "ScreenCaptureKit did not return shareable content in time",
        )),
    }
}

pub fn capture(
    display_id: CGDirectDisplayID,
    width: usize,
    height: usize,
) -> XCapResult<HdrCapture> {
    capture_impl::<true>(display_id, width, height).map(|decoded| HdrCapture {
        hdr: decoded.hdr,
        rgba: decoded.rgba.expect("HDR preview conversion enabled"),
        bgra: decoded.bgra.expect("HDR preview conversion enabled"),
        has_highlights: decoded.has_highlights,
    })
}

pub(super) fn capture_without_preview(
    display_id: CGDirectDisplayID,
    width: usize,
    height: usize,
) -> XCapResult<HdrImage> {
    capture_impl::<false>(display_id, width, height).map(|decoded| decoded.hdr)
}

fn capture_impl<const PREVIEW: bool>(
    display_id: CGDirectDisplayID,
    width: usize,
    height: usize,
) -> XCapResult<HdrDecode> {
    if !supported() {
        log::info!("xcap macOS HDR: screenshot unsupported (need aarch64 + macOS 15+)");
        return Err(XCapError::NotSupported);
    }
    let content = shareable_content()?;
    let display = unsafe {
        content
            .displays()
            .iter()
            .find(|display| display.displayID() == display_id)
            .ok_or_else(|| XCapError::new("no shareable display with the requested id"))?
    };
    log::info!(
        "xcap macOS HDR: display {display_id}, output={width}x{height}px preset=captureHDRScreenshotLocalDisplay showsCursor=false"
    );

    let (tx, rx) = sync_channel::<Result<HdrDecode, XCapError>>(1);
    let handler = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
        let result = if !error.is_null() {
            let msg = error_message(unsafe { &*error });
            log::warn!("xcap macOS HDR: completion error: {msg}");
            Err(XCapError::new(msg))
        } else if image.is_null() {
            log::warn!("xcap macOS HDR: completion returned no image");
            Err(XCapError::new("ScreenCaptureKit returned no screenshot"))
        } else {
            let image = unsafe { Retained::retain(image) }.expect("screenshot image is not null");
            let image_width = CGImage::width(Some(&image));
            let image_height = CGImage::height(Some(&image));
            log::info!(
                "xcap macOS HDR: image={image_width}x{image_height} bits_per_component={} bits_per_pixel={}",
                CGImage::bits_per_component(Some(&image)),
                CGImage::bits_per_pixel(Some(&image))
            );
            if image_width != width || image_height != height {
                log::warn!(
                    "xcap macOS HDR: requested {width}x{height}px but received {image_width}x{image_height}px"
                );
                Err(XCapError::new(format!(
                    "HDR screenshot size mismatch: requested {width}x{height}, received {image_width}x{image_height}"
                )))
            } else if CGImage::bits_per_component(Some(&image)) != 16
                || CGImage::bits_per_pixel(Some(&image)) != 64
            {
                log::info!("xcap macOS HDR: screenshot returned SDR pixels -> NotSupported");
                Err(XCapError::NotSupported)
            } else {
                hdr_from_cg_image::<PREVIEW>(&image).map_err(XCapError::new)
            }
        };
        let _ = tx.send(result);
    });

    unsafe {
        let filter = SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            &display,
            &NSArray::new(),
        );
        let configuration = SCStreamConfiguration::streamConfigurationWithPreset(
            SCStreamConfigurationPreset::CaptureHDRScreenshotLocalDisplay,
        );
        configuration.setWidth(width as _);
        configuration.setHeight(height as _);
        configuration.setShowsCursor(false);
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
            &filter,
            &configuration,
            Some(&handler),
        );
    }

    match rx.recv_timeout(CAPTURE_TIMEOUT) {
        Ok(result) => result,
        Err(_) => Err(XCapError::new(
            "ScreenCaptureKit did not return an HDR screenshot in time",
        )),
    }
}

#[derive(Clone, Copy)]
struct HalfFloatLayout {
    rgb_offset: usize,
    big_endian: bool,
    premultiplied: bool,
}

impl HalfFloatLayout {
    fn from_bitmap_info(info: CGBitmapInfo) -> Result<Self, String> {
        let unsupported = || {
            format!(
                "unsupported HDR screenshot bitmap layout: {:#010x}",
                info.bits()
            )
        };
        if (info & CGBitmapInfo::ComponentInfoMask).bits() != CGImageComponentInfo::Float.0
            || (info & CGBitmapInfo::PixelFormatInfoMask).bits() != CGImagePixelFormatInfo::Packed.0
        {
            return Err(unsupported());
        }

        let alpha = CGImageAlphaInfo((info & CGBitmapInfo::AlphaInfoMask).bits());
        let rgb_offset = match alpha {
            CGImageAlphaInfo::PremultipliedLast
            | CGImageAlphaInfo::Last
            | CGImageAlphaInfo::NoneSkipLast => 0,
            CGImageAlphaInfo::PremultipliedFirst
            | CGImageAlphaInfo::First
            | CGImageAlphaInfo::NoneSkipFirst => 2,
            _ => return Err(unsupported()),
        };
        let big_endian = match CGImageByteOrderInfo((info & CGBitmapInfo::ByteOrderInfoMask).bits())
        {
            CGImageByteOrderInfo::Order16Little => false,
            CGImageByteOrderInfo::Order16Big => true,
            _ => return Err(unsupported()),
        };
        Ok(Self {
            rgb_offset,
            big_endian,
            premultiplied: matches!(
                alpha,
                CGImageAlphaInfo::PremultipliedFirst | CGImageAlphaInfo::PremultipliedLast
            ),
        })
    }

    fn read_sample(self, pixel: &[u8; 8], offset: usize) -> u16 {
        let bytes = [pixel[offset], pixel[offset + 1]];
        if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        }
    }
}

/// Decode a half-float screenshot, optionally producing SDR previews in the same pass.
fn hdr_from_cg_image<const PREVIEW: bool>(image: &CGImage) -> Result<HdrDecode, String> {
    let width = CGImage::width(Some(image));
    let height = CGImage::height(Some(image));
    let stride = CGImage::bytes_per_row(Some(image));
    let bits_per_component = CGImage::bits_per_component(Some(image));
    let bits_per_pixel = CGImage::bits_per_pixel(Some(image));
    if width == 0 || height == 0 {
        return Err("ScreenCaptureKit returned an empty HDR image".into());
    }
    if bits_per_component != 16 || bits_per_pixel != 64 {
        return Err(format!(
            "unexpected HDR screenshot layout: {bits_per_component} bits per component, {bits_per_pixel} bits per pixel"
        ));
    }
    let layout = HalfFloatLayout::from_bitmap_info(CGImage::bitmap_info(Some(image)))?;
    let Some(row_bytes) = width.checked_mul(8) else {
        return Err(format!("HDR screenshot width {width} overflows row size"));
    };
    if stride < row_bytes {
        return Err(format!(
            "HDR screenshot stride {stride} is too small for {width} pixels"
        ));
    }

    let provider = CGImage::data_provider(Some(image))
        .ok_or_else(|| "HDR screenshot has no data provider".to_string())?;
    let data = CGDataProvider::data(Some(&provider))
        .ok_or_else(|| "HDR screenshot has no data".to_string())?;
    let len = data.length() as usize;
    let Some(min_len) = (height - 1)
        .checked_mul(stride)
        .and_then(|offset| offset.checked_add(row_bytes))
    else {
        return Err(format!(
            "HDR screenshot dimensions {width}x{height} overflow byte size"
        ));
    };
    if len < min_len {
        return Err(format!(
            "HDR screenshot data is {len} bytes, too short for {width}x{height}"
        ));
    }
    // SAFETY: the provider owns `len` bytes for as long as `data` is alive.
    let raw = unsafe { std::slice::from_raw_parts(data.byte_ptr(), len) };

    // `SCCaptureDynamicRangeHDR` documents the image as extended sRGB; the
    // extended *linear* variant would already hold scRGB values.
    let srgb_lut =
        (!is_linear(CGImage::color_space(Some(image)).as_deref())).then(srgb_to_linear_lut);

    convert_pixels::<PREVIEW>(raw, stride, width, height, layout, srgb_lut)
}

fn convert_pixels<const PREVIEW: bool>(
    src: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    layout: HalfFloatLayout,
    srgb_lut: Option<&[u16; 65_536]>,
) -> Result<HdrDecode, String> {
    let width_u32 =
        u32::try_from(width).map_err(|_| format!("HDR screenshot width {width} exceeds u32"))?;
    let height_u32 =
        u32::try_from(height).map_err(|_| format!("HDR screenshot height {height} exceeds u32"))?;
    let Some(pixel_bytes) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(6))
    else {
        return Err(format!(
            "HDR screenshot dimensions {width}x{height} overflow RGB buffer"
        ));
    };
    let Some(preview_bytes) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return Err(format!(
            "HDR screenshot dimensions {width}x{height} overflow preview buffer"
        ));
    };
    let mut hdr = vec![0u8; pixel_bytes];
    let mut rgba = if PREVIEW {
        vec![0u8; preview_bytes]
    } else {
        Vec::new()
    };
    let mut bgra = if PREVIEW {
        vec![0u8; preview_bytes]
    } else {
        Vec::new()
    };
    let hdr_row_bytes = width * 6;
    let preview_row_bytes = width * 4;
    let threads = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .clamp(2, 8)
        .min(height);
    let has_highlights = if threads <= 1 || pixel_bytes < 1024 * 1024 {
        convert_band::<PREVIEW>(
            src, stride, width, 0, height, layout, srgb_lut, &mut hdr, &mut rgba, &mut bgra,
        )
    } else {
        let rows_per_band = height.div_ceil(threads);
        let hdr_band_bytes = rows_per_band * hdr_row_bytes;
        let preview_band_bytes = rows_per_band * preview_row_bytes;
        let mut first_row = 0;
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(threads);
            let mut hdr_rest = hdr.as_mut_slice();
            let mut rgba_rest = rgba.as_mut_slice();
            let mut bgra_rest = bgra.as_mut_slice();
            while !hdr_rest.is_empty() {
                let hdr_take = hdr_band_bytes.min(hdr_rest.len());
                let preview_take = preview_band_bytes.min(rgba_rest.len());
                let (hdr_band, hdr_tail) = hdr_rest.split_at_mut(hdr_take);
                let (rgba_band, rgba_tail) = rgba_rest.split_at_mut(preview_take);
                let (bgra_band, bgra_tail) = bgra_rest.split_at_mut(preview_take);
                hdr_rest = hdr_tail;
                rgba_rest = rgba_tail;
                bgra_rest = bgra_tail;
                let band_first_row = first_row;
                handles.push(scope.spawn(move || {
                    convert_band::<PREVIEW>(
                        src,
                        stride,
                        width,
                        band_first_row,
                        hdr_band.len() / hdr_row_bytes,
                        layout,
                        srgb_lut,
                        hdr_band,
                        rgba_band,
                        bgra_band,
                    )
                }));
                first_row += rows_per_band;
            }
            let mut has_highlights = false;
            for handle in handles {
                has_highlights |= handle.join().expect("HDR conversion worker panicked");
            }
            has_highlights
        })
    };
    let hdr =
        HdrImage::try_new(width_u32, height_u32, hdr, 203.0).map_err(|err| err.to_string())?;
    let rgba = if PREVIEW {
        Some(
            RgbaImage::from_raw(width_u32, height_u32, rgba)
                .ok_or_else(|| "HDR preview RGBA buffer is the wrong size".to_string())?,
        )
    } else {
        None
    };
    Ok(HdrDecode {
        hdr,
        rgba,
        bgra: PREVIEW.then_some(bgra),
        has_highlights,
    })
}

#[allow(clippy::too_many_arguments)]
fn convert_band<const PREVIEW: bool>(
    src: &[u8],
    stride: usize,
    width: usize,
    first_row: usize,
    rows: usize,
    layout: HalfFloatLayout,
    srgb_lut: Option<&[u16; 65_536]>,
    hdr: &mut [u8],
    rgba: &mut [u8],
    bgra: &mut [u8],
) -> bool {
    let row_bytes = width * 8;
    let table = PREVIEW.then(srgb_encode_table);
    let mut has_highlights = false;
    for row in 0..rows {
        let source = &src[(first_row + row) * stride..][..row_bytes];
        for (x, pixel) in source.as_chunks::<8>().0.iter().enumerate() {
            let hdr_at = (row * width + x) * 6;
            let preview_at = (row * width + x) * 4;
            let mut rgb = [0u8; 3];
            let alpha = if layout.premultiplied {
                let alpha_offset = if layout.rgb_offset == 0 { 6 } else { 0 };
                f16_to_f32(layout.read_sample(pixel, alpha_offset))
            } else {
                1.0
            };
            for (channel, out) in rgb.iter_mut().enumerate() {
                let bits = layout.read_sample(pixel, layout.rgb_offset + channel * 2);
                let linear = if alpha == 1.0 {
                    srgb_lut.map_or(bits, |lut| lut[bits as usize])
                } else if alpha > 0.0 {
                    // Undo premultiplication before applying the transfer function.
                    let value = f16_to_f32(bits) / alpha;
                    f32_to_f16_bits(if srgb_lut.is_some() {
                        srgb_to_linear(value)
                    } else {
                        value
                    })
                } else {
                    // Transparent pixels have no RGB.
                    0
                };
                hdr[hdr_at + channel * 2] = linear as u8;
                hdr[hdr_at + channel * 2 + 1] = (linear >> 8) as u8;
                has_highlights |=
                    linear & 0x8000 == 0 && linear < 0x7c00 && linear > f32_to_f16_bits(1.0);
                if let Some(table) = table {
                    let value = f16_to_f32(linear).clamp(0.0, 1.0);
                    *out = table[(value * 4095.0).round() as usize];
                }
            }
            if PREVIEW {
                rgba[preview_at..preview_at + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                bgra[preview_at..preview_at + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
            }
        }
    }
    has_highlights
}

/// Extended sRGB → linear scRGB for every half-float bit pattern.
///
/// The transfer function is two `powf` calls per sample, and a 5K frame has
/// ~45 M samples. Samples are half-float, so one 128 KiB table over their
/// 16-bit patterns turns the conversion into a cached lookup.
pub(super) fn srgb_to_linear_lut() -> &'static [u16; 65_536] {
    static LUT: OnceLock<Box<[u16; 65_536]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = Box::new([0u16; 65_536]);
        for (bits, slot) in lut.iter_mut().enumerate() {
            *slot = f32_to_f16_bits(srgb_to_linear(f16_to_f32(bits as u16)));
        }
        lut
    })
}

/// Whether a Core Graphics color space holds linear samples. ScreenCaptureKit
/// documents HDR output as extended sRGB, but some paths hand back the linear
/// extension instead, and the two need opposite conversions.
pub(super) fn is_linear(color_space: Option<&CGColorSpace>) -> bool {
    color_space
        .and_then(|space| CGColorSpace::name(Some(space)))
        .is_some_and(|name| name.to_string().contains("Linear"))
}

/// Extended-range sRGB transfer function, including values above 1.0.
fn srgb_to_linear(value: f32) -> f32 {
    let magnitude = value.abs();
    let linear = if magnitude <= 0.040_45 {
        magnitude / 12.92
    } else {
        ((magnitude + 0.055) / 1.055).powf(2.4)
    };
    linear.copysign(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdr_image::f32_to_f16_bits;

    const RGBA_LE: HalfFloatLayout = HalfFloatLayout {
        rgb_offset: 0,
        big_endian: false,
        premultiplied: false,
    };

    #[test]
    fn decodes_half_float_bitmap_channel_and_byte_order() {
        let samples = [2.0, 0.5, -0.25];
        for (alpha, order, rgb, big_endian) in [
            (
                CGImageAlphaInfo::Last,
                CGImageByteOrderInfo::Order16Little,
                [2.0, 0.5, -0.25, 1.0],
                false,
            ),
            (
                CGImageAlphaInfo::First,
                CGImageByteOrderInfo::Order16Big,
                [1.0, 2.0, 0.5, -0.25],
                true,
            ),
        ] {
            let info =
                CGBitmapInfo::from_bits_retain(CGImageComponentInfo::Float.0 | alpha.0 | order.0);
            let layout = HalfFloatLayout::from_bitmap_info(info).unwrap();
            let raw: Vec<u8> = rgb
                .into_iter()
                .flat_map(|value| {
                    let bits = f32_to_f16_bits(value);
                    if big_endian {
                        bits.to_be_bytes()
                    } else {
                        bits.to_le_bytes()
                    }
                })
                .collect();
            let decoded = convert_pixels::<true>(&raw, 8, 1, 1, layout, None).unwrap();
            assert_eq!(decoded.hdr.pixel_f32(0, 0), samples);
            assert!(decoded.has_highlights);
            let rgba = decoded.hdr.to_sdr();
            assert_eq!(decoded.rgba.unwrap(), rgba);
            let [r, g, b, a] = rgba.get_pixel(0, 0).0;
            assert_eq!(decoded.bgra.unwrap(), [b, g, r, a]);
        }
    }

    #[test]
    fn premultiplied_screenshot_restores_rgb_before_making_opaque_previews() {
        for (alpha, pixels) in [
            (
                CGImageAlphaInfo::PremultipliedFirst,
                [0.5, 1.0, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0],
            ),
            (
                CGImageAlphaInfo::PremultipliedLast,
                [1.0, 0.25, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0],
            ),
        ] {
            let info = CGBitmapInfo::from_bits_retain(
                CGImageComponentInfo::Float.0 | alpha.0 | CGImageByteOrderInfo::Order16Little.0,
            );
            let layout = HalfFloatLayout::from_bitmap_info(info).unwrap();
            let raw: Vec<u8> = pixels
                .into_iter()
                .flat_map(|sample| f32_to_f16_bits(sample).to_le_bytes())
                .collect();
            for lut in [None, Some(srgb_to_linear_lut())] {
                let decoded = convert_pixels::<true>(&raw, 16, 2, 1, layout, lut).unwrap();
                let expected = [2.0, 0.5, 0.0].map(|sample| {
                    let value = if lut.is_some() {
                        srgb_to_linear(sample)
                    } else {
                        sample
                    };
                    f16_to_f32(f32_to_f16_bits(value))
                });
                assert_eq!(decoded.hdr.pixel_f32(0, 0), expected);
                assert_eq!(decoded.hdr.pixel_f32(1, 0), [0.0; 3]);
                assert!(decoded.has_highlights);
                assert_eq!(decoded.rgba.unwrap(), decoded.hdr.to_sdr());
            }
        }
    }

    #[test]
    fn rejects_integer_and_unsupported_half_float_bitmap_layouts() {
        for (component, alpha, order) in [
            (
                CGImageComponentInfo::Integer,
                CGImageAlphaInfo::Last,
                CGImageByteOrderInfo::Order16Little,
            ),
            (
                CGImageComponentInfo::Float,
                CGImageAlphaInfo::Last,
                CGImageByteOrderInfo::Order32Little,
            ),
            (
                CGImageComponentInfo::Float,
                CGImageAlphaInfo::Only,
                CGImageByteOrderInfo::Order16Little,
            ),
        ] {
            let info = CGBitmapInfo::from_bits_retain(component.0 | alpha.0 | order.0);
            assert!(HalfFloatLayout::from_bitmap_info(info).is_err());
        }
    }

    fn write_source(src: &mut [u8], stride: usize, width: usize, values: &[[[f32; 3]; 2]]) {
        for (y, row) in values.iter().enumerate() {
            for (x, rgb) in row.iter().enumerate() {
                let at = y * stride + x * 8;
                for (channel, value) in rgb.iter().enumerate() {
                    let bits = f32_to_f16_bits(*value).to_le_bytes();
                    src[at + channel * 2..at + channel * 2 + 2].copy_from_slice(&bits);
                }
                src[at + 6..at + 8].copy_from_slice(&f32_to_f16_bits(1.0).to_le_bytes());
            }
        }
        assert_eq!(width, 2);
    }

    #[test]
    fn fused_conversion_matches_hdr_and_sdr_reference() {
        let values = [
            [[1.0, 0.5, 0.0], [2.0, 0.25, -0.5]],
            [[0.0, 0.0, 0.0], [0.75, 1.0, 0.125]],
        ];
        let stride = 20;
        let mut src = vec![0xaa; stride * 2];
        write_source(&mut src, stride, 2, &values);
        for linear in [false, true] {
            let mut hdr = vec![0u8; 2 * 2 * 6];
            let mut rgba = vec![0u8; 2 * 2 * 4];
            let mut bgra = vec![0u8; 2 * 2 * 4];
            let lut = (!linear).then(srgb_to_linear_lut);
            let highlights = convert_band::<true>(
                &src, stride, 2, 0, 2, RGBA_LE, lut, &mut hdr, &mut rgba, &mut bgra,
            );
            let image = crate::HdrImage::try_new(2, 2, hdr, 203.0).unwrap();
            assert_eq!(highlights, image.has_highlights());
            assert!(highlights);
            assert_eq!(rgba, image.to_sdr().into_raw());
            for (source, converted) in rgba.as_chunks::<4>().0.iter().zip(bgra.chunks_mut(4)) {
                converted.copy_from_slice(&[source[2], source[1], source[0], source[3]]);
            }
            for (y, row) in values.iter().enumerate() {
                for (x, rgb) in row.iter().enumerate() {
                    for (channel, expected) in rgb.iter().enumerate() {
                        let expected = if linear {
                            *expected
                        } else {
                            srgb_to_linear(*expected)
                        };
                        let actual = image.pixel_f32(x as u32, y as u32)[channel];
                        assert!((actual - expected).abs() < 0.002);
                    }
                }
            }
        }
    }

    #[test]
    fn fused_conversion_reads_the_requested_strided_band() {
        let values = [
            [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0]],
            [[1.0, 0.5, 0.0], [0.0, 1.0, 0.0]],
        ];
        let stride = 20;
        let mut src = vec![0xaa; stride * 2];
        write_source(&mut src, stride, 2, &values);
        let mut hdr = vec![0u8; 12];
        let mut rgba = vec![0u8; 8];
        let mut bgra = vec![0u8; 8];
        let highlights = convert_band::<true>(
            &src,
            stride,
            2,
            1,
            1,
            RGBA_LE,
            Some(srgb_to_linear_lut()),
            &mut hdr,
            &mut rgba,
            &mut bgra,
        );
        let image = crate::HdrImage::try_new(2, 1, hdr, 203.0).unwrap();
        assert!(!highlights);
        assert_eq!(rgba, image.to_sdr().into_raw());
        assert_eq!(&rgba[..4], &[255, 127, 0, 255]);
        assert_eq!(&bgra[..4], &[0, 127, 255, 255]);
    }

    #[test]
    fn hdr_only_conversion_skips_previews() {
        let values = [
            [[1.0, 0.5, 0.0], [2.0, 0.25, -0.5]],
            [[0.0, 0.0, 0.0], [0.75, 1.0, 0.125]],
        ];
        let stride = 20;
        let mut src = vec![0xaa; stride * 2];
        write_source(&mut src, stride, 2, &values);
        let decoded =
            convert_pixels::<false>(&src, stride, 2, 2, RGBA_LE, Some(srgb_to_linear_lut()))
                .unwrap();
        assert!(decoded.rgba.is_none());
        assert!(decoded.bgra.is_none());
        assert!(decoded.has_highlights);
        assert_eq!(decoded.has_highlights, decoded.hdr.has_highlights());
        assert!((decoded.hdr.pixel_f32(1, 0)[0] - 4.95).abs() < 0.02);
    }

    #[test]
    fn non_finite_and_negative_samples_are_not_highlights() {
        let values = [
            [
                [-2.0, f32::NAN, f32::INFINITY],
                [f32::NEG_INFINITY, 1.0, 0.5],
            ],
            [[-0.5, f32::NAN, 0.0], [1.0, f32::INFINITY, -1.0]],
        ];
        let stride = 20;
        let mut src = vec![0xaa; stride * 2];
        write_source(&mut src, stride, 2, &values);
        let decoded = convert_pixels::<false>(&src, stride, 2, 2, RGBA_LE, None).unwrap();
        assert!(!decoded.has_highlights);
        assert_eq!(decoded.has_highlights, decoded.hdr.has_highlights());
    }

    #[test]
    fn parallel_conversion_matches_serial_across_bands() {
        let width = 513usize;
        let height = 513usize;
        let stride = width * 8 + 24;
        let mut src = vec![0xaa; stride * height];
        let samples = [
            0.0,
            0.5,
            1.0,
            2.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ];
        for y in 0..height {
            for x in 0..width {
                let at = y * stride + x * 8;
                for channel in 0..3 {
                    let value = samples[(y * width + x + channel) % samples.len()];
                    let bits = f32_to_f16_bits(value).to_le_bytes();
                    src[at + channel * 2..at + channel * 2 + 2].copy_from_slice(&bits);
                }
                src[at + 6..at + 8].copy_from_slice(&f32_to_f16_bits(1.0).to_le_bytes());
            }
        }

        let fused = convert_pixels::<true>(&src, stride, width, height, RGBA_LE, None).unwrap();
        let hdr_only = convert_pixels::<false>(&src, stride, width, height, RGBA_LE, None).unwrap();
        assert!(fused.has_highlights);
        assert_eq!(fused.has_highlights, hdr_only.has_highlights);
        assert_eq!(fused.hdr.as_bytes(), hdr_only.hdr.as_bytes());
        assert!(hdr_only.rgba.is_none());
        assert!(hdr_only.bgra.is_none());

        let mut hdr = vec![0u8; width * height * 6];
        let mut rgba = vec![0u8; width * height * 4];
        let mut bgra = vec![0u8; width * height * 4];
        let highlights = convert_band::<true>(
            &src, stride, width, 0, height, RGBA_LE, None, &mut hdr, &mut rgba, &mut bgra,
        );
        let serial = crate::HdrImage::try_new(width as u32, height as u32, hdr, 203.0).unwrap();
        assert_eq!(fused.has_highlights, highlights);
        assert_eq!(fused.hdr.as_bytes(), serial.as_bytes());
        assert_eq!(fused.rgba.as_ref().unwrap().as_raw(), rgba.as_slice());
        assert_eq!(fused.bgra.as_deref().unwrap(), bgra.as_slice());
    }

    #[test]
    fn extended_srgb_decodes_past_sdr_white() {
        assert_eq!(srgb_to_linear(0.0), 0.0);
        assert!((srgb_to_linear(1.0) - 1.0).abs() < 1e-6);
        // The extended curve keeps going: 2.0 -> ~4.95 linear.
        assert!((srgb_to_linear(2.0) - 4.95).abs() < 0.02);
        // Negative components stay symmetric for wide-gamut colors.
        assert!((srgb_to_linear(-1.0) + 1.0).abs() < 1e-6);
    }
}
