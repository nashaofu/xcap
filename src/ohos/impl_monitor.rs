//! OHOS monitor/display implementation using `OH_NativeDisplayManager` APIs.

use std::ffi::CStr;

use image::RgbaImage;

use crate::{
    FrameReceiver,
    error::{XCapError, XCapResult},
};

use super::{capture::capture_screen, ffi, impl_video_recorder::ImplVideoRecorder};

// ── Struct ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub(crate) struct ImplMonitor {
    pub display_id: u32,
    pub name: String,
    pub width: i32,
    pub height: i32,
    pub refresh_rate: u32,
    pub density_pixels: f32,
    pub rotation: ffi::NativeDisplayManager_Rotation,
    pub is_primary: bool,
    position: Option<(i32, i32)>,
}

impl ImplMonitor {
    fn from_raw(
        info: &ffi::NativeDisplayManager_DisplayInfo,
        is_primary: bool,
        position: Option<(i32, i32)>,
    ) -> Self {
        // SAFETY: `name` is a NUL-terminated C string written by the NDK.
        let name = unsafe {
            CStr::from_ptr(info.name.as_ptr())
                .to_string_lossy()
                .into_owned()
        };

        ImplMonitor {
            display_id: info.id,
            name,
            width: info.width,
            height: info.height,
            refresh_rate: info.refreshRate,
            density_pixels: info.densityPixels,
            rotation: info.rotation,
            is_primary,
            position,
        }
    }

    // ── Constructors ──────────────────────────────────────────────────────────

    /// Return a list of all active (alive) displays on the device.
    pub fn all() -> XCapResult<Vec<ImplMonitor>> {
        // Determine the primary display ID so we can set `is_primary` correctly.
        let primary_id = unsafe { query_primary_id() };

        let mut all_displays: *mut ffi::NativeDisplayManager_DisplaysInfo = core::ptr::null_mut();
        let err = unsafe { ffi::OH_NativeDisplayManager_CreateAllDisplays(&mut all_displays) };

        if err != ffi::NativeDisplayManager_ErrorCode::Ok as i32 || all_displays.is_null() {
            return Err(XCapError::new(format!(
                "OH_NativeDisplayManager_CreateAllDisplays failed: {:?}",
                err
            )));
        }

        struct DisplaysGuard(*mut ffi::NativeDisplayManager_DisplaysInfo);
        impl Drop for DisplaysGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { ffi::OH_NativeDisplayManager_DestroyAllDisplays(self.0) };
                }
            }
        }
        let _displays_guard = DisplaysGuard(all_displays);

        let mut monitors = Vec::new();

        // SAFETY: `all_displays` is a valid pointer returned by the NDK.
        unsafe {
            let len = (*all_displays).displaysLength;
            let infos = (*all_displays).displaysInfo;

            for i in 0..len {
                let info = &*infos.add(i as usize);

                // Skip disconnected displays.
                if !info.isAlive {
                    continue;
                }

                let is_primary = match primary_id {
                    Some(pid) => info.id == pid,
                    None => len == 1 || info.id == 0,
                };

                let position = if is_primary {
                    Some((0, 0))
                } else {
                    query_display_position(info.id as u64)
                };
                monitors.push(ImplMonitor::from_raw(info, is_primary, position));
            }
        }

        Ok(monitors)
    }

    /// Return the monitor that contains the point `(x, y)` in global coordinates.
    pub fn from_point(x: i32, y: i32) -> XCapResult<ImplMonitor> {
        Self::all()?
            .into_iter()
            .find(|m| {
                m.position.is_some_and(|(left, top)| {
                    let dx = i64::from(x) - i64::from(left);
                    let dy = i64::from(y) - i64::from(top);
                    (0..i64::from(m.width)).contains(&dx) && (0..i64::from(m.height)).contains(&dy)
                })
            })
            .ok_or_else(|| XCapError::new(format!("No monitor found at ({}, {})", x, y)))
    }

    // ── Accessors ─────────────────────────────────────────────────────────────

    pub fn id(&self) -> XCapResult<u32> {
        Ok(self.display_id)
    }

    pub fn name(&self) -> XCapResult<String> {
        Ok(self.name.clone())
    }

    pub fn friendly_name(&self) -> XCapResult<String> {
        Ok(self.name.clone())
    }

    pub fn x(&self) -> XCapResult<i32> {
        Ok(self.position.map_or(0, |(x, _)| x))
    }

    pub fn y(&self) -> XCapResult<i32> {
        Ok(self.position.map_or(0, |(_, y)| y))
    }

    pub fn width(&self) -> XCapResult<u32> {
        Ok(self.width.max(0) as u32)
    }

    pub fn height(&self) -> XCapResult<u32> {
        Ok(self.height.max(0) as u32)
    }

    /// Clockwise rotation in degrees (0, 90, 180, 270).
    pub fn rotation(&self) -> XCapResult<f32> {
        let degrees = match self.rotation {
            ffi::NativeDisplayManager_Rotation::Rotation0 => 0.0,
            ffi::NativeDisplayManager_Rotation::Rotation90 => 90.0,
            ffi::NativeDisplayManager_Rotation::Rotation180 => 180.0,
            ffi::NativeDisplayManager_Rotation::Rotation270 => 270.0,
        };
        Ok(degrees)
    }

    /// Logical pixel density (≈ DPR), e.g. `3.0` for a high-DPI phone screen.
    pub fn scale_factor(&self) -> XCapResult<f32> {
        Ok(self.density_pixels)
    }

    pub fn frequency(&self) -> XCapResult<f32> {
        Ok(self.refresh_rate as f32)
    }

    pub fn is_primary(&self) -> XCapResult<bool> {
        Ok(self.is_primary)
    }

    /// On OHOS phones/tablets the primary display is always the built-in panel.
    pub fn is_builtin(&self) -> XCapResult<bool> {
        Ok(self.is_primary)
    }

    // ── Capture ───────────────────────────────────────────────────────────────

    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        capture_screen(
            self.display_id as u64,
            self.width.max(0) as u32,
            self.height.max(0) as u32,
        )
    }

    /// Capture a sub-region of this monitor.
    ///
    /// `x`, `y` are relative to the monitor's top-left corner.
    pub fn capture_region(&self, x: u32, y: u32, width: u32, height: u32) -> XCapResult<RgbaImage> {
        let mon_w = self.width.max(0) as u32;
        let mon_h = self.height.max(0) as u32;
        if x > mon_w || y > mon_h || width > mon_w - x || height > mon_h - y {
            return Err(XCapError::InvalidCaptureRegion(format!(
                "Region ({x}, {y}, {width}, {height}) exceeds monitor bounds ({}x{})",
                self.width, self.height
            )));
        }

        let full = self.capture_image()?;
        if x > full.width()
            || y > full.height()
            || width > full.width() - x
            || height > full.height() - y
        {
            return Err(XCapError::InvalidCaptureRegion(format!(
                "Region ({x}, {y}, {width}, {height}) exceeds captured image bounds ({}x{})",
                full.width(),
                full.height()
            )));
        }
        Ok(image::imageops::crop_imm(&full, x, y, width, height).to_image())
    }

    pub fn video_recorder(&self) -> XCapResult<(ImplVideoRecorder, FrameReceiver)> {
        ImplVideoRecorder::new(
            self.display_id as u64,
            self.width.max(0) as u32,
            self.height.max(0) as u32,
        )
    }
}

// ── Private helpers ───────────────────────────────────────────────────────────

/// Dynamically resolve `OH_NativeDisplayManager_GetDisplayPosition` (API 20+)
/// so binaries remain loadable on API 14–19 devices.
fn query_display_position(display_id: u64) -> Option<(i32, i32)> {
    use core::ffi::{c_char, c_int, c_void};
    use std::sync::OnceLock;

    type GetDisplayPositionFn = unsafe extern "C" fn(u64, *mut i32, *mut i32) -> i32;
    const RTLD_LAZY: c_int = 1;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    static GET_POS_FN: OnceLock<Option<GetDisplayPositionFn>> = OnceLock::new();
    let get_pos = (*GET_POS_FN.get_or_init(|| {
        // Look up the symbol in the library itself so it also works when the
        // application loads this module and its dependencies with RTLD_LOCAL.
        // SAFETY: The library name is NUL-terminated and RTLD_LAZY is an OHOS flag.
        let library = unsafe { dlopen(c"libnative_display_manager.so".as_ptr(), RTLD_LAZY) };
        if library.is_null() {
            return None;
        }
        // SAFETY: library is a valid dlopen handle and the name is NUL-terminated.
        // Closing this extra reference leaves the direct link dependency loaded
        // for as long as this module can call the cached function.
        let sym = unsafe {
            let sym = dlsym(
                library,
                c"OH_NativeDisplayManager_GetDisplayPosition".as_ptr(),
            );
            dlclose(library);
            sym
        };
        if sym.is_null() {
            None
        } else {
            // SAFETY: The symbol has the C signature declared above.
            Some(unsafe { core::mem::transmute::<*mut c_void, GetDisplayPositionFn>(sym) })
        }
    }))?;

    let mut x: i32 = 0;
    let mut y: i32 = 0;
    // SAFETY: Both outputs point to valid, writable i32 values.
    let position_err = unsafe { get_pos(display_id, &mut x, &mut y) };
    if position_err != ffi::NativeDisplayManager_ErrorCode::Ok as i32 {
        log::warn!(
            "OH_NativeDisplayManager_GetDisplayPosition failed for display {}: {:?}",
            display_id,
            position_err
        );
        return None;
    }
    Some((x, y))
}

/// Query the ID of the primary display, or `None` if the call fails.
///
/// # Safety
/// Calls into the OHOS NDK; must only be called on a valid runtime.
unsafe fn query_primary_id() -> Option<u32> {
    let mut primary_info: *mut ffi::NativeDisplayManager_DisplayInfo = core::ptr::null_mut();
    let err = unsafe { ffi::OH_NativeDisplayManager_CreatePrimaryDisplay(&mut primary_info) };

    if err == ffi::NativeDisplayManager_ErrorCode::Ok as i32 && !primary_info.is_null() {
        let id = unsafe { (*primary_info).id };
        unsafe { ffi::OH_NativeDisplayManager_DestroyDisplay(primary_info) };
        Some(id)
    } else {
        None
    }
}
