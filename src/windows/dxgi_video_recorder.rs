use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::Graphics::{
        Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_SINGLETHREADED,
            D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        },
        Dxgi::{
            DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice, IDXGIOutput1,
            IDXGIOutputDuplication, IDXGIResource,
        },
        Gdi::HMONITOR,
    },
    core::Interface,
};

use crate::{
    XCapError, XCapResult,
    video_recorder::{CaptureRegion, DeliveryGate, FrameBufferPool, VideoRecorderOptions},
};

use super::utils::{create_d3d_device, texture_to_frame};

#[derive(Debug, Clone)]
pub(crate) struct ImplVideoRecorder {
    worker: Arc<Worker>,
    region: Option<CaptureRegion>,
    buffer_pool: Option<FrameBufferPool>,
    created: Instant,
}

#[derive(Debug)]
struct Worker {
    gate: Arc<DeliveryGate>,
    handle: Mutex<Option<thread::JoinHandle<()>>>,
    running: Mutex<bool>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.gate.close();
        if let Some(handle) = self
            .handle
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }
}

impl ImplVideoRecorder {
    pub fn new(
        h_monitor: HMONITOR,
        options: VideoRecorderOptions,
    ) -> XCapResult<(Self, crate::FrameReceiver)> {
        // `VideoRecorderOptions::output_size` is a macOS compositor hint with
        // no DXGI equivalent: `OutputSize::Logical` is deliberately ignored,
        // this backend copies a sub-region at native resolution, and the
        // caller downscales the delivered frames itself.
        unsafe {
            let d3d_device = create_d3d_device(
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED,
            )?;
            let dxgi_device = d3d_device.cast::<IDXGIDevice>()?;
            let d3d_context = d3d_device.GetImmediateContext()?;

            let adapter = dxgi_device.GetAdapter()?;

            let mut output_index = 0;
            loop {
                let output = adapter.EnumOutputs(output_index)?;
                output_index += 1;
                let output_desc = output.GetDesc()?;

                let output1 = output.cast::<IDXGIOutput1>()?;
                let duplication = output1.DuplicateOutput(&dxgi_device)?;

                if output_desc.Monitor == h_monitor {
                    let channel_cap = options
                        .channel_capacity
                        .map(|c| c.clamp(1, 16))
                        .unwrap_or(1);
                    let (gate, sx) = DeliveryGate::new(
                        channel_cap,
                        Duration::from_secs_f64(1.0 / options.fps.clamp(1, 60) as f64),
                        options.buffer_pool.clone(),
                    );
                    let s = Self {
                        worker: Arc::new(Worker {
                            gate,
                            handle: Mutex::new(None),
                            running: Mutex::new(false),
                        }),
                        region: options.region,
                        buffer_pool: options.buffer_pool,
                        created: Instant::now(),
                    };
                    s.spawn_worker(d3d_device, d3d_context, duplication)?;
                    return Ok((s, sx));
                }
            }
        }
    }

    fn spawn_worker(
        &self,
        d3d_device: ID3D11Device,
        d3d_context: ID3D11DeviceContext,
        duplication: IDXGIOutputDuplication,
    ) -> XCapResult<()> {
        let gate = self.worker.gate.clone();
        let region = self.region;
        let buffer_pool = self.buffer_pool.clone();
        let created = self.created;
        let mut handle = self.worker.handle.lock()?;
        *handle = Some(thread::spawn(move || {
            let _close = scopeguard::guard(&gate, |gate| gate.close());
            let result = (|| -> XCapResult<()> {
                while let Some(generation) = gate.wait_for_generation() {
                    let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
                    let mut resource: Option<IDXGIResource> = None;
                    unsafe {
                        match duplication.AcquireNextFrame(200, &mut frame_info, &mut resource) {
                            Err(err) => {
                                if err.code() != DXGI_ERROR_WAIT_TIMEOUT {
                                    return Err(err.into());
                                }
                            }
                            _ => {
                                let release = scopeguard::guard(&duplication, |duplication| {
                                    let _ = duplication.ReleaseFrame();
                                });
                                if frame_info.LastPresentTime != 0 {
                                    let resource = resource
                                        .ok_or(XCapError::new("AcquireNextFrame failed"))?;
                                    let source_texture = resource.cast::<ID3D11Texture2D>()?;
                                    let mut source_texture_desc = D3D11_TEXTURE2D_DESC::default();
                                    source_texture.GetDesc(&mut source_texture_desc);

                                    let now = created.elapsed();
                                    let (x, y, width, height) = match region {
                                        Some(region) => {
                                            let x = region.x.min(source_texture_desc.Width - 1);
                                            let y = region.y.min(source_texture_desc.Height - 1);
                                            let width = region
                                                .width
                                                .clamp(1, source_texture_desc.Width - x);
                                            let height = region
                                                .height
                                                .clamp(1, source_texture_desc.Height - y);
                                            (x, y, width, height)
                                        }
                                        None => (
                                            0,
                                            0,
                                            source_texture_desc.Width,
                                            source_texture_desc.Height,
                                        ),
                                    };

                                    let mut frame = texture_to_frame(
                                        &d3d_device,
                                        &d3d_context,
                                        &source_texture,
                                        x,
                                        y,
                                        width,
                                        height,
                                        buffer_pool.as_ref(),
                                    )?;
                                    // Stamp capture time, not delivery time: the
                                    // conversion above can take longer than a frame.
                                    frame.timestamp = now;
                                    gate.deliver(generation, frame);
                                }

                                scopeguard::ScopeGuard::into_inner(release).ReleaseFrame()?;
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                log::error!("DXGI capture stopped: {error}");
            }
        }));

        Ok(())
    }

    pub fn start(&self) -> XCapResult<()> {
        let mut running = self.worker.running.lock()?;
        if !self.worker.gate.is_connected() {
            return Err(XCapError::new("DXGI frame stream is disconnected"));
        }
        if !*running {
            self.worker.gate.start();
            *running = true;
        }

        Ok(())
    }

    pub fn stop(&self) -> XCapResult<()> {
        let mut running = self.worker.running.lock()?;
        if *running {
            self.worker.gate.stop();
            *running = false;
        }

        Ok(())
    }
}
