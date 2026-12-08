use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Graphics::Gdi::HMONITOR,
        System::WinRT::{
            Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::{Error as WindowsError, IInspectable, Interface, factory},
};

use crate::{
    XCapResult,
    video_recorder::{CaptureRegion, DeliveryGate, FrameBufferPool, VideoRecorderOptions},
};

use super::wgc::{IDXGIDEVICE, get_next_frame};

#[derive(Debug)]
struct WgcRuntime {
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
    region: Option<CaptureRegion>,
    buffer_pool: Option<FrameBufferPool>,
    created: Instant,
}

impl ImplVideoRecorder {
    fn create_runtime(&self, generation: u64) -> XCapResult<WgcRuntime> {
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

        let device = {
            let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&*IDXGIDEVICE)? };
            inspectable.cast::<IDirect3DDevice>()?
        };

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            item_size,
        )?;

        let gate = self.gate.clone();
        let buffer_pool = self.buffer_pool.clone();
        let created = self.created;

        frame_pool.FrameArrived(
            &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                move |frame_pool, _| {
                    let now = created.elapsed();
                    let mut frame =
                        get_next_frame(frame_pool, x, y, width, height, buffer_pool.as_ref())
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

        Ok(WgcRuntime {
            frame_pool,
            session,
            session_closed: false,
            pool_closed: false,
        })
    }

    pub fn new(
        h_monitor: HMONITOR,
        options: VideoRecorderOptions,
    ) -> XCapResult<(Self, crate::FrameReceiver)> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item = unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(h_monitor)? };

        let (gate, rx) = DeliveryGate::new(
            options
                .channel_capacity
                .map(|c| c.clamp(1, 16))
                .unwrap_or(1),
            Duration::from_secs_f64(1.0 / options.fps.clamp(1, 60) as f64),
            options.buffer_pool.clone(),
        );

        let recorder = Self {
            item,
            runtime: Arc::new(Mutex::new(None)),
            gate,
            region: options.region,
            buffer_pool: options.buffer_pool,
            created: Instant::now(),
        };

        Ok((recorder, rx))
    }

    pub fn start(&self) -> XCapResult<()> {
        let mut runtime = self.runtime.lock()?;
        if runtime.is_some() {
            return if self.gate.is_running() {
                Ok(())
            } else {
                Err(crate::XCapError::new("WGC cleanup is pending; retry stop"))
            };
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
            if let Some(current) = runtime.as_mut() {
                if current.close().is_ok() {
                    *runtime = None;
                }
            }
            return Err(error.into());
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
