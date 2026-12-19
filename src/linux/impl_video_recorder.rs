use crate::{FrameReceiver, XCapResult};

use super::{
    impl_monitor::ImplMonitor, wayland::video_recorder::WaylandVideoRecorder,
    xorg::video_recorder::XorgVideoRecorder,
};

#[derive(Debug, Clone)]
pub enum ImplVideoRecorder {
    Xorg(XorgVideoRecorder),
    Wayland(WaylandVideoRecorder),
}

impl ImplVideoRecorder {
    pub fn new(monitor: ImplMonitor) -> XCapResult<(Self, FrameReceiver)> {
        match monitor {
            ImplMonitor::Xorg(monitor) => {
                let (recorder, receiver) = XorgVideoRecorder::new(monitor)?;
                Ok((Self::Xorg(recorder), receiver))
            }
            ImplMonitor::Wayland(_) | ImplMonitor::XWayland(_) => {
                let (recorder, receiver) = WaylandVideoRecorder::new(monitor)?;
                Ok((Self::Wayland(recorder), receiver))
            }
        }
    }

    pub fn start(&self) -> XCapResult<()> {
        match self {
            ImplVideoRecorder::Xorg(recorder) => recorder.start(),
            ImplVideoRecorder::Wayland(recorder) => recorder.start(),
        }
    }

    pub fn stop(&self) -> XCapResult<()> {
        match self {
            ImplVideoRecorder::Xorg(recorder) => recorder.stop(),
            ImplVideoRecorder::Wayland(recorder) => recorder.stop(),
        }
    }
}

/// Run in a logged-in desktop session, selecting the first monitor in the portal.
#[test]
#[ignore = "requires a live Linux desktop and recording permission"]
fn linux_recording_smoke() -> XCapResult<()> {
    use std::{sync::mpsc::TryRecvError, time::Duration};
    let monitor = crate::Monitor::all()?
        .into_iter()
        .next()
        .expect("no monitors");
    let (recorder, receiver) = monitor.video_recorder()?;
    for _ in 0..2 {
        recorder.start()?;
        let frame = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(frame.width > 0 && frame.height > 0);
        assert_eq!(
            frame.raw.len(),
            frame.width as usize * frame.height as usize * 4
        );
        recorder.stop()?;
        assert_eq!(receiver.try_recv().unwrap_err(), TryRecvError::Empty);
    }
    drop(receiver);
    assert!(recorder.start().is_err());
    Ok(())
}
