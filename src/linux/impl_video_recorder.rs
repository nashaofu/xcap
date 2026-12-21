use crate::{FrameReceiver, XCapResult};

use super::{
    impl_monitor::ImplMonitor,
    wayland::{native_video_recorder::NativeVideoRecorder, video_recorder::WaylandVideoRecorder},
    x11::video_recorder::X11VideoRecorder,
};

#[derive(Debug, Clone)]
pub enum ImplVideoRecorder {
    X11(X11VideoRecorder),
    Wayland(WaylandVideoRecorder),
    NativeWayland(NativeVideoRecorder),
}

impl ImplVideoRecorder {
    pub fn new(monitor: ImplMonitor) -> XCapResult<(Self, FrameReceiver)> {
        match monitor {
            ImplMonitor::X11(monitor) => {
                let (recorder, receiver) = X11VideoRecorder::new(monitor)?;
                Ok((Self::X11(recorder), receiver))
            }
            ImplMonitor::Wayland(ref output) if NativeVideoRecorder::supported()? => {
                let (recorder, receiver) = NativeVideoRecorder::new(output.clone())?;
                Ok((Self::NativeWayland(recorder), receiver))
            }
            ImplMonitor::Wayland(_) | ImplMonitor::XWayland(_) => {
                let (recorder, receiver) = WaylandVideoRecorder::new(monitor)?;
                Ok((Self::Wayland(recorder), receiver))
            }
        }
    }

    pub fn start(&self) -> XCapResult<()> {
        match self {
            ImplVideoRecorder::X11(recorder) => recorder.start(),
            ImplVideoRecorder::Wayland(recorder) => recorder.start(),
            ImplVideoRecorder::NativeWayland(recorder) => recorder.start(),
        }
    }

    pub fn stop(&self) -> XCapResult<()> {
        match self {
            ImplVideoRecorder::X11(recorder) => recorder.stop(),
            ImplVideoRecorder::Wayland(recorder) => recorder.stop(),
            ImplVideoRecorder::NativeWayland(recorder) => {
                recorder.stop();
                Ok(())
            }
        }
    }
}

/// Run in a logged-in desktop session. If prompted, select the first monitor.
#[test]
#[ignore = "requires a live Linux desktop and recording permission"]
fn linux_recording_smoke() -> XCapResult<()> {
    use std::{sync::mpsc::TryRecvError, time::Duration};
    let monitor = crate::Monitor::all()?
        .into_iter()
        .next()
        .expect("no monitors");
    let (recorder, receiver) = monitor.video_recorder()?;
    // The shared-memory path explicitly requests successive frames. A portal
    // stream may supply only the initial frame when the desktop stays static.
    let frame_count = if NativeVideoRecorder::supported()? {
        2
    } else {
        1
    };
    for _ in 0..2 {
        recorder.start()?;
        for _ in 0..frame_count {
            let frame = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(frame.width > 0 && frame.height > 0);
            assert_eq!(
                frame.raw.len(),
                frame.width as usize * frame.height as usize * 4
            );
        }
        recorder.stop()?;
        assert_eq!(receiver.try_recv().unwrap_err(), TryRecvError::Empty);
    }
    drop(receiver);
    assert!(recorder.start().is_err());
    Ok(())
}
