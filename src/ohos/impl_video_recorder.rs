//! OHOS recording through one native capture session per start/stop cycle.

use std::{
    ffi::c_void,
    ptr::NonNull,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

use crate::{
    FrameReceiver, XCapError, XCapResult,
    video_recorder::{DeliveryGate, Frame, QueueOverflow},
};

use super::ffi;

fn check_capture(code: i32, operation: &str) -> XCapResult<()> {
    if code == ffi::OH_AVSCREEN_CAPTURE_ErrCode::Ok as i32 {
        Ok(())
    } else {
        Err(XCapError::new(format!("{operation} failed: {code}")))
    }
}

struct Callbacks {
    gate: Arc<DeliveryGate>,
    status: Mutex<CallbackStatus>,
    created: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallbackStatus {
    Ready,
    Pending(u64),
    Started(u64),
    Stopping,
    Terminated,
}

impl Callbacks {
    fn status(&self) -> MutexGuard<'_, CallbackStatus> {
        self.status.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn finish(&self, status: &mut CallbackStatus) {
        if let CallbackStatus::Pending(generation) | CallbackStatus::Started(generation) = *status {
            self.gate.fail_generation(generation);
        }
        *status = CallbackStatus::Terminated;
    }

    fn capture_error(&self, code: i32) {
        let mut status = self.status();
        // Ordinary stop errors leave the session available for a retry.
        // A dead media service cannot stop this session or restart it.
        if *status != CallbackStatus::Stopping
            || code == ffi::OH_AVSCREEN_CAPTURE_ErrCode::ServiceDied as i32
        {
            self.finish(&mut status);
        }
    }

    fn state_changed(&self, state: i32) {
        use ffi::OH_AVScreenCaptureStateCode as State;
        let mut status = self.status();
        if is_terminal_state(state) {
            self.finish(&mut status);
        } else if let CallbackStatus::Pending(generation) = *status {
            if state == State::Started as i32 {
                *status = CallbackStatus::Started(generation);
            } else if state == State::MicUnavailable as i32 {
                self.finish(&mut status);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureState {
    Ready,
    StartAccepted,
    StopFailed,
}

struct CaptureSession {
    capture: NonNull<ffi::OH_AVScreenCapture>,
    callbacks: Option<Box<Callbacks>>,
    state: CaptureState,
}

// SAFETY: The recorder's mutex serializes access to the native handle.
// Callbacks access only the separate, thread-safe callback context.
unsafe impl Send for CaptureSession {}

impl CaptureSession {
    fn new(config: CaptureConfig, gate: Arc<DeliveryGate>, created: Instant) -> XCapResult<Self> {
        // SAFETY: The returned non-null handle is owned by this session.
        let capture = NonNull::new(unsafe { ffi::OH_AVScreenCapture_Create() })
            .ok_or_else(|| XCapError::new("OH_AVScreenCapture_Create returned null"))?;
        let session = Self {
            capture,
            callbacks: Some(Box::new(Callbacks {
                gate,
                status: Mutex::new(CallbackStatus::Ready),
                created,
            })),
            state: CaptureState::Ready,
        };

        // SAFETY: All zero fields are valid in this ABI struct. The video
        // fields required for original-stream capture are filled below.
        let mut native_config: ffi::OH_AVScreenCaptureConfig = unsafe { core::mem::zeroed() };
        native_config.captureMode = ffi::OH_CaptureMode::SpecifiedScreen;
        native_config.dataType = ffi::OH_DataType::OriginalStream;
        native_config.videoInfo.videoCapInfo.displayId = config.display_id;
        native_config.videoInfo.videoCapInfo.videoFrameWidth = config.width;
        native_config.videoInfo.videoCapInfo.videoFrameHeight = config.height;
        native_config.videoInfo.videoCapInfo.videoSource = ffi::OH_VideoSourceType::Rgba;

        let capture = session.capture.as_ptr();
        let context = std::ptr::from_ref(session.callbacks()).cast_mut().cast();
        // SAFETY: capture is live, and the boxed context stays at this address
        // until Release has finished even if registration fails partway through.
        unsafe {
            check_capture(ffi::OH_AVScreenCapture_Init(capture, native_config), "Init")?;
            check_capture(
                ffi::OH_AVScreenCapture_SetStateCallback(capture, on_state_change, context),
                "SetStateCallback",
            )?;
            check_capture(
                ffi::OH_AVScreenCapture_SetErrorCallback(capture, on_error, context),
                "SetErrorCallback",
            )?;
            check_capture(
                ffi::OH_AVScreenCapture_SetDataCallback(capture, on_buffer_recorder, context),
                "SetDataCallback",
            )?;
        }
        Ok(session)
    }

    fn callbacks(&self) -> &Callbacks {
        self.callbacks.as_deref().unwrap()
    }

    fn terminated(&self) -> bool {
        *self.callbacks().status() == CallbackStatus::Terminated
    }

    fn stop(&mut self) -> XCapResult<()> {
        {
            let mut status = self.callbacks().status();
            if self.state == CaptureState::Ready || *status == CallbackStatus::Terminated {
                return Ok(());
            }
            *status = CallbackStatus::Stopping;
        }
        // Keep the handle for a retry unless stopping or termination is confirmed.
        self.state = CaptureState::StopFailed;
        // SAFETY: The live native handle is exclusively controlled by the caller.
        let code = unsafe { ffi::OH_AVScreenCapture_StopScreenCapture(self.capture.as_ptr()) };
        if code != ffi::OH_AVSCREEN_CAPTURE_ErrCode::Ok as i32 {
            self.callbacks().capture_error(code);
        }
        if self.terminated() {
            return Ok(());
        }
        check_capture(code, "StopScreenCapture")
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        // SAFETY: This session exclusively owns the handle. Callbacks may
        // still use the boxed context while Release is in progress.
        let code = unsafe { ffi::OH_AVScreenCapture_Release(self.capture.as_ptr()) };
        if code != ffi::OH_AVSCREEN_CAPTURE_ErrCode::Ok as i32 {
            // An unsuccessful release does not establish callback quiescence.
            // Keep the context valid for the possibly still-live handle.
            let _ = Box::leak(self.callbacks.take().unwrap());
            log::error!("OH_AVScreenCapture_Release failed: {code}");
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CaptureConfig {
    display_id: u64,
    width: i32,
    height: i32,
}

struct Recorder {
    config: CaptureConfig,
    gate: Arc<DeliveryGate>,
    created: Instant,
    session: Mutex<Option<CaptureSession>>,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.gate.stop();
        self.gate.close();
        let session = self
            .session
            .get_mut()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(session) = session.as_mut() {
            let _ = session.stop();
        }
    }
}

/// Clones share the same capture session and serialized start/stop operations.
#[derive(Clone)]
pub(crate) struct ImplVideoRecorder {
    recorder: Arc<Recorder>,
}

impl std::fmt::Debug for ImplVideoRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImplVideoRecorder")
            .field("config", &self.recorder.config)
            .finish()
    }
}

impl ImplVideoRecorder {
    pub fn new(display_id: u64, width: u32, height: u32) -> XCapResult<(Self, FrameReceiver)> {
        let config = CaptureConfig {
            display_id,
            width: i32::try_from(width).map_err(|_| XCapError::new("capture width exceeds i32"))?,
            height: i32::try_from(height)
                .map_err(|_| XCapError::new("capture height exceeds i32"))?,
        };
        let created = Instant::now();
        let (gate, receiver) =
            DeliveryGate::with_overflow(10, None, None, QueueOverflow::DropIncoming);
        let session = CaptureSession::new(config, gate.clone(), created)?;
        let recorder = Arc::new(Recorder {
            config,
            gate,
            created,
            session: Mutex::new(Some(session)),
        });
        Ok((Self { recorder }, receiver))
    }

    pub fn start(&self) -> XCapResult<()> {
        let recorder = &self.recorder;
        let mut active = recorder.session.lock()?;
        if !recorder.gate.is_connected() {
            return Err(XCapError::new("OHOS frame receiver is disconnected"));
        }

        if let Some(session) = active.as_mut() {
            if session.terminated() || session.state == CaptureState::StopFailed {
                session.stop()?;
                *active = None;
            } else if session.state == CaptureState::StartAccepted {
                return Ok(());
            }
        }
        if active.is_none() {
            *active = Some(CaptureSession::new(
                recorder.config,
                recorder.gate.clone(),
                recorder.created,
            )?);
        }
        let session = active.as_mut().unwrap();
        // Publish the generation before entering native code, which may call
        // back synchronously. Keep frames pending until STARTED is confirmed.
        {
            let mut status = session.callbacks().status();
            if *status == CallbackStatus::Terminated {
                drop(status);
                *active = None;
                return Err(XCapError::new("OHOS screen capture ended before startup"));
            }
            *status = CallbackStatus::Pending(recorder.gate.start());
        }
        // SAFETY: The handle and its registered callback context are live.
        let code = unsafe { ffi::OH_AVScreenCapture_StartScreenCapture(session.capture.as_ptr()) };
        if code != ffi::OH_AVSCREEN_CAPTURE_ErrCode::Ok as i32 || session.terminated() {
            session.callbacks().capture_error(code);
            *active = None;
            check_capture(code, "StartScreenCapture")?;
            return Err(XCapError::new("OHOS screen capture ended during startup"));
        }
        // The system may still be waiting for user approval. Terminal
        // callbacks invalidate this session if the request is later canceled.
        session.state = CaptureState::StartAccepted;
        Ok(())
    }

    pub fn stop(&self) -> XCapResult<()> {
        let recorder = &self.recorder;
        let mut active = recorder.session.lock()?;
        recorder.gate.stop();
        if let Some(session) = active.as_mut() {
            session.stop()?;
            *active = None;
        }
        Ok(())
    }
}

fn is_terminal_state(state: i32) -> bool {
    use ffi::OH_AVScreenCaptureStateCode as State;
    [
        State::Canceled,
        State::StoppedByUser,
        State::InterruptedByOther,
        State::StoppedByCall,
        State::StoppedByUserSwitches,
    ]
    .iter()
    .any(|&terminal| terminal as i32 == state)
}

unsafe extern "C" fn on_state_change(
    _capture: *mut ffi::OH_AVScreenCapture,
    state: i32,
    user_data: *mut c_void,
) {
    log::debug!("OH_AVScreenCapture state: {state}");
    // SAFETY: Callback context remains valid while registered with the SDK.
    unsafe { &*user_data.cast::<Callbacks>() }.state_changed(state);
}

unsafe extern "C" fn on_error(
    _capture: *mut ffi::OH_AVScreenCapture,
    error_code: i32,
    user_data: *mut c_void,
) {
    log::error!("OH_AVScreenCapture error {error_code}");
    // SAFETY: Callback context remains valid while registered with the SDK.
    unsafe { &*user_data.cast::<Callbacks>() }.capture_error(error_code);
}

/// Invoked on a native OHOS thread when a new buffer is available.
unsafe extern "C" fn on_buffer_recorder(
    _capture: *mut ffi::OH_AVScreenCapture,
    buffer: *mut ffi::OH_AVBuffer,
    buffer_type: i32,
    _timestamp: i64,
    user_data: *mut c_void,
) {
    if buffer_type != ffi::OH_AVScreenCaptureBufferType::Video as i32 || buffer.is_null() {
        return;
    }

    // SAFETY: Callback context and video buffer remain valid for this invocation.
    let callbacks = unsafe { &*user_data.cast::<Callbacks>() };
    let CallbackStatus::Started(generation) = *callbacks.status() else {
        return;
    };
    if !callbacks.gate.accepts(generation) {
        return;
    }
    let timestamp = callbacks.created.elapsed();

    let addr = unsafe { ffi::OH_AVBuffer_GetAddr(buffer) };
    if addr.is_null() {
        return;
    }

    let capacity = unsafe { ffi::OH_AVBuffer_GetCapacity(buffer) };
    let Ok(capacity) = usize::try_from(capacity) else {
        return;
    };

    // SAFETY: The callback owns access to buffer until it returns. GetConfig
    // writes to a valid local struct, and the acquired reference is released.
    let config = unsafe {
        let native = ffi::OH_AVBuffer_GetNativeBuffer(buffer);
        if native.is_null() {
            return;
        }
        let mut config = ffi::OH_NativeBuffer_Config::default();
        ffi::OH_NativeBuffer_GetConfig(native, &mut config);
        ffi::OH_NativeBuffer_Unreference(native);
        config
    };
    let (Ok(width), Ok(height), Ok(stride)) = (
        u32::try_from(config.width),
        u32::try_from(config.height),
        usize::try_from(config.stride),
    ) else {
        return;
    };
    let is_bgra = match config.format {
        ffi::NATIVEBUFFER_PIXEL_FMT_RGBA_8888 => false,
        ffi::NATIVEBUFFER_PIXEL_FMT_BGRA_8888 => true,
        _ => return,
    };
    let Some(row_bytes) = rgba_row_bytes(width, height, stride, capacity) else {
        return;
    };

    let mut data = Vec::with_capacity(row_bytes * height as usize);
    for row in 0..height as usize {
        // SAFETY: The callback keeps addr readable. The checked stride and
        // capacity bound every visible row and exclude alignment padding.
        let pixels = unsafe { std::slice::from_raw_parts(addr.add(row * stride), row_bytes) };
        data.extend_from_slice(pixels);
    }
    if is_bgra {
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
    }
    let frame = Frame::new_at(width, height, data, timestamp);

    callbacks.gate.deliver(generation, frame);
}

fn rgba_row_bytes(width: u32, height: u32, stride: usize, capacity: usize) -> Option<usize> {
    let row_bytes = (width as usize).checked_mul(4)?;
    if row_bytes == 0 || stride < row_bytes {
        return None;
    }
    let last_row = (height as usize).checked_sub(1)?;
    let used_bytes = last_row.checked_mul(stride)?.checked_add(row_bytes)?;
    (used_bytes <= capacity).then_some(row_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_terminal_states_end_capture() {
        for state in [1, 2, 3, 4, 10] {
            assert!(is_terminal_state(state));
        }
        for state in [0, 5, 6, 7, 8, 9, 11, 12, 13, 14, i32::MAX] {
            assert!(!is_terminal_state(state));
        }
    }

    #[test]
    fn startup_failure_disconnects_receiver_and_allows_restart() {
        use ffi::OH_AVScreenCaptureStateCode as State;
        use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
        use std::time::Duration;

        let (gate, receiver) =
            DeliveryGate::with_overflow(1, None, None, QueueOverflow::DropIncoming);
        let generation = gate.start();
        let callbacks = Callbacks {
            gate: gate.clone(),
            status: Mutex::new(CallbackStatus::Pending(generation)),
            created: Instant::now(),
        };
        let (result_tx, result_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let receiver = &receiver;
            scope.spawn(move || {
                result_tx
                    .send(receiver.recv_timeout(Duration::from_secs(2)))
                    .unwrap()
            });
            callbacks.state_changed(State::MicUnavailable as i32);
            callbacks.state_changed(State::Started as i32);
            assert_eq!(*callbacks.status(), CallbackStatus::Terminated);
            assert!(matches!(
                result_rx.recv().unwrap(),
                Err(RecvTimeoutError::Disconnected)
            ));
        });
        assert!(matches!(
            receiver.try_recv(),
            Err(TryRecvError::Disconnected)
        ));

        let next = gate.start();
        let callbacks = Callbacks {
            gate: gate.clone(),
            status: Mutex::new(CallbackStatus::Pending(next)),
            created: Instant::now(),
        };
        callbacks.state_changed(State::Started as i32);
        callbacks.state_changed(State::MicUnavailable as i32);
        assert_eq!(*callbacks.status(), CallbackStatus::Started(next));
        gate.deliver(next, Frame::new(1, 1, vec![1; 4]));
        assert_eq!(receiver.try_recv().unwrap().raw, vec![1; 4]);
    }

    #[test]
    fn late_termination_cannot_stop_a_new_session() {
        let (gate, receiver) =
            DeliveryGate::with_overflow(1, None, None, QueueOverflow::DropIncoming);
        let generation = gate.start();
        let old = Callbacks {
            gate: gate.clone(),
            status: Mutex::new(CallbackStatus::Started(generation)),
            created: Instant::now(),
        };
        gate.deliver(generation, Frame::new(1, 1, vec![0; 4]));
        gate.stop();
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        let new = gate.start();
        old.capture_error(ffi::OH_AVSCREEN_CAPTURE_ErrCode::Unknown as i32);
        assert!(!gate.accepts(generation));
        assert!(gate.accepts(new));
        gate.deliver(generation, Frame::new(1, 1, vec![0; 4]));
        gate.deliver(new, Frame::new(1, 1, vec![1; 4]));
        assert_eq!(receiver.try_recv().unwrap().raw, vec![1; 4]);
    }

    #[test]
    fn service_death_retires_a_session_during_stop() {
        use ffi::OH_AVSCREEN_CAPTURE_ErrCode as Code;

        let (gate, receiver) =
            DeliveryGate::with_overflow(1, None, None, QueueOverflow::DropIncoming);
        let callbacks = Callbacks {
            gate,
            status: Mutex::new(CallbackStatus::Stopping),
            created: Instant::now(),
        };
        callbacks.capture_error(Code::OperateNotPermit as i32);
        assert_eq!(*callbacks.status(), CallbackStatus::Stopping);
        callbacks.capture_error(Code::ServiceDied as i32);
        assert_eq!(*callbacks.status(), CallbackStatus::Terminated);
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn validates_padded_rows_and_truncated_frames() {
        assert_eq!(rgba_row_bytes(2, 3, 16, 40), Some(8));
        assert_eq!(rgba_row_bytes(2, 3, 16, 39), None);
        assert_eq!(rgba_row_bytes(2, 3, 7, 24), None);
        assert_eq!(rgba_row_bytes(2, 0, 16, 40), None);
        assert_eq!(rgba_row_bytes(2, 3, usize::MAX, usize::MAX), None);
    }
}
