use std::{sync::Arc, thread, time::Duration};

use xcb::{Connection, randr::Output, x::Window};

use super::{
    impl_monitor::ImplMonitor,
    utils::{get_xcb_connection_and_index, monitor_info},
    xorg_capture::capture_on,
};
use crate::{
    FrameReceiver, XCapError, XCapResult,
    video_recorder::{DeliveryGate, Frame},
};

struct Capture {
    conn: Connection,
    root: Window,
}

impl Capture {
    fn open() -> XCapResult<Self> {
        let (conn, index) = get_xcb_connection_and_index()?;
        let root = conn
            .get_setup()
            .roots()
            .nth(index as usize)
            .ok_or_else(|| XCapError::new("Missing X11 screen"))?
            .root();
        Ok(Self { conn, root })
    }

    fn frame(&self, output: Output) -> XCapResult<image::RgbaImage> {
        // Keep the connection but refresh geometry to handle hotplug and mode changes.
        let info = monitor_info(&self.conn, self.root, output)?;
        capture_on(
            &self.conn,
            self.root,
            info.x().into(),
            info.y().into(),
            info.width().into(),
            info.height().into(),
        )
    }
}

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
        let output = monitor.xorg_output()?;
        let mut capture: Option<Capture> = None;
        Self::spawn(move || {
            let session = match capture.take() {
                Some(session) => session,
                None => Capture::open()?,
            };
            let image = session.frame(output)?;
            capture = Some(session);
            Ok(image)
        })
    }

    fn spawn(
        mut next_frame: impl FnMut() -> XCapResult<image::RgbaImage> + Send + 'static,
    ) -> XCapResult<(Self, FrameReceiver)> {
        let (delivery, receiver) = DeliveryGate::new(2, None, None);
        let recorder = Self(Arc::new(Recorder {
            delivery: delivery.clone(),
        }));
        thread::Builder::new().spawn(move || {
            while let Some(generation) = delivery.wait_for_generation() {
                match next_frame() {
                    Ok(image) => {
                        let (width, height) = image.dimensions();
                        delivery.deliver(generation, Frame::new(width, height, image.into_raw()));
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => {
                        log::error!("Failed to capture Xorg frame: {error}");
                        delivery.fail_running_generation(generation);
                    }
                }
            }
        })?;
        Ok((recorder, receiver))
    }

    pub fn start(&self) -> XCapResult<()> {
        self.0
            .delivery
            .start_if_connected()
            .map(|_| ())
            .ok_or_else(|| XCapError::new("Xorg recorder disconnected"))
    }

    pub fn stop(&self) -> XCapResult<()> {
        self.0.delivery.stop();
        Ok(())
    }
}

#[test]
fn capture_failure_disconnects_and_restart_recovers() {
    use std::sync::mpsc::{self, RecvTimeoutError};
    let (tx, rx) = mpsc::channel();
    let (recorder, frames) =
        XorgVideoRecorder::spawn(move || rx.recv().unwrap_or(Err(XCapError::new("end")))).unwrap();
    let timeout = Duration::from_secs(3);
    recorder.start().unwrap();
    tx.send(Err(XCapError::new("output removed"))).unwrap();
    assert_eq!(
        frames.recv_timeout(timeout).unwrap_err(),
        RecvTimeoutError::Disconnected
    );
    recorder.start().unwrap();
    tx.send(Ok(image::RgbaImage::new(2, 1))).unwrap();
    assert_eq!(frames.recv_timeout(timeout).unwrap().raw.len(), 8);
    recorder.stop().unwrap();
}

#[test]
fn late_errors_do_not_fail_stopped_or_restarted_sessions() {
    let (gate, rx) = DeliveryGate::new(2, None, None);
    let first = gate.start();
    gate.stop();
    gate.fail_running_generation(first);
    assert_eq!(
        rx.try_recv().unwrap_err(),
        std::sync::mpsc::TryRecvError::Empty
    );
    let second = gate.start();
    gate.fail_running_generation(first);
    gate.deliver(second, Frame::new(1, 1, vec![1; 4]));
    assert_eq!(rx.try_recv().unwrap().raw, vec![1; 4]);
}

#[test]
fn concurrent_start_uses_one_generation() {
    let (gate, receiver) = DeliveryGate::new(2, None, None);
    let barrier = std::sync::Barrier::new(8);
    thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    gate.start_if_connected().unwrap()
                })
            })
            .collect();
        let generation = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>();
        assert!(generation.iter().all(|&g| g == generation[0]));
    });
    drop(receiver);
    assert_eq!(gate.start_if_connected(), None);
}
