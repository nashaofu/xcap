use std::{ffi::c_void, mem};

use image::{
    RgbaImage,
    imageops::{FilterType, crop_imm, resize},
};
use scopeguard::guard;
use widestring::U16CString;
use windows::{
    Win32::{
        Foundation::{GetLastError, HWND, MAX_PATH, RECT},
        Graphics::{
            Dwm::DwmIsCompositionEnabled,
            Gdi::{
                BITMAP, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap,
                CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetCurrentObject,
                GetDIBits, GetObjectW, GetWindowDC, HBITMAP, HDC, HMONITOR, MONITOR_DEFAULTTONULL,
                MonitorFromWindow, OBJ_BITMAP, ReleaseDC, SRCCOPY, SelectObject,
            },
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        System::{
            LibraryLoader::GetProcAddress,
            Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId},
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
                PROCESS_PER_MONITOR_DPI_AWARE,
            },
            WindowsAndMessaging::{GetClassNameW, GetWindowRect, GetWindowThreadProcessId},
        },
    },
    core::{HRESULT, s, w},
};

use crate::{
    error::{XCapError, XCapResult},
    platform::utils::get_window_bounds,
};

use super::{
    impl_monitor::get_scale_factor,
    utils::{bgra_to_rgba, get_os_major_version, get_process_dpi_awareness, load_library},
};

fn monitor_is_unscaled(monitor: HMONITOR) -> Option<bool> {
    let shcore = load_library(w!("Shcore.dll")).ok()?;
    // SAFETY: The module stays loaded through the call. DEVICE_SCALE_FACTOR
    // is a 32-bit enum, and the output pointer refers to writable storage.
    unsafe {
        let address = GetProcAddress(*shcore, s!("GetScaleFactorForMonitor"))?;
        let get_scale: unsafe extern "system" fn(HMONITOR, *mut i32) -> HRESULT =
            mem::transmute(address);
        let mut percent = 0;
        get_scale(monitor, &mut percent).ok().ok()?;
        Some(percent == 100)
    }
}

fn physical_window_rect(hwnd: HWND) -> XCapResult<Option<RECT>> {
    let user32 = load_library(w!("user32.dll"))?;
    // SAFETY: The module stays loaded through both calls, and the resolved
    // export has the documented SetThreadDpiAwarenessContext signature.
    unsafe {
        let Some(address) = GetProcAddress(*user32, s!("SetThreadDpiAwarenessContext")) else {
            let per_monitor_aware = get_process_dpi_awareness(GetCurrentProcess())
                .is_ok_and(|awareness| awareness == PROCESS_PER_MONITOR_DPI_AWARE);
            if !per_monitor_aware {
                // GetDpiForMonitor can report system DPI for a system-aware
                // caller. Check the target monitor's actual scale as well.
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
                if monitor.is_invalid()
                    || monitor_is_unscaled(monitor) != Some(true)
                    || !get_scale_factor(monitor).is_ok_and(|scale| scale == 1.0)
                {
                    return Ok(None);
                }
            }
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect)?;
            return Ok(Some(rect));
        };
        let set_context: unsafe extern "system" fn(DPI_AWARENESS_CONTEXT) -> DPI_AWARENESS_CONTEXT =
            mem::transmute(address);
        let previous = set_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
        if previous.0.is_null() {
            return Err(XCapError::new("SetThreadDpiAwarenessContext failed"));
        }
        let _restore = guard(previous, |context| {
            set_context(context);
        });
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect)?;
        Ok(Some(rect))
    }
}

fn to_rgba_image(
    hdc_mem: HDC,
    h_bitmap: HBITMAP,
    width: i32,
    height: i32,
) -> XCapResult<RgbaImage> {
    let buffer_size = width * height * 4;
    let mut bitmap_info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biSizeImage: buffer_size as u32,
            biCompression: 0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut buffer = vec![0u8; buffer_size as usize];

    unsafe {
        let is_failed = GetDIBits(
            hdc_mem,
            h_bitmap,
            0,
            height as u32,
            Some(buffer.as_mut_ptr().cast()),
            &mut bitmap_info,
            DIB_RGB_COLORS,
        ) == 0;

        if is_failed {
            return Err(XCapError::new("Get RGBA data failed"));
        }
    };

    RgbaImage::from_raw(width as u32, height as u32, bgra_to_rgba(buffer))
        .ok_or_else(|| XCapError::new("RgbaImage::from_raw failed"))
}

fn delete_bitmap_object(val: HBITMAP) {
    unsafe {
        let succeed = DeleteObject(val.into()).as_bool();

        if !succeed {
            log::error!("DeleteObject({:?}) failed: {:?}", val, GetLastError());
        }
    }
}

#[cfg(not(feature = "wgc"))]
pub(super) fn capture_monitor(x: i32, y: i32, width: i32, height: i32) -> XCapResult<RgbaImage> {
    use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;
    unsafe {
        let hwnd = GetDesktopWindow();
        let scope_guard_hdc_desktop_window = guard(GetWindowDC(Some(hwnd)), |val| {
            if ReleaseDC(Some(hwnd), val) != 1 {
                log::error!("ReleaseDC({:?}) failed: {:?}", val, GetLastError());
            }
        });

        let scope_guard_mem = guard(
            CreateCompatibleDC(Some(*scope_guard_hdc_desktop_window)),
            |val| {
                if !DeleteDC(val).as_bool() {
                    log::error!("DeleteDC({:?}) failed: {:?}", val, GetLastError());
                }
            },
        );

        let scope_guard_h_bitmap = guard(
            CreateCompatibleBitmap(*scope_guard_hdc_desktop_window, width, height),
            delete_bitmap_object,
        );

        SelectObject(*scope_guard_mem, (*scope_guard_h_bitmap).into());

        BitBlt(
            *scope_guard_mem,
            0,
            0,
            width,
            height,
            Some(*scope_guard_hdc_desktop_window),
            x,
            y,
            SRCCOPY,
        )?;

        to_rgba_image(*scope_guard_mem, *scope_guard_h_bitmap, width, height)
    }
}

pub(super) fn capture_window(hwnd: HWND) -> XCapResult<RgbaImage> {
    capture_window_with_print_window(hwnd, true)
}

#[cfg(feature = "wgc")]
pub(super) fn copy_window_dc(hwnd: HWND) -> XCapResult<RgbaImage> {
    capture_window_with_print_window(hwnd, false)
}

fn capture_window_with_print_window(hwnd: HWND, try_print_window: bool) -> XCapResult<RgbaImage> {
    let mut pid = 0;
    let owner = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if owner == 0 {
        return Err(windows::core::Error::from_thread().into());
    }
    // PrintWindow can wait on the window's UI thread while that thread waits
    // for this capture. Use the existing DC copy path for these windows.
    let allow_print_window = try_print_window
        && (pid != unsafe { GetCurrentProcessId() } || owner == unsafe { GetCurrentThreadId() });
    let is_dialog = unsafe {
        let mut class_name = [0u16; MAX_PATH as usize];
        let len = GetClassNameW(hwnd, &mut class_name) as usize;
        U16CString::from_vec_truncate(&class_name[..len])
            .to_string()
            .is_ok_and(|name| name == "#32770")
    };
    let bounds = || -> XCapResult<_> {
        // PrintWindow omits the invisible resize border for standard dialogs.
        let outer = if is_dialog && allow_print_window {
            None
        } else {
            physical_window_rect(hwnd)?
        };
        let visible = get_window_bounds(hwnd)?;
        // Reject a pair of rectangles sampled across a move or resize.
        if outer.is_some() && physical_window_rect(hwnd)? != outer {
            return Ok(None);
        }
        // Cropping depends on sizes and relative offsets, not screen position.
        let origin = outer.unwrap_or(visible);
        let relative = |rect: RECT| RECT {
            left: rect.left - origin.left,
            top: rect.top - origin.top,
            right: rect.right - origin.left,
            bottom: rect.bottom - origin.top,
        };
        Ok(Some((relative(visible), outer.map(relative))))
    };

    for _ in 0..3 {
        let Some((visible, outer)) = bounds()? else {
            continue;
        };
        let image = capture_window_bitmap(hwnd, visible, outer, allow_print_window);
        if bounds()? == Some((visible, outer)) {
            return image;
        }
    }
    Err(XCapError::new("Window bounds changed during capture"))
}

fn capture_window_bitmap(
    hwnd: HWND,
    window_bounds: RECT,
    window_rect: Option<RECT>,
    allow_print_window: bool,
) -> XCapResult<RgbaImage> {
    let window_width = window_bounds.right - window_bounds.left;
    let window_height = window_bounds.bottom - window_bounds.top;
    if window_width <= 0 || window_height <= 0 {
        return Err(XCapError::new("Window has empty visible bounds"));
    }
    unsafe {
        let bitmap_bounds = window_rect.unwrap_or(window_bounds);
        let mut bitmap_width = bitmap_bounds.right - bitmap_bounds.left;
        let mut bitmap_height = bitmap_bounds.bottom - bitmap_bounds.top;

        let scope_guard_hdc_window = guard(GetWindowDC(Some(hwnd)), |val| {
            if ReleaseDC(Some(hwnd), val) != 1 {
                log::error!("ReleaseDC({:?}) failed: {:?}", val, GetLastError());
            }
        });

        let hgdi_obj = GetCurrentObject(*scope_guard_hdc_window, OBJ_BITMAP);
        let mut bitmap = BITMAP::default();

        if GetObjectW(
            hgdi_obj,
            mem::size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut BITMAP as *mut c_void),
        ) != 0
        {
            bitmap_width = bitmap.bmWidth;
            bitmap_height = bitmap.bmHeight;
        }
        if bitmap_width <= 0 || bitmap_height <= 0 {
            return Err(XCapError::new("Window has empty bitmap bounds"));
        }

        let scope_guard_hdc_mem = guard(CreateCompatibleDC(Some(*scope_guard_hdc_window)), |val| {
            if !DeleteDC(val).as_bool() {
                log::error!("DeleteDC({:?}) failed: {:?}", val, GetLastError());
            }
        });
        let scope_guard_h_bitmap = guard(
            CreateCompatibleBitmap(*scope_guard_hdc_window, bitmap_width, bitmap_height),
            delete_bitmap_object,
        );

        let previous_object = SelectObject(*scope_guard_hdc_mem, (*scope_guard_h_bitmap).into());

        let mut is_success = false;

        if allow_print_window {
            if get_os_major_version() >= 8 {
                is_success =
                    PrintWindow(hwnd, *scope_guard_hdc_mem, PRINT_WINDOW_FLAGS(2)).as_bool();
            }

            if !is_success && DwmIsCompositionEnabled()?.as_bool() {
                is_success =
                    PrintWindow(hwnd, *scope_guard_hdc_mem, PRINT_WINDOW_FLAGS(0)).as_bool();
            }

            if !is_success {
                is_success =
                    PrintWindow(hwnd, *scope_guard_hdc_mem, PRINT_WINDOW_FLAGS(4)).as_bool();
            }
        }

        if !is_success {
            is_success = BitBlt(
                *scope_guard_hdc_mem,
                0,
                0,
                bitmap_width,
                bitmap_height,
                Some(*scope_guard_hdc_window),
                0,
                0,
                SRCCOPY,
            )
            .is_ok();
        }

        if !is_success {
            return Err(XCapError::new("Capture window failed"));
        }

        SelectObject(*scope_guard_hdc_mem, previous_object);

        let mut image = to_rgba_image(
            *scope_guard_hdc_mem,
            *scope_guard_h_bitmap,
            bitmap_width,
            bitmap_height,
        )?;

        if !allow_print_window {
            // A 32-bit GDI DC copy supplies RGB pixels with an unused high byte.
            for pixel in image.pixels_mut() {
                pixel[3] = 255;
            }
        }
        if let Some(window_rect) = window_rect {
            let full_width = window_rect.right - window_rect.left;
            let full_height = window_rect.bottom - window_rect.top;
            if full_width <= 0 || full_height <= 0 {
                return Err(XCapError::new("Window has empty outer bounds"));
            }
            let to_bitmap = |edge: i32, origin: i32, full: i32, bitmap: i32| {
                let offset = (i64::from(edge) - i64::from(origin)).clamp(0, i64::from(full));
                ((offset * i64::from(bitmap) + i64::from(full) / 2) / i64::from(full)) as u32
            };
            let left = to_bitmap(
                window_bounds.left,
                window_rect.left,
                full_width,
                bitmap_width,
            );
            let right = to_bitmap(
                window_bounds.right,
                window_rect.left,
                full_width,
                bitmap_width,
            );
            let top = to_bitmap(
                window_bounds.top,
                window_rect.top,
                full_height,
                bitmap_height,
            );
            let bottom = to_bitmap(
                window_bounds.bottom,
                window_rect.top,
                full_height,
                bitmap_height,
            );
            if right <= left || bottom <= top {
                return Err(XCapError::new(
                    "Visible window bounds do not overlap the bitmap",
                ));
            }
            if (left, top, right, bottom) != (0, 0, image.width(), image.height()) {
                image = crop_imm(&image, left, top, right - left, bottom - top).to_image();
            }
        }

        Ok(resize(
            &image,
            window_width as u32,
            window_height as u32,
            FilterType::CatmullRom,
        ))
    }
}
