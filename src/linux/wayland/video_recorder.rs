use std::{
    borrow::Cow,
    cell::{Cell, OnceCell, RefCell},
    env,
    fs::{self, File, OpenOptions},
    hash::{DefaultHasher, Hash, Hasher},
    io::{Cursor, ErrorKind, Write},
    os::{
        fd::OwnedFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
    time::Duration,
};

use ashpd::desktop::{
    PersistMode, Session,
    screencast::{Screencast, SelectSourcesOptions, SourceType},
};
use ashpd::zbus;

use pipewire::{
    channel,
    context::ContextRc,
    core::CoreRc,
    keys::{MEDIA_CATEGORY, MEDIA_ROLE, MEDIA_TYPE},
    main_loop::MainLoopRc,
    properties,
    spa::{
        buffer::ChunkFlags,
        param::{
            ParamType,
            format::{FormatProperties, MediaSubtype, MediaType},
            format_utils,
            video::{VideoFormat, VideoInfoRaw},
        },
        pod::{self, Pod, serialize::PodSerializer},
        support::system::IoFlags,
        utils::{Direction, Fraction, Rectangle, SpaTypes},
    },
    stream::{StreamFlags, StreamListener, StreamRc, StreamState},
};

use crate::platform::impl_monitor::ImplMonitor;

use super::screencopy::kwin::KWinStream;
use crate::{
    FrameReceiver, XCapError, XCapResult,
    video_recorder::{DeliveryGate, Frame},
};

enum Command {
    SetActive(bool, ControlReply),
    Shutdown,
}

// Only the worker owns a strong sender. PipeWire keeps pending commands in
// the channel even after detaching the receiver. Dropping the final sender
// releases pending reply handles so callers see disconnection immediately.
#[derive(Debug)]
pub(crate) struct ReceiverShutdown(Weak<channel::Sender<Command>>);

impl Drop for ReceiverShutdown {
    fn drop(&mut self) {
        if let Some(control) = self.0.upgrade() {
            let _ = control.send(Command::Shutdown);
        }
    }
}

struct Recorder {
    delivery: Arc<DeliveryGate>,
    control: Weak<channel::Sender<Command>>,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.delivery.close();
        if let Some(control) = self.control.upgrade() {
            let _ = control.send(Command::Shutdown);
        }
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

type Reply = mpsc::SyncSender<XCapResult<()>>;

// The worker owns the sender so that its exit disconnects the caller.
// A timeout releases just this caller's channel without blocking on the
// PipeWire loop or cancelling a start that may still complete.
struct ControlReply(Arc<Mutex<Option<Reply>>>);

impl From<Reply> for ControlReply {
    fn from(reply: Reply) -> Self {
        Self(Arc::new(Mutex::new(Some(reply))))
    }
}

impl ControlReply {
    fn send(&self, result: XCapResult<()>) {
        let sender = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(sender) = sender {
            let _ = sender.send(result);
        }
    }

    fn pending(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }
}

fn wait_for_control(
    reply: Weak<Mutex<Option<Reply>>>,
    response: mpsc::Receiver<XCapResult<()>>,
    timeout: Duration,
) -> XCapResult<()> {
    match response.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if let Some(slot) = reply.upgrade() {
                slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            Err(XCapError::new(
                "Wayland recorder control timed out; the operation may still complete",
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(XCapError::new("Wayland recorder disconnected"))
        }
    }
}

// Each stream starts inactive. Queue concurrent start requests until its own
// Paused/Streaming callback, without blocking the loop that dispatches it.
#[derive(Default)]
struct StreamStart {
    ready: Cell<bool>,
    waiting: RefCell<Vec<ControlReply>>,
    generation: OnceCell<u64>,
}

impl StreamStart {
    fn request(
        &self,
        reply: ControlReply,
        gate: &DeliveryGate,
        activate: impl FnOnce() -> XCapResult<()>,
    ) {
        // Keep one marker for the pending activation even if all callers
        // have timed out. A retry replaces expired slots, never live waiters.
        self.waiting.borrow_mut().retain(ControlReply::pending);
        self.waiting.borrow_mut().push(reply);
        if self.ready.get() {
            self.resolve(gate, activate);
        }
    }

    fn ready(&self, gate: &DeliveryGate, activate: impl FnOnce() -> XCapResult<()>) {
        self.ready.set(true);
        self.resolve(gate, activate);
    }

    fn resolve(&self, gate: &DeliveryGate, activate: impl FnOnce() -> XCapResult<()>) {
        let waiting = self.waiting.take();
        let Some((first, others)) = waiting.split_first() else {
            return;
        };
        let result = if !gate.is_connected() {
            Err(XCapError::new("Wayland recorder disconnected"))
        } else if self.generation.get().is_some() {
            Ok(())
        } else {
            activate().and_then(|()| {
                let generation = gate
                    .start_if_connected()
                    .ok_or_else(|| XCapError::new("Wayland recorder disconnected"))?;
                let _ = self.generation.set(generation);
                Ok(())
            })
        };
        for reply in others {
            reply.send(result.as_ref().map(|_| ()).map_err(XCapError::new));
        }
        first.send(result);
    }

    fn cancel(&self, reason: &str) {
        for reply in self.waiting.take() {
            reply.send(Err(XCapError::new(reason)));
        }
    }
}

struct ListenerUserData {
    startup: Option<Reply>,
    start: Rc<StreamStart>,
    format: Option<VideoInfoRaw>,
    invalid_frames: u8,
    event_loop: MainLoopRc,
    gate: Arc<DeliveryGate>,
}

impl ListenerUserData {
    fn fail(&mut self, error: impl ToString) {
        if self
            .start
            .generation
            .get()
            .is_some_and(|&generation| !self.gate.accepts(generation))
        {
            return;
        }
        let message = error.to_string();
        log::error!("PipeWire capture failed: {message}");
        self.gate.close();
        self.start.cancel(&message);
        if let Some(reply) = self.startup.take() {
            let _ = reply.send(Err(XCapError::new(message)));
        }
        self.event_loop.quit();
    }

    fn set_format(&mut self, param: Option<&Pod>) -> XCapResult<()> {
        self.format = None;
        // A null parameter clears the old format during renegotiation.
        let Some(param) = param else { return Ok(()) };
        let (media, subtype) = format_utils::parse_format(param).map_err(XCapError::new)?;
        if media != MediaType::Video || subtype != MediaSubtype::Raw {
            return Err(XCapError::new("Expected raw video"));
        }
        let mut format = VideoInfoRaw::default();
        format.parse(param).map_err(XCapError::new)?;
        if rgba_length(format.size()).is_none() || pixel_size(format.format()).is_none() {
            return Err(XCapError::new(
                "Unsupported PipeWire video format or dimensions",
            ));
        }
        self.format = Some(format);
        Ok(())
    }

    fn format_changed(&mut self, param: Option<&Pod>) {
        if let Err(error) = self.set_format(param) {
            self.fail(error);
        }
    }

    fn handle_frame(&mut self, frame: Option<Frame>) {
        let Some(&generation) = self.start.generation.get() else {
            return;
        };
        if !self.gate.accepts(generation) {
            return;
        }
        if let Some(frame) = frame {
            self.invalid_frames = 0;
            self.gate.deliver(generation, frame);
        } else {
            // Tolerate isolated bad buffers but do not silently discard a broken stream forever.
            self.invalid_frames = self.invalid_frames.saturating_add(1);
            if self.invalid_frames >= 3 {
                self.fail("Repeated invalid or unmappable PipeWire buffers");
            }
        }
    }
}

// One listener and buffer pool per start. The listener must drop before its stream.
struct CaptureStream {
    listener: StreamListener<ListenerUserData>,
    stream: StreamRc,
    start: Rc<StreamStart>,
}

#[derive(Clone, Copy)]
enum StreamTarget {
    Node(u32),
    Serial(u64),
}

impl CaptureStream {
    fn open(
        core: &CoreRc,
        target: StreamTarget,
        main_loop: &MainLoopRc,
        gate: &Arc<DeliveryGate>,
        startup: Option<Reply>,
    ) -> XCapResult<Self> {
        let mut properties = properties::properties! {
            *MEDIA_TYPE => "Video",
            *MEDIA_CATEGORY => "Capture",
            *MEDIA_ROLE => "Screen",
        };
        properties.insert("node.dont-fallback", "true");
        properties.insert("node.dont-reconnect", "true");
        properties.insert("node.dont-move", "true");
        let node = match target {
            StreamTarget::Node(node) => Some(node),
            StreamTarget::Serial(serial) => {
                properties.insert("target.object", serial.to_string());
                None
            }
        };
        let stream = StreamRc::new(core.clone(), "XCap", properties)?;

        let start = Rc::new(StreamStart::default());
        let listener = stream
            .add_local_listener_with_user_data(ListenerUserData {
                startup,
                start: start.clone(),
                format: None,
                invalid_frames: 0,
                event_loop: main_loop.clone(),
                gate: gate.clone(),
            })
            .param_changed(|_, data, id, param| {
                if id == ParamType::Format.as_raw() {
                    data.format_changed(param);
                }
            })
            .state_changed(|stream, data, old, state| match state {
                StreamState::Paused | StreamState::Streaming => {
                    data.start.ready(&data.gate, || {
                        stream.set_active(true).map_err(XCapError::from)
                    });
                    if let Some(reply) = data.startup.take() {
                        let _ = reply.send(Ok(()));
                    }
                }
                StreamState::Error(error) => data.fail(error),
                StreamState::Unconnected if old != StreamState::Unconnected => {
                    data.fail("PipeWire stream disconnected")
                }
                _ => {}
            })
            .process(move |stream, data| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let Some(&generation) = data.start.generation.get() else {
                    return;
                };
                if !data.gate.accepts(generation) {
                    return;
                }
                let frame = buffer
                    .datas_mut()
                    .first_mut()
                    .and_then(|plane| decode_frame(data.format?, plane));
                data.handle_frame(frame);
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
                VideoFormat::RGB, // default
                VideoFormat::RGB, // first supported alternative
                VideoFormat::RGBA,
                VideoFormat::RGBx,
                VideoFormat::BGRx,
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
                    width: i32::MAX as u32,
                    height: i32::MAX as u32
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
        let values = PodSerializer::serialize(Cursor::new(Vec::new()), &pod::Value::Object(obj))
            .map_err(XCapError::new)?
            .0
            .into_inner();

        let mut params = [Pod::from_bytes(&values).ok_or(XCapError::new("Failed to create Pod"))?];

        stream.connect(
            Direction::Input,
            node,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::INACTIVE,
            &mut params,
        )?;

        Ok(Self {
            listener,
            stream,
            start,
        })
    }

    fn start(&self, gate: &DeliveryGate, reply: ControlReply) {
        self.start.request(reply, gate, || {
            self.stream.set_active(true).map_err(XCapError::from)
        });
    }

    fn stop(self) -> XCapResult<()> {
        // Intentional disconnect must not terminate the shared Portal session.
        self.start.cancel("Wayland start cancelled by stop");
        self.listener.unregister();
        self.stream.disconnect()?;
        Ok(())
    }
}

fn restore_state_dir(monitor: &ImplMonitor) -> Option<PathBuf> {
    let root = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".local/state"))
        })?;
    let executable = env::current_exe().ok()?;
    let name = monitor.name().ok().filter(|name| !name.is_empty())?;
    let mut key = DefaultHasher::new();
    (executable, name).hash(&mut key);
    Some(
        root.join("xcap/screencast")
            .join(format!("{:016x}", key.finish())),
    )
}

fn lock_restore_state(directory: &Path) -> XCapResult<File> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join("screencast.lock"))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)
        .map_err(std::io::Error::from)?;
    Ok(lock)
}

fn read_restore_token(directory: &Path) -> XCapResult<Option<String>> {
    match fs::read_to_string(directory.join("screencast.token")) {
        Ok(token) => Ok(Some(token)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn save_restore_token(directory: &Path, token: Option<&str>) -> XCapResult<()> {
    let path = directory.join("screencast.token");
    if let Some(token) = token {
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(token.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
    } else {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[test]
fn restore_token_is_replaced_and_removed() -> XCapResult<()> {
    let root = tempfile::tempdir()?;
    let directory = root.path().join("monitor");
    let _lock = lock_restore_state(&directory)?;
    assert_eq!(read_restore_token(&directory)?, None);

    save_restore_token(&directory, Some("first"))?;
    save_restore_token(&directory, Some("second"))?;
    assert_eq!(read_restore_token(&directory)?.as_deref(), Some("second"));

    save_restore_token(&directory, None)?;
    assert_eq!(read_restore_token(&directory)?, None);
    Ok(())
}

async fn open_portal(monitor: &ImplMonitor) -> XCapResult<(Session<Screencast>, u32, OwnedFd)> {
    let [x, y, width, height] = monitor.current_wayland_bounds()?;
    let position = (x, y);
    let dimensions = (width, height);
    let proxy = Screencast::new()
        .await
        .map_err(|e| XCapError::new(e.to_string()))?;

    let state = if proxy.version() >= 4 {
        restore_state_dir(monitor).and_then(|directory| {
            match lock_restore_state(&directory)
                .and_then(|lock| Ok((lock, read_restore_token(&directory)?)))
            {
                Ok((lock, token)) => Some((directory, lock, token)),
                Err(error) => {
                    log::debug!("Cannot read screencast restore state: {error}");
                    None
                }
            }
        })
    } else {
        None
    };

    let session = proxy
        .create_session(Default::default())
        .await
        .map_err(|e| XCapError::new(e.to_string()))?;

    let mut options = SelectSourcesOptions::default().set_sources(SourceType::MONITOR);
    if let Some((_, _, token)) = &state {
        options = options
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref());
    }
    proxy
        .select_sources(&session, options)
        .await
        .map_err(|e| XCapError::new(e.to_string()))?
        .response()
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
    let source_error = if monitor.current_wayland_bounds().ok() != Some([x, y, width, height]) {
        Some("Monitor disconnected or moved during portal selection")
    } else if selected_position.is_some_and(|value| value != position)
        || selected_size.is_some_and(|value| value != dimensions)
    {
        Some("Portal selected a different monitor")
    } else if selected_position.is_none() || selected_size.is_none() {
        Some("Cannot verify the selected monitor: Portal did not report both its position and size")
    } else {
        None
    };
    if let Some(error) = source_error {
        let _ = session.close().await;
        return Err(XCapError::new(error));
    }
    if let Some((directory, _, _)) = &state
        && let Err(error) = save_restore_token(directory, response.restore_token())
    {
        log::debug!("Cannot save screencast restore state: {error}");
    }
    let remote = proxy
        .open_pipe_wire_remote(&session, Default::default())
        .await
        .map_err(XCapError::new)?;
    Ok::<_, XCapError>((session, stream.pipe_wire_node_id(), remote))
}

fn is_kde_session() -> bool {
    let current = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session = env::var("XDG_SESSION_DESKTOP").unwrap_or_default();
    let mut desktops = current
        .split(':')
        .chain(session.split(':'))
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .peekable();
    if desktops.peek().is_some() {
        return desktops.any(|entry| {
            entry.eq_ignore_ascii_case("KDE") || entry.eq_ignore_ascii_case("plasma")
        });
    }
    // Launchers may omit desktop variables while keeping the session bus.
    pollster::block_on(async {
        let connection = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(2))
            .build()
            .await?;
        let bus = zbus::fdo::DBusProxy::new(&connection).await?;
        bus.name_has_owner("org.kde.KWin".try_into()?).await
    })
    .unwrap_or(false)
}

async fn open_mutter(connector: &str) -> zbus::Result<(zbus::Connection, StreamTarget)> {
    use std::collections::HashMap;

    use futures_lite::{StreamExt, future::race};
    use zbus::{OwnedObjectPath, OwnedVariant, Variant};

    const SERVICE: &str = "org.gnome.Mutter.ScreenCast";
    let options = HashMap::<&str, Variant<'_>>::new();
    let connection = zbus::connection::Builder::session()
        .method_timeout(Duration::from_secs(2))
        .build()
        .await?;
    let target = {
        let screencast = zbus::Proxy::new(
            &connection,
            SERVICE,
            "/org/gnome/Mutter/ScreenCast",
            SERVICE,
        )
        .await?;
        let version: i32 = screencast.get_property("Version").await?;
        let session_path: OwnedObjectPath = screencast.call("CreateSession", &options).await?;
        let session = zbus::Proxy::new(
            &connection,
            SERVICE,
            session_path.as_str(),
            "org.gnome.Mutter.ScreenCast.Session",
        )
        .await?;
        let stream_path: OwnedObjectPath = session
            .call("RecordMonitor", &(connector, &options))
            .await?;
        let stream = zbus::Proxy::new(
            &connection,
            SERVICE,
            stream_path.as_str(),
            "org.gnome.Mutter.ScreenCast.Stream",
        )
        .await?;
        let signal = if version >= 5 {
            "PipeWireStreamAddedV2"
        } else {
            "PipeWireStreamAdded"
        };
        let mut nodes = stream.receive_signal(signal).await?;
        session.call::<_, _, ()>("Start", &()).await?;
        let message = race(async { nodes.next().await }, async {
            async_io::Timer::after(Duration::from_secs(5)).await;
            None
        })
        .await
        .ok_or_else(|| zbus::Error::Failure("Mutter did not announce a PipeWire stream".into()))?;
        if version >= 5 {
            let mut properties: HashMap<String, OwnedVariant> = message.body().deserialize()?;
            let serial = properties
                .remove("node-serial")
                .and_then(|value| u64::try_from(value).ok())
                .ok_or_else(|| {
                    zbus::Error::Failure("Mutter PipeWire stream has no node serial".into())
                })?;
            StreamTarget::Serial(serial)
        } else {
            StreamTarget::Node(message.body().deserialize()?)
        }
    };

    // Mutter closes the session when this dedicated bus connection disconnects.
    Ok((connection, target))
}

fn is_gnome_session() -> bool {
    ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"]
        .iter()
        .filter_map(|name| env::var(name).ok())
        .any(|value| {
            value
                .split(':')
                .any(|entry| entry.trim().eq_ignore_ascii_case("GNOME"))
        })
}

impl WaylandVideoRecorder {
    pub fn new(monitor: ImplMonitor) -> XCapResult<(Self, FrameReceiver)> {
        let (delivery, mut receiver) = DeliveryGate::new(2, None, None);
        let (control, control_rx) = channel::channel();
        let (ready, ready_rx) = mpsc::sync_channel(1);
        let native = if is_kde_session() {
            let ImplMonitor::Wayland(output) = &monitor else {
                return Err(XCapError::new(
                    "KWin recording requires a native Wayland output",
                ));
            };
            Some(KWinStream::open(output)?)
        } else {
            None
        };
        let mut mutter = None;
        let (session, remote, target) = if let Some(native) = &native {
            let target = native
                .serial()
                .map_or_else(|| StreamTarget::Node(native.node()), StreamTarget::Serial);
            (None, None, target)
        } else if is_gnome_session() {
            let ImplMonitor::Wayland(output) = &monitor else {
                return Err(XCapError::new(
                    "Mutter recording requires a native Wayland output",
                ));
            };
            if output.name.is_empty() {
                return Err(XCapError::new(
                    "Mutter recording requires a monitor connector name",
                ));
            }
            let (connection, target) = pollster::block_on(open_mutter(&output.name))
                .map_err(|error| XCapError::new(format!("Mutter screencast: {error}")))?;
            mutter = Some(connection);
            (None, None, target)
        } else {
            let (session, node, remote) = pollster::block_on(open_portal(&monitor))?;
            (Some(session), Some(remote), StreamTarget::Node(node))
        };

        let control = Arc::new(control);
        receiver.shutdown = Some(ReceiverShutdown(Arc::downgrade(&control)));
        let recorder = Self(Arc::new(Recorder {
            delivery: delivery.clone(),
            control: Arc::downgrade(&control),
        }));
        thread::Builder::new().spawn(move || {
            let result = (|| -> XCapResult<()> {
                pipewire::init();

                let main_loop = MainLoopRc::new(None)?;
                let context = ContextRc::new(&main_loop, None)?;
                let core = match remote {
                    Some(remote) => context.connect_fd_rc(remote, None)?,
                    None => context.connect_rc(None)?,
                };
                let _native_events = if let Some(native) = native {
                    let fd = native.poll_fd()?;
                    let native = RefCell::new(native);
                    let event_loop = main_loop.clone();
                    let ready = ready.clone();
                    Some(main_loop.loop_().add_io(
                        fd,
                        IoFlags::IN | IoFlags::ERR | IoFlags::HUP,
                        move |_| {
                            if let Err(error) = native.borrow_mut().dispatch() {
                                let _ = ready.try_send(Err(error));
                                event_loop.quit();
                            }
                        },
                    ))
                } else {
                    None
                };

                let initial =
                    CaptureStream::open(&core, target, &main_loop, &delivery, Some(ready.clone()))?;
                let current = RefCell::new(Some(initial));
                let control_loop = main_loop.clone();
                let gate = delivery.clone();
                let _attached =
                    control_rx.attach(main_loop.loop_(), move |command| match command {
                        Command::Shutdown => control_loop.quit(),
                        Command::SetActive(active, reply) => {
                            if !gate.is_connected() {
                                reply.send(Err(XCapError::new("Wayland recorder disconnected")));
                                control_loop.quit();
                                return;
                            }
                            let mut current = current.borrow_mut();
                            if !active {
                                gate.stop();
                                let result = current.take().map_or(Ok(()), CaptureStream::stop);
                                reply.send(result);
                                return;
                            }
                            let stream = match current.as_ref() {
                                Some(stream) => stream,
                                None => match CaptureStream::open(
                                    &core,
                                    target,
                                    &control_loop,
                                    &gate,
                                    None,
                                ) {
                                    Ok(stream) => current.insert(stream),
                                    Err(error) => {
                                        reply.send(Err(error));
                                        return;
                                    }
                                },
                            };
                            stream.start(&gate, reply);
                        }
                    });
                main_loop.run();
                Ok(())
            })();
            drop(mutter);
            drop(control);
            delivery.close();
            if let Err(error) = result {
                let _ = ready.try_send(Err(error));
            }
            drop(ready);
            if let Some(session) = session
                && let Err(error) = pollster::block_on(session.close())
            {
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
        let (sender, response) = mpsc::sync_channel(1);
        let reply = ControlReply::from(sender);
        let slot = Arc::downgrade(&reply.0);
        self.0
            .control
            .upgrade()
            .ok_or_else(|| XCapError::new("Wayland recorder disconnected"))?
            .send(Command::SetActive(active, reply))
            .map_err(|_| XCapError::new("Wayland recorder disconnected"))?;
        wait_for_control(slot, response, Duration::from_secs(10))
    }
}

// Enough for 8192 x 4320 RGBA. Bound both the output and any temporary
// linear copy, including when SPA supplies no payload for a black frame.
const MAX_FRAME_BYTES: usize = 160 * 1024 * 1024;

fn rgba_length(size: Rectangle) -> Option<usize> {
    (size.width as usize)
        .checked_mul(size.height as usize)?
        .checked_mul(4)
        .filter(|len| (1..=MAX_FRAME_BYTES).contains(len))
}

fn pixel_size(format: VideoFormat) -> Option<usize> {
    match format {
        VideoFormat::RGB => Some(3),
        VideoFormat::RGBA | VideoFormat::RGBx | VideoFormat::BGRx => Some(4),
        _ => None,
    }
}

fn decode_frame(format: VideoInfoRaw, data: &mut pipewire::spa::buffer::Data) -> Option<Frame> {
    if data.as_raw().chunk.is_null() {
        return None;
    }
    let chunk = data.chunk();
    let (flags, offset, length, stride) =
        (chunk.flags(), chunk.offset(), chunk.size(), chunk.stride());
    decode_chunk(format, flags, offset, length, stride, || {
        data.data().map(|bytes| &*bytes)
    })
}

// libspa 0.10 exposes CORRUPTED, but not SPA_CHUNK_FLAG_EMPTY.
const EMPTY: ChunkFlags = ChunkFlags::from_bits_retain(1 << 1);

fn decode_chunk<'a>(
    format: VideoInfoRaw,
    flags: ChunkFlags,
    offset: u32,
    length: u32,
    stride: i32,
    mapped: impl FnOnce() -> Option<&'a [u8]>,
) -> Option<Frame> {
    let size = format.size();
    let width = size.width as usize;
    let height = size.height as usize;
    if flags.contains(ChunkFlags::CORRUPTED) {
        return None;
    }
    let pixel_size = pixel_size(format.format())?;
    let row_bytes = width.checked_mul(pixel_size)?;
    let rgba_len = rgba_length(size)?;
    let mut rgba = Vec::new();
    if flags.contains(EMPTY) {
        // Empty video is neutral black even when no payload is mapped.
        rgba.try_reserve_exact(rgba_len).ok()?;
        rgba.resize(rgba_len, 0);
        for a in rgba.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
        return Some(Frame::new(size.width, size.height, rgba));
    }
    let row_stride = stride.unsigned_abs() as usize;
    if row_stride < row_bytes {
        return None;
    }
    let required = (height - 1)
        .checked_mul(row_stride)?
        .checked_add(row_bytes)?;
    let bytes = mapped()?;
    // Data::data() spans maxsize. SPA offsets wrap and valid size is capped
    // at one full buffer. Copy only when the rows cross the physical end.
    if required > (length as usize).min(bytes.len()) {
        return None;
    }
    let start = offset as usize % bytes.len();
    let tail = &bytes[start..];
    let bytes = if required <= tail.len() {
        Cow::Borrowed(&tail[..required])
    } else {
        if required > MAX_FRAME_BYTES {
            return None;
        }
        let mut linear = Vec::new();
        linear.try_reserve_exact(required).ok()?;
        linear.extend_from_slice(tail);
        linear.extend_from_slice(&bytes[..required - tail.len()]);
        Cow::Owned(linear)
    };
    rgba.try_reserve_exact(rgba_len).ok()?;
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

#[test]
fn receiver_drop_signals_shutdown_without_a_frame() {
    pipewire::init();
    let main_loop = MainLoopRc::new(None).unwrap();
    let (tx, rx) = channel::channel();
    let tx = Arc::new(tx);
    let (gate, mut receiver) = DeliveryGate::new(2, None, None);
    receiver.shutdown = Some(ReceiverShutdown(Arc::downgrade(&tx)));
    let (done, observed) = mpsc::channel();
    let _attached = rx.attach(main_loop.loop_(), move |command| {
        assert!(matches!(command, Command::Shutdown));
        done.send(()).unwrap();
    });
    drop(receiver);
    assert!(!gate.is_connected());
    main_loop.loop_().iterate(pipewire::loop_::Timeout::None);
    observed.try_recv().unwrap();
}

#[test]
fn detached_worker_releases_pending_replies() {
    let (tx, rx) = channel::channel();
    let tx = Arc::new(tx);
    let shutdown = ReceiverShutdown(Arc::downgrade(&tx));
    let (reply, response) = mpsc::sync_channel(1);
    assert!(tx.send(Command::SetActive(true, reply.into())).is_ok());
    drop(rx);
    drop(tx);
    assert!(matches!(
        response.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    drop(shutdown);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::TryRecvError;

    #[test]
    fn repeated_timeouts_release_channels_but_preserve_activation() {
        let (gate, _rx) = DeliveryGate::new(2, None, None);
        let start = StreamStart::default();
        for _ in 0..100 {
            let (tx, rx) = mpsc::sync_channel(1);
            let reply = ControlReply::from(tx);
            let slot = Arc::downgrade(&reply.0);
            start.request(reply, &gate, || unreachable!());
            let error = wait_for_control(slot, rx, Duration::ZERO).unwrap_err();
            assert!(error.to_string().contains("may still complete"));
            let waiting = start.waiting.borrow();
            assert_eq!(waiting.len(), 1);
            assert!(!waiting[0].pending());
        }
        start.ready(&gate, || Ok(()));
        assert!(gate.running_generation().is_some());
        assert!(start.waiting.borrow().is_empty());
    }

    #[test]
    fn timeout_does_not_remove_concurrent_live_waiters() {
        let (gate, _rx) = DeliveryGate::new(2, None, None);
        let start = StreamStart::default();
        let (a, live) = mpsc::sync_channel(1);
        start.request(a.into(), &gate, || unreachable!());
        let (b, rx) = mpsc::sync_channel(1);
        let reply = ControlReply::from(b);
        let slot = Arc::downgrade(&reply.0);
        start.request(reply, &gate, || unreachable!());
        assert!(wait_for_control(slot, rx, Duration::ZERO).is_err());
        let (c, retry) = mpsc::sync_channel(1);
        start.request(c.into(), &gate, || unreachable!());
        assert_eq!(start.waiting.borrow().len(), 2);
        start.ready(&gate, || Ok(()));
        live.try_recv().unwrap().unwrap();
        retry.try_recv().unwrap().unwrap();
    }

    #[test]
    fn restart_waits_for_readiness_and_activates_once() {
        let (gate, _rx) = DeliveryGate::new(2, None, None);
        let old = gate.start_if_connected().unwrap();
        gate.stop();
        let start = StreamStart::default();
        let (first, a) = mpsc::sync_channel(1);
        let (second, b) = mpsc::sync_channel(1);
        start.request(first.into(), &gate, || panic!("early activation"));
        start.request(second.into(), &gate, || panic!("early activation"));
        assert!(matches!(a.try_recv(), Err(TryRecvError::Empty)));
        assert!(matches!(b.try_recv(), Err(TryRecvError::Empty)));
        assert_eq!(gate.running_generation(), None);
        let activated = Cell::new(false);
        start.ready(&gate, || {
            activated.set(true);
            Ok(())
        });
        assert!(activated.get());
        a.try_recv().unwrap().unwrap();
        b.try_recv().unwrap().unwrap();
        assert_ne!(gate.running_generation().unwrap(), old);
        start.ready(&gate, || panic!("duplicate activation"));
    }

    #[test]
    fn cancelled_and_failed_restarts_do_not_start_a_generation() {
        let (gate, _rx) = DeliveryGate::new(2, None, None);
        let start = StreamStart::default();
        let (tx, rx) = mpsc::sync_channel(1);
        start.request(tx.into(), &gate, || unreachable!());
        start.cancel("stopped");
        assert!(rx.try_recv().unwrap().is_err());
        start.ready(&gate, || panic!("late activation"));
        let (tx, rx) = mpsc::sync_channel(1);
        start.request(tx.into(), &gate, || {
            Err(XCapError::new("activation failed"))
        });
        assert!(rx.try_recv().unwrap().is_err());
        assert_eq!(gate.running_generation(), None);
    }

    #[test]
    fn connection_failure_wakes_all_pending_starts() {
        let (gate, frames) = DeliveryGate::new(2, None, None);
        let mut data = listener(&gate);
        gate.stop();
        data.start = Rc::new(StreamStart::default());
        let (a, rx_a) = mpsc::sync_channel(1);
        let (b, rx_b) = mpsc::sync_channel(1);
        for reply in [a, b] {
            data.start.request(reply.into(), &gate, || unreachable!());
        }
        data.fail("connection lost");
        for rx in [rx_a, rx_b] {
            assert_eq!(
                rx.try_recv().unwrap().unwrap_err().to_string(),
                "connection lost"
            );
        }
        assert_eq!(frames.try_recv().unwrap_err(), TryRecvError::Disconnected);
        data.start.ready(&gate, || panic!("late activation"));
        assert!(gate.running_generation().is_none());
    }

    #[test]
    fn frame_limit_applies_before_mapping_or_allocating() {
        for (width, height) in [(5120, 2880), (7680, 4320), (8192, 4320), (10240, 4096)] {
            assert_eq!(
                rgba_length(Rectangle { width, height }),
                Some(width as usize * height as usize * 4)
            );
        }
        for (width, height) in [(0, 1), (10241, 4096), (u32::MAX, u32::MAX)] {
            let mut format = test_format();
            format.set_size(Rectangle { width, height });
            for flags in [ChunkFlags::empty(), EMPTY] {
                assert!(
                    decode_chunk(format, flags, 0, u32::MAX, i32::MAX, || panic!(
                        "unexpected mapping"
                    ))
                    .is_none()
                );
            }
        }
    }

    fn test_format() -> VideoInfoRaw {
        let mut format = VideoInfoRaw::default();
        format.set_size(Rectangle {
            width: 1,
            height: 2,
        });
        format.set_format(VideoFormat::BGRx);
        format
    }

    #[test]
    fn handles_wrapped_offsets_padding_and_negative_stride() {
        let bytes = [1, 0, 9, 9, 6, 5, 4, 0, 3, 2];
        let decode = |size, stride| {
            decode_chunk(test_format(), ChunkFlags::empty(), 18, size, stride, || {
                Some(&bytes)
            })
        };
        assert_eq!(
            decode(u32::MAX, 6).unwrap().raw,
            [1, 2, 3, 255, 4, 5, 6, 255]
        );
        assert_eq!(decode(10, -6).unwrap().raw, [4, 5, 6, 255, 1, 2, 3, 255]);
        assert!(decode(9, 6).is_none());
        assert!(decode(11, 7).is_none());
        assert!(decode_chunk(test_format(), ChunkFlags::empty(), 0, 8, 4, || Some(&[])).is_none());
    }

    #[test]
    fn flagged_chunks_do_not_read_stale_data() {
        let decode = |flags| {
            decode_chunk(test_format(), flags, 0, 0, 0, || {
                panic!("unexpected mapping")
            })
        };
        assert!(decode(ChunkFlags::CORRUPTED).is_none());
        assert!(decode(ChunkFlags::CORRUPTED | EMPTY).is_none());
        assert_eq!(decode(EMPTY).unwrap().raw, [0, 0, 0, 255, 0, 0, 0, 255]);
    }

    fn listener(gate: &Arc<DeliveryGate>) -> ListenerUserData {
        pipewire::init();
        ListenerUserData {
            startup: None,
            start: Rc::new(StreamStart {
                generation: OnceCell::from(gate.start_if_connected().unwrap()),
                ..Default::default()
            }),
            format: None,
            invalid_frames: 0,
            event_loop: MainLoopRc::new(None).unwrap(),
            gate: gate.clone(),
        }
    }

    #[test]
    fn old_listener_cannot_deliver_or_fail_after_restart() {
        let (gate, rx) = DeliveryGate::new(2, None, None);
        let mut old = listener(&gate);
        gate.stop();
        let mut current = listener(&gate);
        old.handle_frame(Some(Frame::new(1, 1, vec![1; 4])));
        old.fail("late error");
        for _ in 0..3 {
            old.handle_frame(None);
        }
        assert_eq!(rx.try_recv().unwrap_err(), TryRecvError::Empty);
        current.handle_frame(Some(Frame::new(1, 1, vec![2; 4])));
        assert_eq!(rx.try_recv().unwrap().raw, vec![2; 4]);
    }

    #[test]
    fn valid_frame_resets_invalid_buffer_count() {
        let (gate, rx) = DeliveryGate::new(2, None, None);
        let mut data = listener(&gate);
        data.handle_frame(None);
        data.handle_frame(None);
        data.handle_frame(Some(Frame::new(1, 1, vec![0; 4])));
        rx.try_recv().unwrap();
        data.handle_frame(None);
        data.handle_frame(None);
        assert_eq!(rx.try_recv().unwrap_err(), TryRecvError::Empty);
        data.handle_frame(None);
        assert_eq!(rx.try_recv().unwrap_err(), TryRecvError::Disconnected);
    }

    #[test]
    fn invalid_format_disconnects_and_reports_startup_error() {
        let (gate, rx) = DeliveryGate::new(2, None, None);
        let mut data = listener(&gate);
        let (tx, reply) = mpsc::sync_channel(1);
        data.startup = Some(tx);
        let obj = pod::object!(
            SpaTypes::ObjectParamFormat,
            ParamType::Format,
            pod::property!(FormatProperties::MediaType, Id, MediaType::Audio),
            pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        );
        let bytes = PodSerializer::serialize(Cursor::new(Vec::new()), &pod::Value::Object(obj))
            .unwrap()
            .0
            .into_inner();
        data.format_changed(None);
        assert!(gate.is_connected());
        data.format_changed(Some(Pod::from_bytes(&bytes).unwrap()));
        assert!(reply.try_recv().unwrap().is_err());
        assert_eq!(rx.try_recv().unwrap_err(), TryRecvError::Disconnected);
    }
}
