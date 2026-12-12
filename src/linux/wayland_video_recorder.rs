use std::{
    io::Cursor,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use ashpd::desktop::screencast::{Screencast, SelectSourcesOptions, SourceType};

use pipewire::{
    channel,
    context::ContextRc,
    keys::{MEDIA_CATEGORY, MEDIA_ROLE, MEDIA_TYPE},
    main_loop::MainLoopRc,
    properties,
    spa::{
        param::{
            ParamType,
            format::{FormatProperties, MediaSubtype, MediaType},
            format_utils,
            video::{VideoFormat, VideoInfoRaw},
        },
        pod::{self, Pod, serialize::PodSerializer},
        utils::{Direction, Fraction, Rectangle, SpaTypes},
    },
    stream::{StreamFlags, StreamRc, StreamState},
};

use super::impl_monitor::ImplMonitor;
use crate::{
    FrameReceiver, XCapError, XCapResult,
    video_recorder::{DeliveryGate, Frame},
};

enum Command {
    SetActive(bool, mpsc::SyncSender<XCapResult<()>>),
    Shutdown,
}

struct Recorder {
    delivery: Arc<DeliveryGate>,
    control: channel::Sender<Command>,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.delivery.close();
        let _ = self.control.send(Command::Shutdown);
    }
}

#[derive(Clone)]
pub struct WaylandVideoRecorder(Arc<Recorder>);

impl std::fmt::Debug for WaylandVideoRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaylandVideoRecorder")
            .finish_non_exhaustive()
    }
}

struct ListenerUserData {
    pub format: VideoInfoRaw,
}

impl WaylandVideoRecorder {
    pub fn new(monitor: ImplMonitor) -> XCapResult<(Self, FrameReceiver)> {
        let (delivery, receiver) = DeliveryGate::new(2, None, None);
        let (control, control_rx) = channel::channel();
        let (ready, ready_rx) = mpsc::sync_channel(1);
        let position = (monitor.x()?, monitor.y()?);
        let dimensions = (
            i32::try_from(monitor.width()?).map_err(XCapError::new)?,
            i32::try_from(monitor.height()?).map_err(XCapError::new)?,
        );

        let (session, stream_id, remote) = pollster::block_on(async {
            let proxy = Screencast::new()
                .await
                .map_err(|e| XCapError::new(e.to_string()))?;

            let session = proxy
                .create_session(Default::default())
                .await
                .map_err(|e| XCapError::new(e.to_string()))?;

            proxy
                .select_sources(
                    &session,
                    SelectSourcesOptions::default().set_sources(SourceType::MONITOR),
                )
                .await
                .map_err(|e| XCapError::new(e.to_string()))?;

            let response = proxy
                .start(&session, None, Default::default())
                .await
                .map_err(|e| XCapError::new(e.to_string()))?
                .response()
                .map_err(|e| XCapError::new(e.to_string()))?;

            let stream = response
                .streams()
                .first()
                .ok_or_else(|| XCapError::new("no stream found / selected"))?;
            let selected_position = stream.position();
            let selected_size = stream.size();
            let source_error = if selected_position.is_some_and(|value| value != position)
                || selected_size.is_some_and(|value| value != dimensions)
            {
                Some("Portal selected a different monitor")
            } else if selected_position.is_none() || selected_size.is_none() {
                Some(
                    "Cannot verify the selected monitor: Portal did not report both its position and size",
                )
            } else {
                None
            };
            if let Some(error) = source_error {
                let _ = session.close().await;
                return Err(XCapError::new(error));
            }
            let remote = proxy
                .open_pipe_wire_remote(&session, Default::default())
                .await
                .map_err(XCapError::new)?;
            Ok::<_, XCapError>((session, stream.pipe_wire_node_id(), remote))
        })?;

        let recorder = Self(Arc::new(Recorder {
            delivery: delivery.clone(),
            control,
        }));
        thread::Builder::new().spawn(move || {
            let result = (|| -> XCapResult<()> {
                pipewire::init();

                let main_loop = MainLoopRc::new(None)?;
                let context = ContextRc::new(&main_loop, None)?;
                let core = context.connect_fd_rc(remote, None)?;

                let user_data = ListenerUserData {
                    format: Default::default(),
                };

                let stream = StreamRc::new(
                    core.clone(),
                    "XCap",
                    properties::properties! {
                        *MEDIA_TYPE => "Video",
                        *MEDIA_CATEGORY => "Capture",
                        *MEDIA_ROLE => "Screen",
                    },
                )?;

                let mut startup = Some(ready.clone());
                let event_loop = main_loop.clone();
                let frames = delivery.clone();
                let _listener = stream
                    .add_local_listener_with_user_data(user_data)
                    .param_changed(|_, user_data, id, param| {
                        let Some(param) = param else {
                            return;
                        };

                        if id != ParamType::Format.as_raw() {
                            return;
                        }

                        let (media_type, media_subtype) = match format_utils::parse_format(param) {
                            Ok(v) => v,
                            Err(err) => {
                                log::error!("Failed to parse format: {err:?}");
                                return;
                            }
                        };

                        if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
                            return;
                        }

                        if let Err(err) = user_data.format.parse(param) {
                            log::error!("Failed to parse format: {err:?}");
                        }
                    })
                    .state_changed(move |_, _, old, state| match state {
                        StreamState::Paused | StreamState::Streaming => {
                            if let Some(reply) = startup.take() {
                                let _ = reply.send(Ok(()));
                            }
                        }
                        StreamState::Error(error) => {
                            if let Some(reply) = startup.take() {
                                let _ = reply.send(Err(XCapError::new(error)));
                            }
                            event_loop.quit();
                        }
                        StreamState::Unconnected if old != StreamState::Unconnected => {
                            event_loop.quit();
                        }
                        _ => {}
                    })
                    .process(move |stream, user_data| {
                        let Some(mut buffer) = stream.dequeue_buffer() else {
                            return;
                        };
                        let Some(generation) = frames.running_generation() else {
                            return;
                        };
                        let Some(data) = buffer.datas_mut().first_mut() else {
                            return;
                        };
                        if let Some(frame) = decode_frame(user_data.format, data) {
                            frames.deliver(generation, frame);
                        }
                    })
                    .register()?;

                let obj = pod::object!(
                    SpaTypes::ObjectParamFormat,
                    ParamType::EnumFormat,
                    pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
                    pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
                    pod::property!(
                        FormatProperties::VideoFormat,
                        Choice,
                        Enum,
                        Id,
                        VideoFormat::RGB,
                        VideoFormat::RGBA,
                        VideoFormat::RGBx,
                        VideoFormat::BGRx,
                        // VideoFormat::YUY2,
                        // VideoFormat::I420,
                    ),
                    pod::property!(
                        FormatProperties::VideoSize,
                        Choice,
                        Range,
                        Rectangle,
                        Rectangle {
                            width: 128,
                            height: 128
                        },
                        Rectangle {
                            width: 1,
                            height: 1
                        },
                        Rectangle {
                            width: 4096,
                            height: 4096
                        }
                    ),
                    pod::property!(
                        FormatProperties::VideoFramerate,
                        Choice,
                        Range,
                        Fraction,
                        Fraction { num: 24, denom: 1 },
                        Fraction { num: 0, denom: 1 },
                        Fraction {
                            num: 1000,
                            denom: 1
                        }
                    ),
                );
                let values =
                    PodSerializer::serialize(Cursor::new(Vec::new()), &pod::Value::Object(obj))
                        .map_err(XCapError::new)?
                        .0
                        .into_inner();

                let mut params =
                    [Pod::from_bytes(&values).ok_or(XCapError::new("Failed to create Pod"))?];

                stream.connect(
                    Direction::Input,
                    Some(stream_id),
                    StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::INACTIVE,
                    &mut params,
                )?;

                let control_loop = main_loop.clone();
                let gate = delivery.clone();
                let _attached =
                    control_rx.attach(main_loop.loop_(), move |command| match command {
                        Command::Shutdown => control_loop.quit(),
                        Command::SetActive(active, reply) => {
                            if !active {
                                gate.stop();
                            }
                            let result = stream
                                .set_active(active)
                                .and_then(|()| if active { Ok(()) } else { stream.flush(false) })
                                .map_err(XCapError::from);
                            if active && result.is_ok() && gate.running_generation().is_none() {
                                gate.start();
                            }
                            let _ = reply.send(result);
                        }
                    });
                main_loop.run();
                Ok(())
            })();
            delivery.close();
            if let Err(error) = result {
                let _ = ready.try_send(Err(error));
            }
            drop(ready);
            if let Err(error) = pollster::block_on(session.close()) {
                log::debug!("Failed to close screencast session: {error}");
            }
        })?;

        ready_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|error| XCapError::new(format!("PipeWire stream startup: {error}")))??;
        Ok((recorder, receiver))
    }

    pub fn start(&self) -> XCapResult<()> {
        if !self.0.delivery.is_connected() {
            return Err(XCapError::new("Wayland recorder disconnected"));
        }
        self.set_active(true)
    }

    pub fn stop(&self) -> XCapResult<()> {
        self.set_active(false)
    }

    fn set_active(&self, active: bool) -> XCapResult<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.0
            .control
            .send(Command::SetActive(active, reply))
            .map_err(|_| XCapError::new("Wayland recorder disconnected"))?;
        response
            .recv_timeout(Duration::from_secs(10))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => XCapError::new(
                    "Wayland recorder control timed out; the operation may still complete",
                ),
                mpsc::RecvTimeoutError::Disconnected => {
                    XCapError::new("Wayland recorder disconnected")
                }
            })?
    }
}

fn decode_frame(format: VideoInfoRaw, data: &mut pipewire::spa::buffer::Data) -> Option<Frame> {
    let size = format.size();
    let width = size.width as usize;
    let height = size.height as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let pixel_size = match format.format() {
        VideoFormat::RGB => 3,
        VideoFormat::RGBA | VideoFormat::RGBx | VideoFormat::BGRx => 4,
        _ => return None,
    };
    let row_bytes = width.checked_mul(pixel_size)?;
    let chunk = data.chunk();
    let offset = chunk.offset() as usize;
    let end = offset.checked_add(chunk.size() as usize)?;
    let stride = chunk.stride();
    let row_stride = stride.unsigned_abs() as usize;
    if row_stride < row_bytes {
        return None;
    }
    let bytes = data.data()?.get(offset..end)?;
    let last_row = (height - 1).checked_mul(row_stride)?;
    bytes.get(..last_row.checked_add(row_bytes)?)?;
    let mut rgba = Vec::with_capacity(width.checked_mul(height)?.checked_mul(4)?);
    for y in 0..height {
        let row = if stride < 0 { height - 1 - y } else { y };
        let start = row * row_stride;
        for pixel in bytes[start..start + row_bytes].chunks_exact(pixel_size) {
            let (r, b) = if format.format() == VideoFormat::BGRx {
                (pixel[2], pixel[0])
            } else {
                (pixel[0], pixel[2])
            };
            let alpha = if format.format() == VideoFormat::RGBA {
                pixel[3]
            } else {
                255
            };
            rgba.extend_from_slice(&[r, pixel[1], b, alpha]);
        }
    }
    Some(Frame::new(size.width, size.height, rgba))
}
