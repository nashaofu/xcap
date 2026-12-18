use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::DirectXPixelFormat,
    },
    Win32::{
        Graphics::Gdi::HMONITOR, System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop,
    },
    core::{Error as WindowsError, IInspectable, factory},
};

use crate::{
    XCapResult,
    video_recorder::{CaptureRegion, DeliveryGate, FrameBufferPool, VideoRecorderOptions},
};

use super::wgc::{WgcDevice, get_next_frame, release_if_removed, with_wgc_device};

#[derive(Debug)]
struct WgcRuntime {
    device: WgcDevice,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    session_closed: bool,
    pool_closed: bool,
}

impl WgcRuntime {
    fn close(&mut self) -> XCapResult<()> {
        let session = if self.session_closed {
            Ok(())
        } else {
            self.session.Close().map(|()| self.session_closed = true)
        };
        let pool = if self.pool_closed {
            Ok(())
        } else {
            self.frame_pool.Close().map(|()| self.pool_closed = true)
        };
        session.and(pool).map_err(Into::into)
    }
}

impl Drop for WgcRuntime {
    fn drop(&mut self) {
        self.close().unwrap_or_else(|error| {
            log::error!("Failed to close WgcRuntime: {error}");
        });
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ImplVideoRecorder {
    item: GraphicsCaptureItem,
    runtime: Arc<Mutex<Option<WgcRuntime>>>,
    gate: Arc<DeliveryGate>,
    fps_cap: Option<u32>,
    region: Option<CaptureRegion>,
    buffer_pool: Option<FrameBufferPool>,
    created: Instant,
}

impl ImplVideoRecorder {
    fn create_runtime(&self, generation: u64) -> XCapResult<WgcRuntime> {
        with_wgc_device(|device| self.create_runtime_on(generation, device))
    }

    fn create_runtime_on(&self, generation: u64, device: &WgcDevice) -> XCapResult<WgcRuntime> {
        let item_size = self.item.Size()?;
        let (x, y, width, height) = match self.region {
            Some(region) => {
                let x = region.x.min(item_size.Width as u32 - 1);
                let y = region.y.min(item_size.Height as u32 - 1);
                let width = region.width.clamp(1, item_size.Width as u32 - x);
                let height = region.height.clamp(1, item_size.Height as u32 - y);
                (x, y, width, height)
            }
            None => (0, 0, item_size.Width as u32, item_size.Height as u32),
        };
        let region = CaptureRegion {
            x,
            y,
            width,
            height,
        };

        let direct3d_device = device.direct3d_device()?;

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &direct3d_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            item_size,
        )?;

        let gate = self.gate.clone();
        let buffer_pool = self.buffer_pool.clone();
        let created = self.created;
        let callback_device = device.clone();

        frame_pool.FrameArrived(
            &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                move |frame_pool, _| {
                    let now = created.elapsed();
                    let mut frame =
                        get_next_frame(frame_pool, &callback_device, region, buffer_pool.as_ref())
                            .map_err(|error| {
                                log::error!("wgc get_next_frame failed: {error}");
                                WindowsError::empty()
                            })?;
                    frame.timestamp = now;

                    gate.deliver(generation, frame);

                    Ok(())
                },
            ),
        )?;

        let session = frame_pool.CreateCaptureSession(&self.item)?;
        // Best-effort: these may fail on older Windows builds or without capabilities
        if let Err(e) = session.SetIsBorderRequired(false) {
            log::debug!("SetIsBorderRequired(false) failed (non-fatal): {:?}", e);
        }
        if let Err(e) = session.SetIsCursorCaptureEnabled(false) {
            log::debug!(
                "SetIsCursorCaptureEnabled(false) failed (non-fatal): {:?}",
                e
            );
        }

        let min_update_interval = match self.fps_cap {
            // Some Windows builds retain the default throttle for intervals below 1 ms.
            None => Some(Duration::from_millis(1)),
            // The system default can miss 60 fps on a faster display. Leave
            // headroom for compositor timing and enforce the cap in the queue.
            Some(fps) if fps >= 60 => Some(Duration::from_secs_f64(0.5 / f64::from(fps))),
            Some(_) => None,
        };
        if let Some(interval) = min_update_interval
            && let Ok(interval) = TimeSpan::try_from(interval)
            && let Err(e) = session.SetMinUpdateInterval(interval)
        {
            log::debug!("SetMinUpdateInterval failed, using system default: {e:?}");
        }

        Ok(WgcRuntime {
            device: device.clone(),
            frame_pool,
            session,
            session_closed: false,
            pool_closed: false,
        })
    }

    pub fn new(
        h_monitor: HMONITOR,
        options: VideoRecorderOptions,
        fps_cap: Option<u32>,
    ) -> XCapResult<(Self, crate::FrameReceiver)> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item = unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(h_monitor)? };

        let (gate, rx) = DeliveryGate::new(
            options
                .channel_capacity
                .map(|c| c.clamp(1, 16))
                .unwrap_or(1),
            fps_cap,
            options.buffer_pool.clone(),
        );

        let recorder = Self {
            item,
            runtime: Arc::new(Mutex::new(None)),
            gate,
            fps_cap,
            region: options.region,
            buffer_pool: options.buffer_pool,
            created: Instant::now(),
        };

        Ok((recorder, rx))
    }

    pub fn start(&self) -> XCapResult<()> {
        let mut runtime = self.runtime.lock()?;
        if let Some(current) = runtime.as_mut() {
            if !current.device.is_removed() {
                return if self.gate.is_running() {
                    Ok(())
                } else {
                    Err(crate::XCapError::new("WGC cleanup is pending; retry stop"))
                };
            }
            // A removed device stops frame callbacks; rebuild on a new device.
            // Its session can't deliver frames, so drop it even if Close fails.
            self.gate.stop();
            if let Err(error) = current.close() {
                log::warn!("Failed to close WgcRuntime on a removed device: {error}");
            }
            *runtime = None;
        }

        let generation = self.gate.start();
        let new_runtime = match self.create_runtime(generation) {
            Ok(runtime) => runtime,
            Err(error) => {
                self.gate.stop();
                return Err(error);
            }
        };
        *runtime = Some(new_runtime);
        if let Err(error) = runtime.as_ref().unwrap().session.StartCapture() {
            self.gate.stop();
            let mut error = error.into();
            if let Some(current) = runtime.as_mut() {
                error = release_if_removed(&current.device, error);
                if current.close().is_ok() {
                    *runtime = None;
                }
            }
            return Err(error);
        }

        Ok(())
    }

    pub fn stop(&self) -> XCapResult<()> {
        let mut runtime = self.runtime.lock()?;
        self.gate.stop();

        if let Some(current) = runtime.as_mut() {
            current.close()?;
            *runtime = None;
        }

        Ok(())
    }
}
