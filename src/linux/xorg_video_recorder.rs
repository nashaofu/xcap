use std::{sync::Arc, thread, time::Duration};

use super::impl_monitor::ImplMonitor;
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
pub struct XorgVideoRecorder(Arc<Recorder>);

impl XorgVideoRecorder {
    pub fn new(monitor: ImplMonitor) -> XCapResult<(Self, FrameReceiver)> {
        let (delivery, receiver) = DeliveryGate::new(2, None, None);
        let recorder = Self(Arc::new(Recorder {
            delivery: delivery.clone(),
        }));
        thread::Builder::new().spawn(move || {
            while let Some(generation) = delivery.wait_for_generation() {
                match monitor.capture_image() {
                    Ok(image) => {
                        let (width, height) = image.dimensions();
                        delivery.deliver(generation, Frame::new(width, height, image.into_raw()));
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => {
                        log::error!("Failed to capture Xorg frame: {error}");
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        })?;
        Ok((recorder, receiver))
    }

    pub fn start(&self) -> XCapResult<()> {
        let delivery = &self.0.delivery;
        if !delivery.is_connected() {
            return Err(XCapError::new("Xorg recorder disconnected"));
        }
        if delivery.running_generation().is_none() {
            delivery.start();
        }
        Ok(())
    }

    pub fn stop(&self) -> XCapResult<()> {
        self.0.delivery.stop();
        Ok(())
    }
}
