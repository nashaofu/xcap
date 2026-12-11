use std::{
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use crate::{HdrImage, XCapResult, platform::impl_video_recorder::ImplVideoRecorder};

const MAX_FPS: u32 = 360;

/// A rectangle in monitor units, the same space as [`crate::Monitor::capture_region`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Which frame size a video recorder should deliver.
///
/// A capture region is expressed in monitor units (display points on macOS),
/// while frames are always pixels. On a Retina display those differ by the
/// monitor's scale factor, which is a platform detail callers do not know.
/// This enum lets a caller state the intent instead of having to compute a
/// pixel size itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutputSize {
    /// Physical pixels: the source rectangle multiplied by the scale factor.
    /// The default, and the only size DXGI can deliver.
    #[default]
    Native,
    /// The source rectangle's size in monitor units. On macOS
    /// ScreenCaptureKit downscales in the compositor before the sample buffer
    /// reaches the callback, so a 2x display delivers a quarter of the pixels
    /// and the height is simply the region height — no aspect-ratio maths.
    /// macOS only: other platforms deliver `Native` frames instead, so callers
    /// must keep their own downscale as a fallback.
    Logical,
}

/// Which range a video recorder should deliver.
///
/// [`Hdr`](Self::Hdr) requests extended-range frames on Apple Silicon Macs with
/// macOS 15 or later and on Windows with the default DXGI backend. The display
/// and capture backend must support HDR. Windows builds with the `wgc` feature
/// deliver SDR frames for either request.
///
/// A recording can deliver SDR frames after an HDR request. Check [`Frame::hdr`]
/// on each frame before using its pixel data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DynamicRange {
    #[default]
    Sdr,
    Hdr,
}

/// Thread-safe pool of reusable RGBA frame byte buffers.
///
/// Callers such as scroll capture can pass a shared pool into
/// [`VideoRecorderOptions::buffer_pool`] and call [`Self::recycle`] once a
/// captured frame buffer is no longer needed, avoiding repeated large heap
/// allocations and zero-initialization on every frame.
#[derive(Clone, Debug)]
pub struct FrameBufferPool {
    buffers: Arc<Mutex<(Vec<Vec<u8>>, Option<usize>)>>,
    max_buffers: usize,
}

impl FrameBufferPool {
    pub fn new(max_buffers: usize) -> Self {
        Self {
            buffers: Arc::new(Mutex::new((Vec::with_capacity(max_buffers), None))),
            max_buffers,
        }
    }

    /// Take a cleared buffer with at least `len` bytes of capacity, or
    /// allocate a fresh `Vec::with_capacity(len)`.
    pub fn take(&self, len: usize) -> Vec<u8> {
        let mut guard = self.buffers.lock().unwrap_or_else(|p| p.into_inner());
        guard.1 = Some(len);
        if let Some(index) = guard
            .0
            .iter()
            .position(|buf| buf.capacity() >= len && buf.capacity() <= len.saturating_mul(2))
        {
            return guard.0.swap_remove(index);
        }
        drop(guard);
        Vec::with_capacity(len)
    }

    /// Return a consumed buffer to the pool, evicting an older buffer if full.
    pub fn recycle(&self, mut buf: Vec<u8>) {
        if self.max_buffers == 0 || buf.capacity() == 0 {
            return;
        }
        let mut guard = self.buffers.lock().unwrap_or_else(|p| p.into_inner());
        if guard.0.len() == self.max_buffers {
            let wanted = guard.1;
            let suitable = |capacity: usize| {
                wanted.is_some_and(|len| capacity >= len && capacity <= len.saturating_mul(2))
            };
            if !suitable(buf.capacity()) && guard.0.iter().any(|idle| suitable(idle.capacity())) {
                return;
            }
            let index = guard
                .0
                .iter()
                .position(|idle| !suitable(idle.capacity()))
                .unwrap_or(0);
            guard.0.remove(index);
        }
        buf.clear();
        guard.0.push(buf);
    }
}

/// Options for [`crate::Monitor::video_recorder_with_options`].
///
/// Code using a complete struct literal must include [`Self::dynamic_range`].
/// Use [`Self::default`] with the builder methods to inherit defaults for
/// options you do not set.
#[derive(Debug, Clone)]
pub struct VideoRecorderOptions {
    /// Upper bound on the sustained frame rate delivered by [`FrameReceiver`], clamped to `1..=360`.
    pub fps: u32,
    /// Sub-rectangle of the monitor to record, in monitor units.
    /// `None` records the whole monitor.
    pub region: Option<CaptureRegion>,
    /// Draw the mouse cursor into the frames. macOS only; Windows always
    /// excludes it.
    pub captures_cursor: bool,
    /// Leave out the windows owned by the calling process. macOS only; Windows
    /// callers exclude their own windows themselves.
    pub excludes_own_windows: bool,
    /// Which frame size to deliver. [`OutputSize::Logical`] is a macOS-only
    /// best-effort hint; DXGI has no equivalent and always delivers
    /// [`OutputSize::Native`] frames, so callers must keep their own downscale
    /// as a fallback on every platform.
    pub output_size: OutputSize,
    /// Ask for extended-range frames. See [`DynamicRange`].
    pub dynamic_range: DynamicRange,
    /// Channel capacity, clamped to 1..=16 when set. Supported on macOS and Windows.
    /// When full, the oldest queued frame is replaced by the newest.
    /// The default capacity is one frame.
    /// Stopping clears queued frames.
    pub channel_capacity: Option<usize>,
    /// Buffer reuse on macOS and Windows.
    pub buffer_pool: Option<FrameBufferPool>,
}

impl Default for VideoRecorderOptions {
    fn default() -> Self {
        Self {
            fps: 60,
            region: None,
            captures_cursor: true,
            excludes_own_windows: true,
            output_size: OutputSize::Native,
            dynamic_range: DynamicRange::Sdr,
            channel_capacity: None,
            buffer_pool: None,
        }
    }
}

impl VideoRecorderOptions {
    /// Set the frame-rate cap, clamped to `1..=360`.
    pub fn fps(mut self, fps: u32) -> Self {
        self.fps = fps.clamp(1, MAX_FPS);
        self
    }

    #[cfg(any(target_os = "macos", target_os = "windows", test))]
    pub(crate) fn frame_rate_cap(&self) -> u32 {
        self.fps.clamp(1, MAX_FPS)
    }

    pub fn region(mut self, region: CaptureRegion) -> Self {
        self.region = Some(region);
        self
    }

    pub fn captures_cursor(mut self, captures_cursor: bool) -> Self {
        self.captures_cursor = captures_cursor;
        self
    }

    pub fn excludes_own_windows(mut self, excludes_own_windows: bool) -> Self {
        self.excludes_own_windows = excludes_own_windows;
        self
    }

    /// Ask for frames at the source rectangle's logical size. macOS only;
    /// other platforms ignore it and keep delivering native-resolution frames.
    pub fn output_size(mut self, output_size: OutputSize) -> Self {
        self.output_size = output_size;
        self
    }
    pub fn dynamic_range(mut self, dynamic_range: DynamicRange) -> Self {
        self.dynamic_range = dynamic_range;
        self
    }

    /// Set the channel capacity, clamped to 1..=16. Supported on macOS and
    /// Windows (DXGI and WGC). The default capacity is one frame.
    /// Stopping clears queued frames; full queues replace the oldest frame.
    pub fn channel_capacity(mut self, capacity: usize) -> Self {
        self.channel_capacity = Some(capacity.clamp(1, 16));
        self
    }

    /// Reuse buffers on macOS and Windows.
    /// Recycle `frame.raw` after consuming each frame to enable reuse.
    pub fn buffer_pool(mut self, pool: FrameBufferPool) -> Self {
        self.buffer_pool = Some(pool);
        self
    }
}

/// Receiver for video frames. A full queue discards its oldest frame.
#[cfg(not(any(target_os = "macos", target_os = "windows", target_env = "ohos")))]
pub type FrameReceiver = std::sync::mpsc::Receiver<Frame>;

/// Bounded video frame receiver. A full queue drops the incoming frame on
/// OHOS and the oldest queued frame on macOS and Windows.
///
/// On OHOS this replaces the former `std::sync::mpsc::Receiver<Frame>` alias.
/// Use `FrameReceiver` in type annotations and function signatures.
/// A system cancellation or capture error returns a disconnection error for
/// that session. Starting a new session makes the same receiver usable again.
#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
#[derive(Debug)]
pub struct FrameReceiver {
    shared: Arc<FrameQueue>,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
#[derive(Debug)]
struct FrameQueue {
    state: Mutex<FrameQueueState>,
    changed: Condvar,
    capacity: usize,
    interval: Duration,
    pool: Option<FrameBufferPool>,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
impl FrameQueue {
    fn delivery_wait(
        &self,
        now: std::time::Instant,
        next_delivery_at: &mut Option<std::time::Instant>,
    ) -> Duration {
        if self.interval.is_zero() {
            return Duration::ZERO;
        }
        let Some(deadline) = *next_delivery_at else {
            *next_delivery_at = Some(now + self.interval);
            return Duration::ZERO;
        };
        if now < deadline {
            return deadline.duration_since(now);
        }
        let tolerance = Duration::from_millis(1).min(self.interval / 2);
        // Keep the cadence through small wakeup delays. After a long gap,
        // discard missed slots so they cannot be delivered as a burst.
        *next_delivery_at = Some((deadline + self.interval).max(now + (self.interval - tolerance)));
        Duration::ZERO
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
#[derive(Debug, Default)]
struct FrameQueueState {
    frames: std::collections::VecDeque<Frame>,
    generation: u64,
    running: bool,
    receiver_alive: bool,
    closed: bool,
    #[cfg(target_env = "ohos")]
    failed: bool,
    #[cfg(target_env = "ohos")]
    failure_count: u64,
    next_delivery_at: Option<std::time::Instant>,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
impl FrameReceiver {
    pub fn recv(&self) -> Result<Frame, std::sync::mpsc::RecvError> {
        self.receive(None).map_err(|_| std::sync::mpsc::RecvError)
    }

    pub fn try_recv(&self) -> Result<Frame, std::sync::mpsc::TryRecvError> {
        self.recv_timeout(Duration::ZERO)
            .map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => std::sync::mpsc::TryRecvError::Empty,
                std::sync::mpsc::RecvTimeoutError::Disconnected => {
                    std::sync::mpsc::TryRecvError::Disconnected
                }
            })
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Frame, std::sync::mpsc::RecvTimeoutError> {
        self.receive(std::time::Instant::now().checked_add(timeout))
    }

    pub fn iter(&self) -> impl Iterator<Item = Frame> + '_ {
        std::iter::from_fn(|| self.recv().ok())
    }

    pub fn try_iter(&self) -> impl Iterator<Item = Frame> + '_ {
        std::iter::from_fn(|| self.try_recv().ok())
    }

    fn receive(
        &self,
        deadline: Option<std::time::Instant>,
    ) -> Result<Frame, std::sync::mpsc::RecvTimeoutError> {
        use std::sync::mpsc::RecvTimeoutError;
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(target_env = "ohos")]
        let failure_count = state.failure_count;
        loop {
            #[cfg(target_env = "ohos")]
            if state.failed || state.failure_count != failure_count {
                return Err(RecvTimeoutError::Disconnected);
            }
            let now = std::time::Instant::now();
            let until_frame = if state.frames.is_empty() {
                None
            } else {
                let wait = self.shared.delivery_wait(now, &mut state.next_delivery_at);
                if wait.is_zero() {
                    return Ok(state.frames.pop_front().unwrap());
                }
                Some(wait)
            };
            if state.closed && state.frames.is_empty() {
                return Err(RecvTimeoutError::Disconnected);
            }
            let remaining = deadline.map(|d| d.saturating_duration_since(now));
            if remaining == Some(Duration::ZERO) {
                return Err(RecvTimeoutError::Timeout);
            }
            let wait = match (remaining, until_frame) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            state = if let Some(wait) = wait {
                self.shared
                    .changed
                    .wait_timeout(state, wait)
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            } else {
                self.shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner())
            };
        }
    }
}

#[cfg(target_env = "ohos")]
impl IntoIterator for FrameReceiver {
    type Item = Frame;
    type IntoIter = std::iter::FromFn<Box<dyn FnMut() -> Option<Frame> + Send>>;

    fn into_iter(self) -> Self::IntoIter {
        std::iter::from_fn(Box::new(move || self.recv().ok()))
    }
}

#[cfg(target_env = "ohos")]
impl<'a> IntoIterator for &'a FrameReceiver {
    type Item = Frame;
    type IntoIter = std::iter::FromFn<Box<dyn FnMut() -> Option<Frame> + 'a>>;

    fn into_iter(self) -> Self::IntoIter {
        std::iter::from_fn(Box::new(move || self.recv().ok()))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
impl Drop for FrameReceiver {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.receiver_alive = false;
        state.frames.clear();
        self.shared.changed.notify_all();
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
#[derive(Debug)]
pub(crate) struct DeliveryGate {
    shared: Arc<FrameQueue>,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
impl DeliveryGate {
    pub fn new(
        capacity: usize,
        fps_cap: Option<u32>,
        pool: Option<FrameBufferPool>,
    ) -> (Arc<Self>, FrameReceiver) {
        let interval = fps_cap.map_or(Duration::ZERO, |fps| {
            Duration::from_nanos(1_000_000_000_u64.div_ceil(u64::from(fps)))
        });
        let shared = Arc::new(FrameQueue {
            state: Mutex::new(FrameQueueState {
                receiver_alive: true,
                ..Default::default()
            }),
            changed: Condvar::new(),
            capacity,
            interval,
            pool,
        });
        (
            Arc::new(Self {
                shared: shared.clone(),
            }),
            FrameReceiver { shared },
        )
    }
    pub fn start(&self) -> u64 {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.generation = state.generation.wrapping_add(1);
        state.running = true;
        #[cfg(target_env = "ohos")]
        {
            state.failed = false;
        }
        state.next_delivery_at = None;
        self.shared.changed.notify_all();
        state.generation
    }
    pub fn stop(&self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        self.clear(&mut state);
    }

    #[cfg(target_env = "ohos")]
    pub fn fail_generation(&self, generation: u64) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.generation == generation {
            self.clear(&mut state);
            state.failed = true;
            state.failure_count = state.failure_count.wrapping_add(1);
            self.shared.changed.notify_all();
        }
    }

    fn clear(&self, state: &mut FrameQueueState) {
        state.running = false;
        while let Some(frame) = state.frames.pop_front() {
            if let Some(pool) = &self.shared.pool {
                pool.recycle(frame.raw);
            }
        }
    }
    #[cfg(all(target_os = "windows", not(feature = "wgc")))]
    pub fn wait_for_generation(&self) -> Option<u64> {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let state = self
            .shared
            .changed
            .wait_while(state, |s| !s.running && !s.closed && s.receiver_alive)
            .unwrap_or_else(|e| e.into_inner());
        (!state.closed && state.receiver_alive).then_some(state.generation)
    }

    #[cfg(any(target_env = "ohos", all(target_os = "windows", not(feature = "wgc"))))]
    pub fn is_connected(&self) -> bool {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        !state.closed && state.receiver_alive
    }

    #[cfg(target_env = "ohos")]
    pub fn accepts(&self, generation: u64) -> bool {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        !state.closed && state.running && state.generation == generation && state.receiver_alive
    }

    #[cfg(all(target_os = "windows", feature = "wgc"))]
    pub fn is_running(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
    }

    pub fn close(&self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        self.shared.changed.notify_all();
    }

    pub fn deliver(&self, generation: u64, frame: Frame) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || !state.running || state.generation != generation || !state.receiver_alive
        {
            if let Some(pool) = &self.shared.pool {
                pool.recycle(frame.raw);
            }
            return;
        }
        #[cfg(target_env = "ohos")]
        if state.frames.len() == self.shared.capacity {
            return;
        }
        #[cfg(not(target_env = "ohos"))]
        if state.frames.len() == self.shared.capacity
            && let Some(old) = state.frames.pop_front()
            && let Some(pool) = &self.shared.pool
        {
            pool.recycle(old.raw);
        }
        state.frames.push_back(frame);
        self.shared.changed.notify_all();
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_env = "ohos"))]
impl Drop for DeliveryGate {
    fn drop(&mut self) {
        self.close();
    }
}

/// One video frame in SDR or HDR.
///
/// Use [`Self::new`] or [`Self::new_at`] to construct SDR frames. Code that
/// destructures a frame can use `..` to omit fields it does not need.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// For SDR frames, tightly packed RGBA pixels (`width * height * 4` bytes).
    /// For HDR frames, this buffer is empty and [`Self::hdr`] holds the pixels.
    pub raw: Vec<u8>,
    /// Linear scRGB image for HDR frames. SDR frames have `None` here.
    pub hdr: Option<HdrImage>,
    /// Time since the recorder was created.
    pub timestamp: Duration,
}

impl Frame {
    pub fn new(width: u32, height: u32, raw: Vec<u8>) -> Self {
        Self {
            width,
            height,
            raw,
            hdr: None,
            timestamp: Duration::ZERO,
        }
    }

    pub fn new_at(width: u32, height: u32, raw: Vec<u8>, timestamp: Duration) -> Self {
        Self {
            width,
            height,
            raw,
            hdr: None,
            timestamp,
        }
    }

    /// Construct an HDR frame using the image's dimensions.
    pub fn new_hdr(hdr: HdrImage, timestamp: Duration) -> Self {
        Self {
            width: hdr.width(),
            height: hdr.height(),
            raw: Vec::new(),
            hdr: Some(hdr),
            timestamp,
        }
    }
}

#[allow(dead_code)]
#[derive(Debug)]
pub(crate) struct RecorderWaker {
    parking: Mutex<bool>,
    condvar: Condvar,
}

impl RecorderWaker {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            parking: Mutex::new(true),
            condvar: Condvar::new(),
        }
    }
    #[allow(dead_code)]
    pub fn wake(&self) -> XCapResult<()> {
        let mut parking = self.parking.lock()?;
        *parking = false;
        self.condvar.notify_one();

        Ok(())
    }
    #[allow(dead_code)]
    pub fn sleep(&self) -> XCapResult<()> {
        let mut parking = self.parking.lock()?;
        *parking = true;

        Ok(())
    }
    #[allow(dead_code)]
    pub fn wait(&self) -> XCapResult<()> {
        let mut parking = self.parking.lock()?;
        while *parking {
            parking = self.condvar.wait(parking)?;
        }

        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct VideoRecorder {
    impl_video_recorder: ImplVideoRecorder,
}

impl VideoRecorder {
    pub(crate) fn new(impl_video_recorder: ImplVideoRecorder) -> VideoRecorder {
        VideoRecorder {
            impl_video_recorder,
        }
    }
}

impl VideoRecorder {
    pub fn start(&self) -> XCapResult<()> {
        self.impl_video_recorder.start()
    }
    pub fn stop(&self) -> XCapResult<()> {
        self.impl_video_recorder.stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rate_cap_preserves_zero_and_supports_high_frame_rates() {
        let mut options = VideoRecorderOptions::default();
        assert_eq!(options.frame_rate_cap(), 60);
        options.fps = 0;
        assert_eq!(options.frame_rate_cap(), 1);
        options.fps = u32::MAX;
        assert_eq!(options.frame_rate_cap(), 360);
        assert_eq!(options.clone().fps(0).fps, 1);
        assert_eq!(options.clone().fps(240).fps, 240);
        assert_eq!(options.fps(u32::MAX).fps, 360);
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn pacing_delivers_near_the_cap_with_a_faster_source() {
        let wake_delay = Duration::from_micros(200);
        let run_time = Duration::from_secs(10);
        let start = std::time::Instant::now();
        for (source_micros, fps_cap, round_wait_to_millis) in [
            (2500, Some(360), false),
            (2500, Some(360), true),
            (2000, Some(360), true),
            (2500, None, false),
        ] {
            let source_interval = Duration::from_micros(source_micros);
            let (gate, _) = DeliveryGate::new(1, fps_cap, None);
            let mut next_delivery_at = None;
            let mut next_source_frame = start;
            let mut wake_at = None;
            let mut delivered = 0;

            loop {
                // A new frame replaces any pending frame. A timed wake can also
                // deliver a pending frame between source arrivals.
                let now = wake_at.map_or(next_source_frame, |wake| next_source_frame.min(wake));
                let elapsed = now.duration_since(start);
                if elapsed >= run_time {
                    break;
                }
                if now == next_source_frame {
                    next_source_frame += source_interval;
                }
                let wait = gate.shared.delivery_wait(now, &mut next_delivery_at);
                if wait.is_zero() {
                    delivered += 1;
                    wake_at = None;
                    if let Some(fps) = fps_cap {
                        assert!(
                            (delivered - 1) * 1_000_000_000 <= elapsed.as_nanos() * u128::from(fps)
                        );
                    }
                } else {
                    let timer_wait = if round_wait_to_millis {
                        // Model the millisecond timeout of a Windows condition variable.
                        Duration::from_millis(wait.as_nanos().div_ceil(1_000_000) as u64)
                    } else {
                        wait + wake_delay
                    };
                    wake_at = Some(now + timer_wait);
                }
            }

            if let Some(fps) = fps_cap {
                let expected = u128::from(fps) * u128::from(run_time.as_secs());
                // Allow up to 2% throughput loss from millisecond rounding.
                let minimum = if round_wait_to_millis {
                    (expected * 98).div_ceil(100)
                } else {
                    expected - 1
                };
                assert!(
                    (minimum..=expected).contains(&delivered),
                    "delivered {delivered} frames, expected {minimum}..={expected} \
                     (source interval: {source_micros} µs, millisecond timeout: {round_wait_to_millis})"
                );
            } else {
                assert_eq!(delivered, run_time.as_nanos() / source_interval.as_nanos());
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn pacing_absorbs_wakeup_jitter_without_bursting_after_idle() {
        let (gate, _) = DeliveryGate::new(1, Some(100), None);
        let start = std::time::Instant::now();
        let mut deadline = None;
        let mut wait_at = |millis| {
            gate.shared
                .delivery_wait(start + Duration::from_millis(millis), &mut deadline)
        };

        assert_eq!(wait_at(0), Duration::ZERO);
        assert_eq!(wait_at(9), Duration::from_millis(1));
        assert_eq!(wait_at(11), Duration::ZERO);
        assert_eq!(wait_at(20), Duration::ZERO);
        assert_eq!(wait_at(1000), Duration::ZERO);
        assert_eq!(wait_at(1000), Duration::from_millis(9));
    }

    #[test]
    fn pool_preserves_buffers_for_other_sizes() {
        let pool = FrameBufferPool::new(2);
        let small = Vec::with_capacity(128);
        let large = Vec::with_capacity(1024);
        let small_ptr = small.as_ptr();
        let large_ptr = large.as_ptr();
        pool.recycle(small);
        pool.recycle(large);
        let reused_small = pool.take(128);
        let reused_large = pool.take(1024);
        assert_eq!(reused_small.as_ptr(), small_ptr);
        assert_eq!(reused_large.as_ptr(), large_ptr);
    }

    #[test]
    fn pool_adapts_when_size_changes_and_pool_is_full() {
        let pool = FrameBufferPool::new(1);
        pool.recycle(Vec::with_capacity(128));
        let large = pool.take(1024);
        let ptr = large.as_ptr();
        pool.recycle(large);
        let reused = pool.take(1024);
        assert_eq!(reused.as_ptr(), ptr);
    }

    #[test]
    fn newer_buffer_is_kept_when_an_old_buffer_returns_first() {
        let pool = FrameBufferPool::new(1);
        let old = Vec::with_capacity(128);
        let large = pool.take(1024);
        let ptr = large.as_ptr();
        pool.recycle(old);
        pool.recycle(large);
        let reused = pool.take(1024);
        assert_eq!(reused.as_ptr(), ptr);
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn queue_retains_latest_and_clears_on_stop() {
        let (gate, rx) = DeliveryGate::new(1, None, None);
        let generation = gate.start();
        gate.deliver(generation, Frame::new(1, 1, vec![1; 4]));
        gate.deliver(generation, Frame::new(1, 1, vec![2; 4]));
        assert_eq!(rx.try_recv().unwrap().raw, vec![2; 4]);
        gate.deliver(generation, Frame::new(1, 1, vec![3; 4]));
        gate.stop();
        assert!(rx.try_recv().is_err());
        let new_generation = gate.start();
        gate.deliver(generation, Frame::new(1, 1, vec![4; 4]));
        gate.deliver(new_generation, Frame::new(1, 1, vec![5; 4]));
        assert_eq!(rx.try_recv().unwrap().raw, vec![5; 4]);
    }

    #[test]
    fn old_buffer_returned_late_does_not_evict_current_size() {
        let pool = FrameBufferPool::new(1);
        let old = Vec::with_capacity(128);
        let current = pool.take(1024);
        let ptr = current.as_ptr();
        pool.recycle(current);
        pool.recycle(old);
        let reused = pool.take(1024);
        assert_eq!(reused.as_ptr(), ptr);
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn rate_limit_delays_the_final_frame_without_another_capture() {
        let interval = Duration::from_millis(10);
        let (gate, rx) = DeliveryGate::new(1, Some(100), None);
        let generation = gate.start();
        gate.deliver(generation, Frame::new(1, 1, vec![1; 4]));
        let before_first_receive = std::time::Instant::now();
        rx.recv().unwrap();
        gate.deliver(generation, Frame::new(1, 1, vec![2; 4]));
        gate.deliver(generation, Frame::new(1, 1, vec![3; 4]));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap().raw,
            vec![3; 4]
        );
        assert!(before_first_receive.elapsed() >= interval);
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn explicitly_closing_a_live_producer_disconnects_receiver() {
        let (gate, rx) = DeliveryGate::new(1, None, None);
        gate.close();
        assert_eq!(
            rx.recv_timeout(Duration::ZERO).unwrap_err(),
            std::sync::mpsc::RecvTimeoutError::Disconnected
        );
    }

    #[test]
    fn frame_buffer_pool_reuses_matching_buffers_and_caps_idle_count() {
        let pool = FrameBufferPool::new(2);
        let a = Vec::with_capacity(128);
        let b = Vec::with_capacity(128);
        let c = Vec::with_capacity(128);
        pool.recycle(a);
        pool.recycle(b);
        pool.recycle(c);

        let reused1 = pool.take(128);
        let reused2 = pool.take(128);
        assert!(reused1.capacity() >= 128 && reused2.capacity() >= 128);
        assert!(reused1.as_ptr() != reused2.as_ptr());

        // Mismatched capacities are not returned for this request.
        pool.recycle(vec![1u8; 64]);
        let larger = pool.take(128);
        assert!(larger.capacity() >= 128);

        pool.recycle(vec![0u8; 512]);
        let smaller = pool.take(128);
        assert!(smaller.capacity() <= 256);
    }
}
