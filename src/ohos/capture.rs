//! OHOS single-frame capture via PixelMap (API 14+).

use image::RgbaImage;

use crate::error::{XCapError, XCapResult};

use super::ffi;

fn ensure_image_info_query(result: i32, query_name: &str) -> XCapResult<()> {
    if result == ffi::IMAGE_SUCCESS {
        return Ok(());
    }

    Err(XCapError::new(format!("{query_name} failed: {result}",)))
}

const CAPTURE_RETRY_COUNT: usize = 3;
const CAPTURE_RETRY_DELAY_MS: u64 = 30;

/// Capture one RGBA frame from `display_id`.
///
/// `width` and `height` are kept for API compatibility with other platforms.
pub fn capture_screen(display_id: u64, _width: u32, _height: u32) -> XCapResult<RgbaImage> {
    let mut pixelmap: *mut ffi::OH_PixelmapNative = std::ptr::null_mut();
    let mut rc = 0;

    for attempt in 0..CAPTURE_RETRY_COUNT {
        pixelmap = std::ptr::null_mut();
        rc = unsafe {
            ffi::OH_NativeDisplayManager_CaptureScreenPixelmap(display_id as u32, &mut pixelmap)
        };

        if rc == 0 && !pixelmap.is_null() {
            break;
        }

        if rc != ffi::NativeDisplayManager_ErrorCode::SystemAbnormal as i32
            || attempt + 1 == CAPTURE_RETRY_COUNT
        {
            break;
        }

        std::thread::sleep(std::time::Duration::from_millis(CAPTURE_RETRY_DELAY_MS));
    }

    if rc != 0 {
        return Err(XCapError::new(format!(
            "OH_NativeDisplayManager_CaptureScreenPixelmap failed: rc={}",
            rc
        )));
    }
    if pixelmap.is_null() {
        return Err(XCapError::new(
            "CaptureScreenPixelmap returned null pixelmap",
        ));
    }

    struct PixelmapGuard(*mut ffi::OH_PixelmapNative);
    impl Drop for PixelmapGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { ffi::OH_PixelmapNative_Release(self.0) };
            }
        }
    }
    let _guard = PixelmapGuard(pixelmap);

    let mut info_ptr: *mut ffi::OH_Pixelmap_ImageInfo = std::ptr::null_mut();
    let info_create_rc = unsafe { ffi::OH_PixelmapImageInfo_Create(&mut info_ptr) };
    if info_create_rc != ffi::IMAGE_SUCCESS || info_ptr.is_null() {
        return Err(XCapError::new(format!(
            "OH_PixelmapImageInfo_Create failed: {}",
            info_create_rc
        )));
    }

    struct ImageInfoGuard(*mut ffi::OH_Pixelmap_ImageInfo);
    impl Drop for ImageInfoGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { ffi::OH_PixelmapImageInfo_Release(self.0) };
            }
        }
    }
    let _info_guard = ImageInfoGuard(info_ptr);

    let info_rc = unsafe { ffi::OH_PixelmapNative_GetImageInfo(pixelmap, info_ptr) };
    if info_rc != ffi::IMAGE_SUCCESS {
        return Err(XCapError::new(format!(
            "OH_PixelmapNative_GetImageInfo failed: {}",
            info_rc
        )));
    }

    let (mut width, mut height, mut pixel_format) = (0u32, 0u32, 0i32);
    unsafe {
        ensure_image_info_query(
            ffi::OH_PixelmapImageInfo_GetWidth(info_ptr, &mut width),
            "OH_PixelmapImageInfo_GetWidth",
        )?;
        ensure_image_info_query(
            ffi::OH_PixelmapImageInfo_GetHeight(info_ptr, &mut height),
            "OH_PixelmapImageInfo_GetHeight",
        )?;
        ensure_image_info_query(
            ffi::OH_PixelmapImageInfo_GetPixelFormat(info_ptr, &mut pixel_format),
            "OH_PixelmapImageInfo_GetPixelFormat",
        )?;
    }

    if width == 0 || height == 0 {
        return Err(XCapError::new(format!(
            "invalid pixelmap dimensions: {width}x{height}"
        )));
    }

    let is_bgra = match pixel_format {
        ffi::PIXEL_FORMAT_RGBA_8888 => false,
        ffi::PIXEL_FORMAT_BGRA_8888 => true,
        other => {
            return Err(XCapError::new(format!(
                "unsupported pixelmap pixel format: {}",
                other
            )));
        }
    };

    // ReadPixels writes packed rows, independent of the PixelMap storage stride.
    let packed_bytes = (width as usize)
        .checked_mul(4)
        .and_then(|row| row.checked_mul(height as usize))
        .ok_or_else(|| XCapError::new("pixelmap byte size overflows usize"))?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(packed_bytes)
        .map_err(|err| XCapError::new(format!("cannot allocate pixelmap buffer: {err}")))?;
    pixels.resize(packed_bytes, 0);
    let mut buf_size = pixels.len();
    // SAFETY: The PixelMap guard keeps the source alive and pixels contains
    // buf_size writable bytes for the duration of the call.
    let read_rc =
        unsafe { ffi::OH_PixelmapNative_ReadPixels(pixelmap, pixels.as_mut_ptr(), &mut buf_size) };
    if read_rc != ffi::IMAGE_SUCCESS {
        return Err(XCapError::new(format!(
            "OH_PixelmapNative_ReadPixels failed: {}",
            read_rc
        )));
    }

    if buf_size != packed_bytes {
        return Err(XCapError::new(format!(
            "unexpected pixelmap byte count: {buf_size}, expected {packed_bytes}"
        )));
    }
    if is_bgra {
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
    }

    RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| XCapError::new("RgbaImage::from_raw failed for pixelmap capture"))
}
