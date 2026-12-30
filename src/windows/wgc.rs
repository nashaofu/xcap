use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        LazyLock, Mutex,
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    time::{Duration, Instant},
};

use image::RgbaImage;
use scopeguard::guard;
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{E_INVALIDARG, HWND, LPARAM, WPARAM},
        Graphics::{
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_TEXTURE2D_DESC, ID3D11Device,
                ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
            },
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        System::{
            Threading::{GetCurrentProcessId, GetCurrentThreadId},
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
            },
        },
        UI::WindowsAndMessaging::{
            GW_OWNER, GetWindow, GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SMTO_BLOCK,
            SendMessageTimeoutW, WM_NULL,
        },
    },
    core::{IInspectable, Interface, Ref, factory},
};

use crate::{
    CaptureRegion, Frame,
    error::{XCapError, XCapResult},
};

use super::utils::{create_d3d_device, texture_to_frame};

/// The D3D11 device shared by WGC captures.
///
/// Windows can remove a device at any time (driver reset or update, adapter
/// change). A removed device never recovers, so it is cached only until it is
/// found removed; the next capture then creates a new one.
///
/// Frame pool callbacks run on worker threads and share the immediate context,
/// so the device is created with multithread protection.
#[derive(Clone, Debug)]
pub(super) struct WgcDevice {
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    dxgi_device: IDXGIDevice,
}

static WGC_DEVICE: Mutex<Option<WgcDevice>> = Mutex::new(None);

impl WgcDevice {
    fn create() -> XCapResult<Self> {
        let d3d_device = create_d3d_device(D3D11_CREATE_DEVICE_BGRA_SUPPORT, None)?;
        // Returns the previous setting, which a new device doesn't need.
        let _ = unsafe {
            d3d_device
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true)
        };
        let d3d_context = unsafe { d3d_device.GetImmediateContext()? };
        let dxgi_device = d3d_device.cast::<IDXGIDevice>()?;
        Ok(Self {
            d3d_device,
            d3d_context,
            dxgi_device,
        })
    }

    pub(super) fn direct3d_device(&self) -> XCapResult<IDirect3DDevice> {
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&self.dxgi_device)? };
        Ok(inspectable.cast::<IDirect3DDevice>()?)
    }

    /// Reports whether Windows has removed the device.
    ///
    /// An idle device may not notice a driver reset yet, so this flushes the
    /// immediate context before it reads the removal reason.
    pub(super) fn is_removed(&self) -> bool {
        unsafe {
            self.d3d_context.Flush();
            self.d3d_device.GetDeviceRemovedReason().is_err()
        }
    }
}

/// Runs `capture` on the shared device, creating it if needed.
///
/// A cached device that Windows has removed is replaced before `capture`
/// runs. If `capture` fails and Windows has removed the device, the device is
/// dropped and the error carries the HRESULT from `GetDeviceRemovedReason`.
pub(super) fn with_wgc_device<T>(
    capture: impl FnOnce(&WgcDevice) -> XCapResult<T>,
) -> XCapResult<T> {
    let device = {
        let mut cached = WGC_DEVICE.lock()?;
        match cached.as_ref() {
            Some(device) if !device.is_removed() => device.clone(),
            previous => {
                if previous.is_some() {
                    log::warn!("D3D11 device removed; creating a new one");
                }
                cached.insert(WgcDevice::create()?).clone()
            }
        }
    };
    capture(&device).map_err(|error| release_if_removed(&device, error))
}

/// Drops `device` from the cache if Windows has removed it.
///
/// Returns `error` unchanged while the device is usable. Otherwise the
/// returned error carries the HRESULT from `GetDeviceRemovedReason`.
pub(super) fn release_if_removed(device: &WgcDevice, error: XCapError) -> XCapError {
    let Err(reason) = (unsafe { device.d3d_device.GetDeviceRemovedReason() }) else {
        return error;
    };
    // Another thread may already have replaced the removed device.
    if let Ok(mut cached) = WGC_DEVICE.lock()
        && cached
            .as_ref()
            .is_some_and(|cached| cached.d3d_device == device.d3d_device)
    {
        *cached = None;
    }
    log::warn!("D3D11 device removed ({reason}); recreating it on the next capture");
    XCapError::WindowsCoreError(windows::core::Error::new(
        reason.code(),
        format!("D3D11 device removed: {error}"),
    ))
}

pub(super) static MONITOR_GRAPHICS_CAPTURE_ITEM: LazyLock<
    Mutex<HashMap<usize, GraphicsCaptureItem>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) static WINDOW_GRAPHICS_CAPTURE_ITEM: LazyLock<
    Mutex<HashMap<usize, GraphicsCaptureItem>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

enum FrameRead {
    Pending,
    Complete(Frame),
    Resize(SizeInt32),
}

pub(super) fn get_next_frame(
    frame_pool: Ref<'_, Direct3D11CaptureFramePool>,
    device: &WgcDevice,
    region: CaptureRegion,
    pool: Option<&crate::FrameBufferPool>,
) -> XCapResult<Frame> {
    match read_frame(frame_pool, device, Some(region), pool)? {
        FrameRead::Pending => Err(XCapError::new("WGC frame is not available yet")),
        FrameRead::Complete(frame) => Ok(frame),
        FrameRead::Resize(_) => Err(XCapError::new("WGC recording frame exceeds the texture")),
    }
}

fn read_frame(
    frame_pool: Ref<'_, Direct3D11CaptureFramePool>,
    device: &WgcDevice,
    region: Option<CaptureRegion>,
    pool: Option<&crate::FrameBufferPool>,
) -> XCapResult<FrameRead> {
    let frame_pool = frame_pool
        .as_ref()
        .ok_or(XCapError::new("Frame pool is null"))?;
    let next = match frame_pool.TryGetNextFrame() {
        Ok(frame) => frame,
        // The windows binding uses the empty error for a successful null result.
        Err(error) if error.code() == windows::core::Error::empty().code() => {
            return Ok(FrameRead::Pending);
        }
        Err(error) => return Err(error.into()),
    };
    let frame = guard(next, |val| {
        val.Close().unwrap_or_else(|error| {
            log::error!("Direct3D11CaptureFrame Close failed: {:?}", error);
        });
    });

    let content_size = if region.is_none() {
        let size = frame.ContentSize()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Ok(FrameRead::Pending);
        }
        Some(size)
    } else {
        None
    };
    let surface = frame.Surface()?;

    let access = surface.cast::<IDirect3DDxgiInterfaceAccess>()?;
    let source_texture = unsafe { access.GetInterface::<ID3D11Texture2D>()? };
    let CaptureRegion {
        x,
        y,
        width,
        height,
    } = match region {
        Some(region) => region,
        None => {
            let size =
                content_size.ok_or_else(|| XCapError::new("WGC frame content size is missing"))?;
            let mut texture = D3D11_TEXTURE2D_DESC::default();
            unsafe { source_texture.GetDesc(&mut texture) };
            // A resize can make the frame's content and the pool texture differ.
            let (width, height) = (size.Width as u32, size.Height as u32);
            if width > texture.Width || height > texture.Height {
                return Ok(FrameRead::Resize(size));
            }
            CaptureRegion {
                x: 0,
                y: 0,
                width,
                height,
            }
        }
    };

    texture_to_frame(
        &device.d3d_device,
        &device.d3d_context,
        &source_texture,
        x,
        y,
        width,
        height,
        pool,
    )
    .map(FrameRead::Complete)
}

fn wgc_capture(item: &GraphicsCaptureItem, region: Option<CaptureRegion>) -> XCapResult<RgbaImage> {
    with_wgc_device(|device| {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut size = item.Size()?;
        let direct3d_device = device.direct3d_device()?;

        let mut last_read_error = None;
        while Instant::now() < deadline {
            match capture_once(
                item,
                device,
                &direct3d_device,
                size,
                region,
                deadline,
                &mut last_read_error,
            )? {
                FrameRead::Complete(frame) => {
                    return RgbaImage::from_raw(frame.width, frame.height, frame.raw)
                        .ok_or(XCapError::new("RgbaImage::from_raw failed"));
                }
                FrameRead::Resize(content_size) => size = content_size,
                FrameRead::Pending => continue,
            }
        }
        Err(with_read_error(capture_timeout(), last_read_error.as_ref()))
    })
}

fn capture_timeout() -> XCapError {
    XCapError::new("WGC did not deliver a complete frame within 3 seconds")
}

fn with_read_error(failure: XCapError, last_read_error: Option<&XCapError>) -> XCapError {
    match last_read_error {
        Some(error) => XCapError::new(format!("{failure}. Last frame read error: {error}")),
        None => failure,
    }
}

fn capture_once(
    item: &GraphicsCaptureItem,
    device: &WgcDevice,
    direct3d_device: &IDirect3DDevice,
    size: SizeInt32,
    region: Option<CaptureRegion>,
    deadline: Instant,
    last_read_error: &mut Option<XCapError>,
) -> XCapResult<FrameRead> {
    let frame_pool = guard(
        Direct3D11CaptureFramePool::CreateFreeThreaded(
            direct3d_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            size,
        )?,
        |val| {
            val.Close().unwrap_or_else(|error| {
                log::error!("Direct3D11CaptureFramePool Close failed: {:?}", error);
            });
        },
    );
    let (sender, receiver) = channel();

    frame_pool.FrameArrived(
        &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new({
            let device = device.clone();
            move |frame_pool, _| {
                let result = read_frame(frame_pool, &device, region, None);
                if !matches!(result, Ok(FrameRead::Pending)) {
                    let _ = sender.send(result);
                }
                Ok(())
            }
        }),
    )?;

    let session = guard(frame_pool.CreateCaptureSession(item)?, |val| {
        val.Close().unwrap_or_else(|error| {
            log::error!("GraphicsCaptureSession Close failed: {:?}", error);
        });
    });
    // Best-effort: disable capture border and cursor.
    // SetIsBorderRequired requires Windows 11 and may fail on older builds,
    // or when the app lacks graphicsCaptureWithoutBorder capability.
    // Don't propagate errors — capture should still work with the border visible.
    if let Err(e) = session.SetIsBorderRequired(false) {
        log::debug!("SetIsBorderRequired(false) failed (non-fatal): {:?}", e);
    }
    if let Err(e) = session.SetIsCursorCaptureEnabled(false) {
        log::debug!(
            "SetIsCursorCaptureEnabled(false) failed (non-fatal): {:?}",
            e
        );
    }

    session.StartCapture()?;
    wait_for_frame(&receiver, deadline, last_read_error)
}

fn wait_for_frame(
    receiver: &Receiver<XCapResult<FrameRead>>,
    deadline: Instant,
    last_read_error: &mut Option<XCapError>,
) -> XCapResult<FrameRead> {
    let failure = loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break capture_timeout();
        };
        match receiver.recv_timeout(remaining) {
            Ok(Ok(frame)) => return Ok(frame),
            Ok(Err(error)) => *last_read_error = Some(error),
            Err(RecvTimeoutError::Timeout) => break capture_timeout(),
            Err(RecvTimeoutError::Disconnected) => {
                break XCapError::new("WGC frame callback disconnected before delivering a frame");
            }
        }
    };
    Err(with_read_error(failure, last_read_error.as_ref()))
}

pub(super) fn capture_monitor(
    h_monitor: HMONITOR,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> XCapResult<RgbaImage> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let mut monitor_items = MONITOR_GRAPHICS_CAPTURE_ITEM.lock()?;
    let key = h_monitor.0 as usize;
    let region = Some(CaptureRegion {
        x,
        y,
        width,
        height,
    });
    if let Some(item) = monitor_items.get(&key) {
        wgc_capture(item, region)
    } else {
        let item = unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(h_monitor)? };
        monitor_items.insert(key, item.clone());
        wgc_capture(&item, region)
    }
}

const OWNED_WINDOW_GDI_FALLBACK_TIMEOUT: Duration = Duration::from_secs(3);
const OWNED_WINDOW_RESPONSIVENESS_TIMEOUT_MS: u32 = 500;
const MAX_ACTIVE_GDI_FALLBACKS: usize = 4;
static ACTIVE_GDI_FALLBACKS: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(Mutex::default);

fn reserve_gdi_fallback(
    active: &Mutex<HashSet<usize>>,
    hwnd: usize,
) -> XCapResult<Option<impl Drop + Send + '_>> {
    let mut windows = active.lock()?;
    if windows.contains(&hwnd) {
        return Err(XCapError::new(
            "GDI fallback is already running for this window",
        ));
    }
    if windows.len() >= MAX_ACTIVE_GDI_FALLBACKS {
        return Ok(None);
    }
    windows.insert(hwnd);
    Ok(Some(guard(hwnd, |hwnd| {
        active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&hwnd);
    })))
}

fn should_fallback_to_gdi_for_owned_window(hwnd: HWND, error: &windows::core::Error) -> bool {
    if error.code() != E_INVALIDARG {
        return false;
    }
    unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|owner| !owner.0.is_null())
}

fn run_with_timeout<T: Send + 'static>(
    timeout: Duration,
    task: impl FnOnce() -> XCapResult<T> + Send + 'static,
) -> XCapResult<T> {
    let (sender, receiver) = channel();
    std::thread::Builder::new()
        .name("xcap-gdi-fallback".to_string())
        .spawn(move || {
            let _ = sender.send(task());
        })
        .map_err(|error| XCapError::new(format!("Failed to spawn GDI fallback thread: {error}")))?;

    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(XCapError::new(format!(
            "GDI PrintWindow fallback for owned window timed out after {timeout:?}"
        ))),
        Err(RecvTimeoutError::Disconnected) => Err(XCapError::new(
            "GDI PrintWindow fallback thread disconnected before returning an image",
        )),
    }
}

fn capture_owned_window_via_gdi(hwnd: HWND, timeout: Duration) -> XCapResult<RgbaImage> {
    let mut pid = 0;
    let owner_tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if owner_tid == 0 {
        return Err(windows::core::Error::from_thread().into());
    }

    if pid == unsafe { GetCurrentProcessId() } {
        if owner_tid == unsafe { GetCurrentThreadId() } {
            return super::gdi::capture_window(hwnd);
        }
        return super::gdi::copy_window_dc(hwnd);
    }

    let raw_hwnd = hwnd.0 as usize;
    let Some(reservation) = reserve_gdi_fallback(&ACTIVE_GDI_FALLBACKS, raw_hwnd)? else {
        // A stalled PrintWindow can hold its slot indefinitely. Use the window
        // DC when no slot is available so unrelated windows can still be captured.
        return super::gdi::copy_window_dc(hwnd);
    };

    let start = Instant::now();
    // Fast-fail if the remote UI thread is hung or waiting on the caller
    // without spawning a blocked worker thread.
    let probe_timeout_ms = timeout
        .as_millis()
        .min(u128::from(OWNED_WINDOW_RESPONSIVENESS_TIMEOUT_MS)) as u32;
    let mut response = 0usize;
    let responded = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            probe_timeout_ms,
            Some(&mut response),
        )
    };
    if responded.0 == 0 {
        return Err(XCapError::new(
            "Target owned window did not respond before GDI PrintWindow fallback",
        ));
    }

    let remaining = timeout.saturating_sub(start.elapsed());
    if remaining.is_zero() {
        return Err(XCapError::new(format!(
            "GDI PrintWindow fallback for owned window timed out after {timeout:?}"
        )));
    }

    run_with_timeout(remaining, move || {
        // The caller can time out while PrintWindow still owns GDI resources.
        let _reservation = reservation;
        super::gdi::capture_window(HWND(raw_hwnd as *mut c_void))
    })
}

pub(super) fn capture_window(hwnd: HWND) -> XCapResult<RgbaImage> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let mut window_items = WINDOW_GRAPHICS_CAPTURE_ITEM.lock()?;
    let key = hwnd.0 as usize;
    if let Some(item) = window_items.get(&key) {
        wgc_capture(item, None)
    } else {
        let item: GraphicsCaptureItem = match unsafe { interop.CreateForWindow(hwnd) } {
            Ok(item) => item,
            Err(error) if should_fallback_to_gdi_for_owned_window(hwnd, &error) => {
                drop(window_items);
                log::debug!(
                    "WGC CreateForWindow returned E_INVALIDARG for owned window {:?}; falling back to GDI PrintWindow",
                    hwnd
                );
                return capture_owned_window_via_gdi(hwnd, OWNED_WINDOW_GDI_FALLBACK_TIMEOUT);
            }
            Err(error) => return Err(error.into()),
        };
        window_items.insert(key, item.clone());
        wgc_capture(&item, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_accepts_a_valid_frame_after_a_read_error() {
        let (sender, receiver) = channel();
        sender.send(Err(XCapError::new("failed frame"))).unwrap();
        sender
            .send(Ok(FrameRead::Complete(Frame::new(1, 1, vec![1; 4]))))
            .unwrap();

        let result = wait_for_frame(
            &receiver,
            Instant::now() + Duration::from_secs(3),
            &mut None,
        );
        assert!(matches!(result, Ok(FrameRead::Complete(frame)) if frame.raw == [1; 4]));
    }

    #[test]
    fn screenshot_reports_the_last_read_error_on_disconnect() {
        let (sender, receiver) = channel();
        sender.send(Err(XCapError::new("first failure"))).unwrap();
        sender.send(Err(XCapError::new("latest failure"))).unwrap();
        drop(sender);

        let Err(error) = wait_for_frame(
            &receiver,
            Instant::now() + Duration::from_secs(3),
            &mut None,
        ) else {
            panic!("expected the callback to disconnect");
        };
        assert!(error.to_string().contains("callback disconnected"));
        assert!(error.to_string().ends_with("latest failure"));
    }

    #[test]
    fn screenshot_timeout_preserves_read_error_across_resize() {
        let (sender, receiver) = channel();
        sender.send(Err(XCapError::new("failed frame"))).unwrap();
        sender
            .send(Ok(FrameRead::Resize(SizeInt32 {
                Width: 640,
                Height: 480,
            })))
            .unwrap();

        let mut last_read_error = None;
        let result = wait_for_frame(
            &receiver,
            Instant::now() + Duration::from_secs(3),
            &mut last_read_error,
        );
        assert!(matches!(result, Ok(FrameRead::Resize(_))));

        let (_sender, receiver) = channel();
        let Err(error) = wait_for_frame(&receiver, Instant::now(), &mut last_read_error) else {
            panic!("expected the rebuilt frame pool to time out");
        };
        assert!(error.to_string().contains("within 3 seconds"));
        assert!(error.to_string().ends_with("failed frame"));
    }

    #[test]
    fn owned_window_gdi_fallback_requires_e_invalidarg_and_valid_owner() {
        use windows::{
            Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
            },
            core::w,
        };

        let access_denied =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x80070005u32 as i32));
        let invalid_arg = windows::core::Error::from_hresult(E_INVALIDARG);

        assert!(!should_fallback_to_gdi_for_owned_window(
            HWND(std::ptr::null_mut()),
            &access_denied
        ));
        assert!(!should_fallback_to_gdi_for_owned_window(
            HWND(std::ptr::null_mut()),
            &invalid_arg
        ));

        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("xcap-test-owner"),
                WS_POPUP,
                0,
                0,
                16,
                16,
                None,
                None,
                None,
                None,
            )
        }
        .expect("failed to create hidden owner window");
        let _owner_guard = guard(owner, |hwnd| {
            let _ = unsafe { DestroyWindow(hwnd) };
        });

        let owned = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("xcap-test-owned"),
                WS_POPUP,
                0,
                0,
                16,
                16,
                Some(owner),
                None,
                None,
                None,
            )
        }
        .expect("failed to create hidden owned window");
        let _owned_guard = guard(owned, |hwnd| {
            let _ = unsafe { DestroyWindow(hwnd) };
        });

        assert_eq!(unsafe { GetWindow(owned, GW_OWNER) }.ok(), Some(owner));
        assert!(should_fallback_to_gdi_for_owned_window(owned, &invalid_arg));
        assert!(!should_fallback_to_gdi_for_owned_window(
            owned,
            &access_denied
        ));
        assert!(!should_fallback_to_gdi_for_owned_window(
            owner,
            &invalid_arg
        ));
    }

    #[test]
    fn gdi_fallback_rejects_duplicate_windows_and_limits_concurrency() {
        let active = Mutex::new(HashSet::new());
        let mut reservations: Vec<_> = (0..MAX_ACTIVE_GDI_FALLBACKS - 1)
            .map(|hwnd| reserve_gdi_fallback(&active, hwnd).unwrap())
            .collect();

        assert!(reserve_gdi_fallback(&active, 0).is_err());
        reservations.push(reserve_gdi_fallback(&active, MAX_ACTIVE_GDI_FALLBACKS - 1).unwrap());
        assert!(
            reserve_gdi_fallback(&active, MAX_ACTIVE_GDI_FALLBACKS)
                .unwrap()
                .is_none()
        );

        drop(reservations.pop());
        assert!(
            reserve_gdi_fallback(&active, MAX_ACTIVE_GDI_FALLBACKS - 1)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn owned_window_gdi_fallback_bounds_wait_time() {
        static ACTIVE: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(Mutex::default);
        let fast = run_with_timeout(Duration::from_secs(1), || Ok(42u32));
        assert_eq!(fast.unwrap(), 42);

        let (release_tx, release_rx) = channel::<()>();
        let (finished_tx, finished_rx) = channel::<()>();
        let reservation = reserve_gdi_fallback(&ACTIVE, 1).unwrap().unwrap();
        let started = Instant::now();
        let Err(error) = run_with_timeout(Duration::from_millis(25), move || {
            let _ = release_rx.recv();
            drop(reservation);
            let _ = finished_tx.send(());
            Ok(())
        }) else {
            panic!("expected slow fallback task to time out");
        };
        let elapsed = started.elapsed();
        assert!(reserve_gdi_fallback(&ACTIVE, 1).is_err());
        let _ = release_tx.send(());
        finished_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(reserve_gdi_fallback(&ACTIVE, 1).unwrap().is_some());

        assert!(error.to_string().contains("timed out"));
        assert!(
            elapsed < Duration::from_secs(1),
            "fallback wait was not bounded: {elapsed:?}"
        );
    }
}
