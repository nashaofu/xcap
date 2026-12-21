use std::{
    env,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use super::screencopy::{MonitorInfo, OutputCapture};
use crate::{
    FrameReceiver, XCapError, XCapResult,
    video_recorder::{DeliveryGate, Frame},
};

#[derive(Debug)]
struct Recorder {
    delivery: Arc<DeliveryGate>,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.delivery.close();
    }
}

#[derive(Debug, Clone)]
pub(crate) struct NativeVideoRecorder(Arc<Recorder>);

impl NativeVideoRecorder {
    pub(crate) fn supported() -> XCapResult<bool> {
        let cosmic = ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"]
            .iter()
            .filter_map(|name| env::var(name).ok())
            .any(|desktops| {
                desktops
                    .split(':')
                    .any(|desktop| desktop.trim().eq_ignore_ascii_case("COSMIC"))
            });
        Ok(cosmic && OutputCapture::supported()?)
    }

    pub(crate) fn new(output: MonitorInfo) -> XCapResult<(Self, FrameReceiver)> {
        let (delivery, receiver) = DeliveryGate::new(2, None, None);
        let recorder = Self(Arc::new(Recorder {
            delivery: delivery.clone(),
        }));
        thread::Builder::new().spawn(move || {
            while let Some(generation) = delivery.wait_for_generation() {
                if let Err(error) = record(&output, &delivery, generation) {
                    log::error!("Failed to capture Wayland frame: {error}");
                    delivery.fail_running_generation(generation);
                }
            }
        })?;
        Ok((recorder, receiver))
    }

    pub(crate) fn start(&self) -> XCapResult<()> {
        self.0
            .delivery
            .start_if_connected()
            .map(|_| ())
            .ok_or_else(|| XCapError::new("Wayland recorder disconnected"))
    }

    pub(crate) fn stop(&self) {
        self.0.delivery.stop();
    }
}

fn record(output: &MonitorInfo, delivery: &DeliveryGate, generation: u64) -> XCapResult<()> {
    let mut capture = OutputCapture::open(output)?;
    while delivery.accepts(generation) {
        // Limit shared-memory copies even when the compositor can supply frames faster.
        let next_frame = Instant::now() + Duration::from_secs(1) / 30;
        let image = capture.frame()?;
        let (width, height) = image.dimensions();
        delivery.deliver(generation, Frame::new(width, height, image.into_raw()));
        thread::sleep(next_frame.saturating_duration_since(Instant::now()));
    }
    Ok(())
}
