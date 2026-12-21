use std::{
    io::ErrorKind,
    os::fd::{AsFd, OwnedFd},
};

use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};

use super::{MonitorInfo, Session, State, wayland_error};
use crate::{
    XCapResult,
    platform::wayland::protocols::kwin::{
        zkde_screencast_stream_unstable_v1::{self, ZkdeScreencastStreamUnstableV1},
        zkde_screencast_unstable_v1::{Pointer, ZkdeScreencastUnstableV1},
    },
};

pub(in crate::platform) struct KWinStream {
    stream: ZkdeScreencastStreamUnstableV1,
    session: Session,
}

impl KWinStream {
    pub(in crate::platform) fn open(output: &MonitorInfo) -> XCapResult<Self> {
        if super::has_inherited_socket() {
            return Err(wayland_error(
                "KWin recording requires a dedicated Wayland connection",
            ));
        }
        let mut session = Session::new().map_err(wayland_error)?;
        session.refresh()?;
        let (name, version) = session.state.kwin_screencast.ok_or_else(|| {
            wayland_error("KWin native screencast interface unavailable to this application")
        })?;
        let target = session
            .state
            .outputs
            .iter()
            .find(|candidate| output.matches_output(candidate.global_name, &candidate.name))
            .ok_or_else(|| wayland_error("KWin output disconnected or replaced"))?;
        let queue = session.queue.handle();
        let manager = session.registry.bind::<ZkdeScreencastUnstableV1, _, _>(
            name,
            version.min(6),
            &queue,
            (),
        );
        let stream = manager.stream_output(&target.proxy, Pointer::Hidden as u32, &queue, ());
        manager.destroy();
        let mut capture = Self { stream, session };
        capture
            .session
            .wait_until(|state| state.kwin_node.is_some())?;
        Ok(capture)
    }

    pub(in crate::platform) fn node(&self) -> u32 {
        self.session.state.kwin_node.expect("KWin stream is ready")
    }

    pub(in crate::platform) fn serial(&self) -> Option<u64> {
        self.session.state.kwin_serial
    }

    pub(in crate::platform) fn poll_fd(&self) -> XCapResult<OwnedFd> {
        self.session
            .connection
            .as_fd()
            .try_clone_to_owned()
            .map_err(wayland_error)
    }

    pub(in crate::platform) fn dispatch(&mut self) -> XCapResult<()> {
        if let Some(guard) = self.session.queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(error))
                    if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(wayland_error(error)),
            }
        }
        self.session
            .queue
            .dispatch_pending(&mut self.session.state)
            .map_err(wayland_error)?;
        match self.session.state.failure.take() {
            Some(error) => Err(wayland_error(error)),
            None => Ok(()),
        }
    }
}

impl Drop for KWinStream {
    fn drop(&mut self) {
        self.stream.close();
        let _ = self.session.connection.flush();
    }
}

delegate_noop!(State: ignore ZkdeScreencastUnstableV1);

impl Dispatch<ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZkdeScreencastStreamUnstableV1,
        event: zkde_screencast_stream_unstable_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zkde_screencast_stream_unstable_v1::Event;
        match event {
            Event::Created { node } => state.kwin_node = Some(node),
            Event::Serial {
                object_serial_hi,
                object_serial_low,
            } => {
                state.kwin_serial =
                    Some((u64::from(object_serial_hi) << 32) | u64::from(object_serial_low));
            }
            Event::Closed => state.failure = Some("KWin screencast closed".into()),
            Event::Failed { error } => state.failure = Some(error),
        }
    }
}
