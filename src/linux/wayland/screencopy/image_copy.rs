use wayland_client::delegate_noop;
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1::{self as frame, ExtImageCopyCaptureFrameV1},
        ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
        ext_image_copy_capture_session_v1::{self as session, ExtImageCopyCaptureSessionV1},
    },
};

use super::{
    BufferInfo, Connection, Dispatch, Format, MonitorInfo, Proxy, QueueHandle, RgbaImage, Session,
    State, Transform, WEnum, WINDOW_SESSION, XCapError, XCapResult, defer, inherited_session,
    wayland_error,
};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Globals {
    pub(super) toplevel: Option<u32>,
    pub(super) capture: Option<u32>,
    pub(super) output: Option<u32>,
}

impl Globals {
    pub(super) fn supports_windows(&self) -> bool {
        self.toplevel.is_some() && self.capture.is_some()
    }

    fn supports_outputs(&self) -> bool {
        self.output.is_some() && self.capture.is_some()
    }

    pub(super) fn remove(&mut self, name: u32) {
        if self.toplevel == Some(name) {
            self.toplevel = None;
        }
        if self.output == Some(name) {
            self.output = None;
        }
        if self.capture == Some(name) {
            self.capture = None;
        }
    }
}

#[derive(Default)]
struct Constraints {
    size: Option<(u32, u32)>,
    format: Option<Format>,
    complete: bool,
    stopped: bool,
}

#[derive(Default)]
struct Frame {
    transform: Option<WEnum<Transform>>,
    ready: bool,
    failure: Option<WEnum<frame::FailureReason>>,
}

pub(crate) fn capture_window(id: u32) -> XCapResult<RgbaImage> {
    if let Some(session) = inherited_session()?.as_mut() {
        return session.capture_window(id);
    }
    WINDOW_SESSION
        .lock()?
        .as_mut()
        .ok_or_else(|| wayland_error("Window enumeration session is no longer available"))?
        .capture_window(id)
}

impl Session {
    fn capture_window(&mut self, id: u32) -> XCapResult<RgbaImage> {
        self.deadline = Instant::now() + Duration::from_secs(10);
        self.state.failure = None;
        self.sync()?;

        let globals = &self.state.image_copy;
        let window = self.state.windows.capture_handle(id, &self.connection)?;
        let queue = self.queue.handle();
        let toplevel_manager: ExtForeignToplevelImageCaptureSourceManagerV1 = self.registry.bind(
            globals.toplevel.ok_or(XCapError::NotSupported)?,
            1,
            &queue,
            (),
        );
        defer! { toplevel_manager.destroy(); }
        let source = toplevel_manager.create_source(&window, &queue, ());
        defer! { source.destroy(); }
        let capture = self.image_copy_session(&source)?;
        defer! { capture.destroy(); }
        self.copy_image_frame(&capture, &mut None)
    }

    fn image_copy_session(
        &self,
        source: &ExtImageCaptureSourceV1,
    ) -> XCapResult<ExtImageCopyCaptureSessionV1> {
        let queue = self.queue.handle();
        let manager: ExtImageCopyCaptureManagerV1 = self.registry.bind(
            self.state
                .image_copy
                .capture
                .ok_or(XCapError::NotSupported)?,
            1,
            &queue,
            (),
        );
        defer! { manager.destroy(); }
        Ok(manager.create_session(
            source,
            Options::empty(),
            &queue,
            Mutex::new(Constraints::default()),
        ))
    }

    fn copy_image_frame(
        &mut self,
        capture: &ExtImageCopyCaptureSessionV1,
        buffer: &mut Option<super::ShmBuffer>,
    ) -> XCapResult<RgbaImage> {
        let queue = self.queue.handle();
        let constraints = capture
            .data::<Mutex<Constraints>>()
            .ok_or_else(|| wayland_error("Failed to create image capture session"))?;

        // A resize can change the buffer requirements between negotiation and capture.
        for attempt in 0..2 {
            self.wait_until(|_| {
                let constraints = constraints.lock().unwrap();
                constraints.complete || constraints.stopped
            })?;
            let info = {
                let constraints = constraints.lock()?;
                if constraints.stopped {
                    return Err(wayland_error("Image capture session stopped"));
                }
                let (width, height) = constraints
                    .size
                    .ok_or_else(|| wayland_error("Missing image capture dimensions"))?;
                let format = constraints.format.ok_or(XCapError::NotSupported)?;
                let stride = width
                    .checked_mul(4)
                    .ok_or_else(|| wayland_error("Image capture stride overflow"))?;
                BufferInfo {
                    format,
                    width,
                    height,
                    stride,
                }
            };
            if buffer.as_ref().is_none_or(|buffer| buffer.info != info) {
                *buffer = Some(self.shm_buffer(info)?);
            }
            let buffer = buffer.as_ref().expect("capture buffer was allocated");
            let frame = capture.create_frame(&queue, Mutex::new(Frame::default()));
            let frame = scopeguard::guard(frame, |frame| frame.destroy());
            let result = frame
                .data::<Mutex<Frame>>()
                .ok_or_else(|| wayland_error("Failed to create image capture frame"))?;
            frame.attach_buffer(&buffer.proxy);
            frame.damage_buffer(0, 0, info.width as i32, info.height as i32);
            frame.capture();
            self.wait_until(|_| {
                let result = result.lock().unwrap();
                result.ready || result.failure.is_some() || constraints.lock().unwrap().stopped
            })?;
            let result = result.lock()?;
            if result.ready {
                let Some(WEnum::Value(transform)) = result.transform else {
                    return Err(wayland_error("Unknown image capture transform"));
                };
                return buffer.image(false, upright_transform(transform));
            }
            if attempt == 0
                && result.failure == Some(WEnum::Value(frame::FailureReason::BufferConstraints))
            {
                // Drain already-sent constraint updates before submitting another buffer.
                drop(result);
                drop(frame);
                self.sync()?;
                continue;
            }
            if constraints.lock()?.stopped && result.failure.is_none() {
                return Err(wayland_error("Image capture session stopped"));
            }
            return Err(wayland_error(format!(
                "Image capture failed: {:?}",
                result.failure
            )));
        }
        unreachable!("the last capture attempt always returns")
    }
}

pub(in crate::platform) struct OutputCapture {
    capture: ExtImageCopyCaptureSessionV1,
    buffer: Option<super::ShmBuffer>,
    session: Session,
}

impl OutputCapture {
    pub(in crate::platform) fn supported() -> XCapResult<bool> {
        if super::has_inherited_socket() {
            return Ok(false);
        }
        let mut session = Session::new().map_err(wayland_error)?;
        session.sync()?;
        Ok(session.state.shm.is_some() && session.state.image_copy.supports_outputs())
    }

    pub(in crate::platform) fn open(output: &MonitorInfo) -> XCapResult<Self> {
        let mut session = Session::new().map_err(wayland_error)?;
        session.refresh()?;
        let target = session
            .state
            .outputs
            .iter()
            .find(|candidate| output.matches_output(candidate.global_name, &candidate.name))
            .ok_or_else(|| wayland_error("Wayland output disconnected or replaced"))?;
        let queue = session.queue.handle();
        let manager: ExtOutputImageCaptureSourceManagerV1 = session.registry.bind(
            session
                .state
                .image_copy
                .output
                .ok_or(XCapError::NotSupported)?,
            1,
            &queue,
            (),
        );
        defer! { manager.destroy(); }
        let source = manager.create_source(&target.proxy, &queue, ());
        defer! { source.destroy(); }
        let capture = session.image_copy_session(&source)?;
        Ok(Self {
            capture,
            buffer: None,
            session,
        })
    }

    pub(in crate::platform) fn frame(&mut self) -> XCapResult<RgbaImage> {
        self.session.deadline = Instant::now() + Duration::from_secs(2);
        self.session
            .copy_image_frame(&self.capture, &mut self.buffer)
    }
}

impl Drop for OutputCapture {
    fn drop(&mut self) {
        self.capture.destroy();
    }
}

fn upright_transform(applied: Transform) -> Transform {
    // Wayland angles are counterclockwise and transform_image rotates clockwise.
    // For a flip followed by rotation, undoing the operations in reverse order
    // is equivalent to flipping first and applying the original angle.
    match applied {
        Transform::Flipped90 => Transform::Flipped270,
        Transform::Flipped270 => Transform::Flipped90,
        transform => transform,
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, Mutex<Constraints>> for State {
    fn event(
        _: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: session::Event,
        data: &Mutex<Constraints>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut constraints = data.lock().unwrap();
        if constraints.complete && !matches!(event, session::Event::Stopped) {
            *constraints = Constraints::default();
        }
        match event {
            session::Event::BufferSize { width, height } => {
                constraints.size = Some((width, height))
            }
            session::Event::ShmFormat {
                format:
                    WEnum::Value(
                        format @ (Format::Argb8888
                        | Format::Xrgb8888
                        | Format::Abgr8888
                        | Format::Xbgr8888),
                    ),
            } => {
                constraints.format.get_or_insert(format);
            }
            session::Event::Done => constraints.complete = true,
            session::Event::Stopped => constraints.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, Mutex<Frame>> for State {
    fn event(
        _: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: frame::Event,
        data: &Mutex<Frame>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut result = data.lock().unwrap();
        match event {
            frame::Event::Transform { transform } => result.transform = Some(transform),
            frame::Event::Ready => result.ready = true,
            frame::Event::Failed { reason } => result.failure = Some(reason),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(State: ignore ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ignore ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ignore ExtImageCaptureSourceV1);

#[cfg(test)]
mod tests {
    use super::{Transform, upright_transform};
    use crate::platform::wayland::screencopy::transform_image;
    use image::{Rgba, RgbaImage, imageops};

    #[test]
    fn restores_orientation_after_wayland_buffer_transform() {
        let original = RgbaImage::from_fn(3, 2, |x, y| Rgba([(y * 3 + x) as u8, 0, 0, 255]));
        let rotated = imageops::rotate270(&original);
        let flipped_rotated = imageops::rotate270(&imageops::flip_horizontal(&original));
        assert_eq!(
            transform_image(rotated, upright_transform(Transform::_90)),
            original
        );
        assert_eq!(
            transform_image(flipped_rotated, upright_transform(Transform::Flipped90)),
            original
        );
    }
}
