use core::slice;
use std::time::{Duration, Instant};
use std::{ffi::c_void, mem, ptr};

use image::RgbaImage;
use widestring::U16CString;
use windows::{
    Win32::{
        Foundation::{
            ERROR_SUCCESS, ERROR_TIMEOUT, GetLastError, HANDLE, HWND, LPARAM, MAX_PATH,
            SetLastError, TRUE, WPARAM,
        },
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{IsRectEmpty, MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
        },
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
        System::{
            ProcessStatus::{GetModuleBaseNameW, GetModuleFileNameExW},
            Threading::{
                GetCurrentProcessId, GetCurrentThreadId, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW,
            GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
            IsWindowVisible, IsZoomed, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT,
            SendMessageTimeoutW, WINDOW_EX_STYLE, WM_GETTEXT, WM_GETTEXTLENGTH, WS_EX_TOOLWINDOW,
        },
    },
    core::{BOOL, HSTRING, PCWSTR},
};

use crate::error::{XCapError, XCapResult};

use super::{
    capture::capture_window,
    impl_monitor::ImplMonitor,
    utils::{get_window_bounds, open_process},
};

#[derive(Debug, Clone)]
pub(crate) struct ImplWindow {
    pub hwnd: HWND,
}

unsafe impl Send for ImplWindow {}
unsafe impl Sync for ImplWindow {}

fn is_window_cloaked(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;

        let is_dwm_get_window_attribute_fail = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            mem::size_of::<u32>() as u32,
        )
        .is_err();

        if is_dwm_get_window_attribute_fail {
            return false;
        }

        cloaked != 0
    }
}

// https://webrtc.googlesource.com/src.git/+/refs/heads/main/modules/desktop_capture/win/window_capture_utils.cc#52
fn is_valid_window(hwnd: HWND) -> bool {
    unsafe {
        // ignore invisible windows
        if !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }

        // 特别说明，与webrtc中源码有区别，子窗口也枚举进来，所以就不需要下面的代码了：
        // HWND owner = GetWindow(hwnd, GW_OWNER);
        // LONG exstyle = GetWindowLong(hwnd, GWL_EXSTYLE);
        // if (owner && !(exstyle & WS_EX_APPWINDOW)) {
        //   return TRUE;
        // }

        let mut lp_class_name = [0u16; MAX_PATH as usize];
        let lp_class_name_length = GetClassNameW(hwnd, &mut lp_class_name) as usize;
        if lp_class_name_length < 1 {
            return false;
        }

        let class_name = U16CString::from_vec_truncate(&lp_class_name[0..lp_class_name_length])
            .to_string()
            .unwrap_or_default();
        if class_name.is_empty() {
            return false;
        }

        let gwl_ex_style = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);

        // GetWindowText* can synchronously message a window owned by this process.
        // Skip its title check so enumeration can finish even if its UI thread is waiting.
        // Keep the taskbar eligible for capture regardless of its title.
        if gwl_ex_style.contains(WS_EX_TOOLWINDOW)
            && class_name != "Shell_TrayWnd"
            && get_window_pid(hwnd) != GetCurrentProcessId()
            && get_window_title(hwnd).unwrap_or_default().is_empty()
        {
            return false;
        }

        // Skip Program Manager window.
        if class_name.eq("Progman") {
            return false;
        }
        // Skip Start button window on Windows Vista, Windows 7.
        // On Windows 8, Windows 8.1, Windows 10 Start button is not a top level
        // window, so it will not be examined here.
        if class_name.eq("Button") {
            return false;
        }

        if is_window_cloaked(hwnd) {
            return false;
        }

        if let Ok(rect) = get_window_bounds(hwnd) {
            if IsRectEmpty(&rect).as_bool() {
                return false;
            }
        } else {
            return false;
        }
    }

    true
}

extern "system" fn enum_valid_windows(hwnd: HWND, state: LPARAM) -> BOOL {
    unsafe {
        let state = Box::leak(Box::from_raw(state.0 as *mut Vec<HWND>));

        if is_valid_window(hwnd) {
            state.push(hwnd);
        }

        TRUE
    }
}

extern "system" fn enum_all_windows(hwnd: HWND, state: LPARAM) -> BOOL {
    unsafe {
        let state = Box::leak(Box::from_raw(state.0 as *mut Vec<HWND>));

        state.push(hwnd);

        TRUE
    }
}

fn read_window_title(
    length: impl Fn() -> XCapResult<usize>,
    copy: impl Fn(&mut [u16]) -> XCapResult<usize>,
) -> XCapResult<String> {
    // Leave one spare UTF-16 unit beyond the terminator. A stable title then
    // fits without a retry, even when the reported length is exact.
    for _ in 0..3 {
        let capacity = length()?
            .checked_add(2)
            .filter(|&capacity| capacity <= i32::MAX as usize)
            .ok_or_else(|| XCapError::new("Invalid window title length"))?;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(capacity)
            .map_err(|_| XCapError::new("Could not allocate window title buffer"))?;
        buffer.resize(capacity, 0u16);

        let copied = copy(&mut buffer)?;
        if copied >= capacity {
            return Err(XCapError::new("Invalid window title length"));
        }
        // A full buffer may end halfway through a surrogate pair. Measure
        // again before decoding, but do not loop forever on a changing title.
        if copied == capacity - 1 {
            continue;
        }
        buffer.truncate(copied);
        return Ok(U16CString::from_vec_truncate(buffer).to_string()?);
    }
    Err(XCapError::new("Window title kept growing while reading"))
}

fn get_window_title(hwnd: HWND) -> XCapResult<String> {
    // SAFETY: GetWindowTextW receives a writable slice whose length fits i32.
    read_window_title(
        || Ok(unsafe { GetWindowTextLengthW(hwnd) } as usize),
        |buffer| Ok(unsafe { GetWindowTextW(hwnd, buffer) } as usize),
    )
}

fn get_window_title_with_timeout(hwnd: HWND) -> XCapResult<String> {
    const TITLE_TIMEOUT: Duration = Duration::from_millis(250);
    let deadline = Instant::now() + TITLE_TIMEOUT;
    let send = |message, wparam, lparam| {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(XCapError::new("Timed out reading window title"));
        }
        let timeout_ms = remaining.as_nanos().div_ceil(1_000_000) as u32;
        let mut result = 0;
        // WM_GETTEXTLENGTH carries no pointer. For WM_GETTEXT, the caller
        // supplies a writable buffer of wparam UTF-16 units for the call.
        // User32 marshals this system message and owns any data needed by a
        // receiving thread that continues processing after a timeout.
        unsafe {
            SetLastError(ERROR_SUCCESS);
            let sent = SendMessageTimeoutW(
                hwnd,
                message,
                wparam,
                lparam,
                // Keep incoming synchronous messages from reentering the caller while it waits.
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                timeout_ms,
                Some(&mut result),
            );
            if sent.0 == 0 {
                return Err(match GetLastError() {
                    ERROR_TIMEOUT => XCapError::new("Timed out reading window title"),
                    ERROR_SUCCESS => XCapError::new("Could not read window title"),
                    error => windows::core::Error::from_hresult(error.to_hresult()).into(),
                });
            }
        }
        Ok(result)
    };

    read_window_title(
        || send(WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0)),
        |buffer| {
            send(
                WM_GETTEXT,
                WPARAM(buffer.len()),
                LPARAM(buffer.as_mut_ptr() as isize),
            )
        },
    )
}

#[derive(Debug, Default)]
struct LangCodePage {
    pub w_language: u16,
    pub w_code_page: u16,
}

fn get_module_basename(handle: HANDLE) -> XCapResult<String> {
    unsafe {
        // 默认使用 module_basename
        let mut module_base_name_w = [0; MAX_PATH as usize];
        let result = GetModuleBaseNameW(handle, None, &mut module_base_name_w);

        if result == 0 {
            log::error!(
                "GetModuleBaseNameW({:?}) failed: {:?}",
                handle,
                GetLastError()
            );

            GetModuleFileNameExW(Some(handle), None, &mut module_base_name_w);
        }

        let module_basename = U16CString::from_vec_truncate(module_base_name_w).to_string()?;

        Ok(module_basename)
    }
}

fn get_window_pid(hwnd: HWND) -> u32 {
    unsafe {
        let mut lp_dw_process_id = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut lp_dw_process_id));
        lp_dw_process_id
    }
}

fn get_app_name(pid: u32) -> XCapResult<String> {
    unsafe {
        let scope_guard_handle = match open_process(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(box_handle) => box_handle,
            Err(err) => {
                log::error!("open_process failed: {err}");
                return Ok(String::new());
            }
        };

        let mut filename = [0; MAX_PATH as usize];
        GetModuleFileNameExW(Some(*scope_guard_handle), None, &mut filename);

        let pcw_filename = PCWSTR::from_raw(filename.as_ptr());

        let file_version_info_size_w = GetFileVersionInfoSizeW(pcw_filename, None);
        if file_version_info_size_w == 0 {
            log::error!(
                "GetFileVersionInfoSizeW({:?}) failed: {:?}",
                pcw_filename,
                GetLastError()
            );

            return get_module_basename(*scope_guard_handle);
        }

        let mut file_version_info = vec![0u16; file_version_info_size_w as usize];

        GetFileVersionInfoW(
            pcw_filename,
            None,
            file_version_info_size_w,
            file_version_info.as_mut_ptr().cast(),
        )?;

        let mut lang_code_pages_ptr = ptr::null_mut();
        let mut lang_code_pages_length = 0;

        VerQueryValueW(
            file_version_info.as_ptr().cast(),
            &HSTRING::from("\\VarFileInfo\\Translation"),
            &mut lang_code_pages_ptr,
            &mut lang_code_pages_length,
        )
        .ok()?;

        let lang_code_pages: &[LangCodePage] =
            slice::from_raw_parts(lang_code_pages_ptr.cast(), lang_code_pages_length as usize);

        // 按照 keys 的顺序读取文件的属性值
        // 优先读取 FileDescription
        let keys = [
            "FileDescription",
            "ProductName",
            "ProductShortName",
            "InternalName",
            "OriginalFilename",
        ];

        for key in keys {
            for lang_code_page in lang_code_pages {
                let query_key = HSTRING::from(format!(
                    "\\StringFileInfo\\{:04x}{:04x}\\{}",
                    lang_code_page.w_language, lang_code_page.w_code_page, key
                ));

                let mut value_ptr = ptr::null_mut();
                let mut value_length: u32 = 0;

                let is_success = VerQueryValueW(
                    file_version_info.as_ptr().cast(),
                    &query_key,
                    &mut value_ptr,
                    &mut value_length,
                )
                .as_bool();

                if !is_success {
                    continue;
                }

                let value = slice::from_raw_parts(value_ptr.cast(), value_length as usize);
                let attr = U16CString::from_vec_truncate(value).to_string()?;
                let attr = attr.trim();

                if !attr.is_empty() {
                    return Ok(attr.to_string());
                }
            }
        }

        get_module_basename(*scope_guard_handle)
    }
}

impl ImplWindow {
    fn new(hwnd: HWND) -> ImplWindow {
        ImplWindow { hwnd }
    }

    pub fn all() -> XCapResult<Vec<ImplWindow>> {
        let hwnds_mut_ptr: *mut Vec<HWND> = Box::into_raw(Box::default());

        let hwnds = unsafe {
            EnumWindows(Some(enum_valid_windows), LPARAM(hwnds_mut_ptr as isize))?;
            Box::from_raw(hwnds_mut_ptr)
        };

        let mut impl_windows = Vec::new();

        for &hwnd in hwnds.iter() {
            impl_windows.push(ImplWindow::new(hwnd));
        }

        Ok(impl_windows)
    }
}

impl ImplWindow {
    pub fn id(&self) -> XCapResult<u32> {
        Ok(self.hwnd.0 as u32)
    }

    pub fn pid(&self) -> XCapResult<u32> {
        let pid = get_window_pid(self.hwnd);
        Ok(pid)
    }

    pub fn app_name(&self) -> XCapResult<String> {
        get_app_name(self.pid()?)
    }

    pub fn title(&self) -> XCapResult<String> {
        let mut pid = 0;
        let owner = unsafe { GetWindowThreadProcessId(self.hwnd, Some(&mut pid)) };
        if owner == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        if pid == unsafe { GetCurrentProcessId() } && owner != unsafe { GetCurrentThreadId() } {
            return get_window_title_with_timeout(self.hwnd);
        }
        get_window_title(self.hwnd)
    }

    pub fn current_monitor(&self) -> XCapResult<ImplMonitor> {
        let h_monitor = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };

        Ok(ImplMonitor::new(h_monitor))
    }

    pub fn x(&self) -> XCapResult<i32> {
        let rect = get_window_bounds(self.hwnd)?;
        Ok(rect.left)
    }

    pub fn y(&self) -> XCapResult<i32> {
        let rect = get_window_bounds(self.hwnd)?;
        Ok(rect.top)
    }

    pub fn z(&self) -> XCapResult<i32> {
        let hwnds_mut_ptr: *mut Vec<HWND> = Box::into_raw(Box::default());

        let hwnds = unsafe {
            // EnumWindows 函数按照 Z 顺序遍历顶层窗口，从最顶层的窗口开始，依次向下遍历。
            EnumWindows(Some(enum_all_windows), LPARAM(hwnds_mut_ptr as isize))?;
            Box::from_raw(hwnds_mut_ptr)
        };

        let mut z = hwnds.len() as i32;
        for &hwnd in hwnds.iter() {
            z -= 1;
            if self.hwnd == hwnd {
                break;
            }
        }

        Ok(z)
    }

    pub fn width(&self) -> XCapResult<u32> {
        let rect = get_window_bounds(self.hwnd)?;
        Ok((rect.right - rect.left) as u32)
    }

    pub fn height(&self) -> XCapResult<u32> {
        let rect = get_window_bounds(self.hwnd)?;
        Ok((rect.bottom - rect.top) as u32)
    }

    pub fn is_minimized(&self) -> XCapResult<bool> {
        unsafe { Ok(IsIconic(self.hwnd).as_bool()) }
    }

    pub fn is_maximized(&self) -> XCapResult<bool> {
        unsafe { Ok(IsZoomed(self.hwnd).as_bool()) }
    }

    pub fn is_focused(&self) -> XCapResult<bool> {
        unsafe { Ok(GetForegroundWindow() == self.hwnd) }
    }

    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        capture_window(self)
    }
}

#[cfg(feature = "wgc")]
impl Drop for ImplWindow {
    fn drop(&mut self) {
        use super::wgc::WINDOW_GRAPHICS_CAPTURE_ITEM;

        if let Ok(mut monitor_items) = WINDOW_GRAPHICS_CAPTURE_ITEM.lock() {
            monitor_items.remove(&(self.hwnd.0 as usize));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::{
        Win32::{
            Foundation::LRESULT,
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW,
                SetWindowTextW, UnregisterClassW, WNDCLASSW,
            },
        },
        core::w,
    };

    #[test]
    fn title_read_stops_if_the_title_keeps_growing() {
        let attempts = Cell::new(0);
        let result = read_window_title(
            || Ok(attempts.get()),
            |buffer| {
                attempts.set(attempts.get() + 1);
                assert!(attempts.get() <= 3);
                Ok(buffer.len() - 1)
            },
        );
        assert!(result.is_err());
        assert_eq!(attempts.get(), 3);
    }

    #[test]
    fn title_read_propagates_invalid_lengths_and_timeouts_without_retrying() {
        assert!(read_window_title(|| Ok(usize::MAX), |_| unreachable!()).is_err());
        let measured = Cell::new(false);
        let length = || {
            assert!(!measured.replace(true));
            Ok(1)
        };
        assert!(read_window_title(length, |buffer| Ok(buffer.len())).is_err());
        measured.set(false);
        let error = read_window_title(length, |_| Err(XCapError::new("timeout"))).unwrap_err();
        assert_eq!(error.to_string(), "timeout");
    }

    #[test]
    fn title_growing_between_length_and_copy_is_read_in_full() {
        unsafe extern "system" fn grow_title(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            // SAFETY: forward User32's arguments unchanged. Replace the title
            // after measuring it, so the first length is deterministically stale.
            unsafe {
                let result = DefWindowProcW(hwnd, message, wparam, lparam);
                if message == WM_GETTEXTLENGTH {
                    let _ = SetWindowTextW(hwnd, w!("A🌈 longer title"));
                }
                result
            }
        }

        // SAFETY: the callback and class name are static. The creating thread
        // destroys the message-only window before unregistering its class.
        unsafe {
            let class = WNDCLASSW {
                hInstance: GetModuleHandleW(None).unwrap().into(),
                lpszClassName: w!("XCapGrowingTitle"),
                lpfnWndProc: Some(grow_title),
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            scopeguard::defer! {
                UnregisterClassW(class.lpszClassName, Some(class.hInstance)).unwrap();
            }
            let hwnd = CreateWindowExW(
                Default::default(),
                class.lpszClassName,
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(class.hInstance),
                None,
            )
            .unwrap();
            scopeguard::defer! { DestroyWindow(hwnd).unwrap(); }

            // Copying two UTF-16 units would split the surrogate pair in the new title.
            for read in [get_window_title, get_window_title_with_timeout] {
                for initial in [w!("ab"), w!("a"), w!("")] {
                    SetWindowTextW(hwnd, initial).unwrap();
                    assert_eq!(read(hwnd).unwrap(), "A🌈 longer title");
                }
            }
        }
    }
}
