use std::{
    slice,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{RecvTimeoutError, sync_channel},
    },
    time::{Duration, Instant},
};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_core_foundation::{CFString, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColorSpace, CGDirectDisplayID, kCGColorSpaceExtendedSRGB};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetDataSize,
    CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVImageBufferCGColorSpaceKey, kCVImageBufferYCbCrMatrix_ITU_R_601_4,
    kCVImageBufferYCbCrMatrixKey, kCVPixelFormatType_32BGRA as PIXEL_FORMAT_32BGRA,
    kCVPixelFormatType_64RGBAHalf as PIXEL_FORMAT_64RGBA_HALF,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as PIXEL_FORMAT_420V,
};
use objc2_foundation::{NSArray, NSError, NSObject};
use objc2_screen_capture_kit::{
    SCCaptureDynamicRange, SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamErrorCode, SCStreamErrorDomain, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use scopeguard::defer;

use super::hdr;
use crate::{
    HdrImage, XCapError, XCapResult,
    video_recorder::{
        DeliveryGate, DynamicRange, Frame, FrameBufferPool, OutputSize, VideoRecorderOptions,
    },
};

/// How long to wait for ScreenCaptureKit before giving up.
const START_TIMEOUT: Duration = Duration::from_secs(5);

fn error_message(error: &NSError) -> String {
    error.localizedDescription().to_string()
}

/// Fetch the shareable content list, which is only available through a
/// completion handler. Blocks the calling thread; that is the capture thread.
fn shareable_content() -> XCapResult<Retained<SCShareableContent>> {
    let (tx, rx) = sync_channel::<Result<Retained<SCShareableContent>, String>>(1);
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let result = if !error.is_null() {
                Err(error_message(unsafe { &*error }))
            } else if content.is_null() {
                Err("ScreenCaptureKit returned no shareable content".into())
            } else {
                Ok(unsafe { Retained::retain(content) }.expect("shareable content is not null"))
            };
            let _ = tx.send(result);
        },
    );
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };

    match rx.recv_timeout(START_TIMEOUT) {
        Ok(Ok(content)) => Ok(content),
        Ok(Err(message)) => Err(XCapError::new(message)),
        Err(_) => Err(XCapError::new(
            "ScreenCaptureKit did not return shareable content in time",
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum YcbcrMatrix {
    Bt601,
    Bt709,
}

fn ycbcr_matrix(pixel_buffer: &CVPixelBuffer) -> YcbcrMatrix {
    let matrix = unsafe {
        pixel_buffer
            .attachment(kCVImageBufferYCbCrMatrixKey, std::ptr::null_mut())
            .and_then(|value| value.downcast::<CFString>().ok())
    };
    let bt601 = unsafe { kCVImageBufferYCbCrMatrix_ITU_R_601_4 };
    if matrix
        .as_deref()
        .is_some_and(|value| value.to_string() == bt601.to_string())
    {
        YcbcrMatrix::Bt601
    } else {
        YcbcrMatrix::Bt709
    }
}

struct YcbcrLuts {
    luma: [i32; 256],
    cb_green: [i32; 256],
    cb_blue: [i32; 256],
    cr_red: [i32; 256],
    cr_green: [i32; 256],
}

fn build_ycbcr_luts(matrix: YcbcrMatrix) -> YcbcrLuts {
    let (cb_green, cb_blue, cr_red, cr_green) = match matrix {
        YcbcrMatrix::Bt601 => (-0.391_762_3, 2.017_232_1, 1.596_026_8, -0.812_967_6),
        YcbcrMatrix::Bt709 => (-0.187_324_3, 2.112_401_8, 1.792_741_1, -0.532_909_3),
    };
    let mut luts = YcbcrLuts {
        luma: [0; 256],
        cb_green: [0; 256],
        cb_blue: [0; 256],
        cr_red: [0; 256],
        cr_green: [0; 256],
    };
    for value in 0..256 {
        luts.luma[value] = ((value as f32 - 16.0) * 1.164_383_6).round() as i32;
        let chroma_value = value as f32 - 128.0;
        luts.cb_green[value] = (chroma_value * cb_green).round() as i32;
        luts.cb_blue[value] = (chroma_value * cb_blue).round() as i32;
        luts.cr_red[value] = (chroma_value * cr_red).round() as i32;
        luts.cr_green[value] = (chroma_value * cr_green).round() as i32;
    }
    luts
}

fn ycbcr_luts(matrix: YcbcrMatrix) -> &'static YcbcrLuts {
    static BT601: OnceLock<YcbcrLuts> = OnceLock::new();
    static BT709: OnceLock<YcbcrLuts> = OnceLock::new();
    match matrix {
        YcbcrMatrix::Bt601 => BT601.get_or_init(|| build_ycbcr_luts(YcbcrMatrix::Bt601)),
        YcbcrMatrix::Bt709 => BT709.get_or_init(|| build_ycbcr_luts(YcbcrMatrix::Bt709)),
    }
}

fn rgba_from_420v(
    width: usize,
    height: usize,
    luma: &[u8],
    luma_stride: usize,
    chroma: &[u8],
    chroma_stride: usize,
    matrix: YcbcrMatrix,
) -> Vec<u8> {
    let luts = ycbcr_luts(matrix);
    let chroma_width = width.div_ceil(2);
    let mut rgba = vec![0; width * height * 4];
    for y in 0..height {
        let luma_row = &luma[y * luma_stride..y * luma_stride + width];
        let chroma_row =
            &chroma[(y / 2) * chroma_stride..(y / 2) * chroma_stride + chroma_width * 2];
        for x in 0..width {
            let cb = chroma_row[(x / 2) * 2] as usize;
            let cr = chroma_row[(x / 2) * 2 + 1] as usize;
            let luma = luts.luma[luma_row[x] as usize];
            let out = &mut rgba[(y * width + x) * 4..(y * width + x + 1) * 4];
            out[0] = (luma + luts.cr_red[cr]).clamp(0, 255) as u8;
            out[1] = (luma + luts.cb_green[cb] + luts.cr_green[cr]).clamp(0, 255) as u8;
            out[2] = (luma + luts.cb_blue[cb]).clamp(0, 255) as u8;
            out[3] = 255;
        }
    }
    rgba
}

fn bgra_to_rgba_into(
    data: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    pool: Option<&FrameBufferPool>,
) -> Vec<u8> {
    let row_len = width * 4;
    let total_len = row_len * height;
    let mut buffer = pool.map_or_else(|| Vec::with_capacity(total_len), |p| p.take(total_len));
    debug_assert!(buffer.capacity() >= total_len);
    let dst = &mut buffer.spare_capacity_mut()[..total_len];
    for y in 0..height {
        let src_row = &data[y * bytes_per_row..y * bytes_per_row + row_len];
        let dst_row = &mut dst[y * row_len..(y + 1) * row_len];
        let mut offset = 0usize;
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::{vld4q_u8, vst4q_u8};
            while offset + 64 <= row_len {
                // SAFETY: `offset + 64 <= row_len`, both `src_row` and `dst_row`
                // cover at least `row_len` bytes, and `vld4q_u8`/`vst4q_u8` accept
                // unaligned byte pointers.
                unsafe {
                    let mut px = vld4q_u8(src_row.as_ptr().add(offset));
                    std::mem::swap(&mut px.0, &mut px.2);
                    vst4q_u8(dst_row.as_mut_ptr().add(offset).cast::<u8>(), px);
                }
                offset += 64;
            }
        }
        while offset + 4 <= row_len {
            dst_row[offset].write(src_row[offset + 2]);
            dst_row[offset + 1].write(src_row[offset + 1]);
            dst_row[offset + 2].write(src_row[offset]);
            dst_row[offset + 3].write(src_row[offset + 3]);
            offset += 4;
        }
    }
    // SAFETY: Every byte in `0..total_len` was initialized row-by-row above.
    unsafe { buffer.set_len(total_len) };
    buffer
}

#[derive(Debug)]
struct StreamOutputVars {
    running: Arc<AtomicBool>,
    gate: Arc<DeliveryGate>,
    generation: u64,
    created: Instant,
    buffer_pool: Option<FrameBufferPool>,
    srgb_lut: Option<&'static [u16; 65_536]>,
    biplanar_logged: AtomicBool,
    unsupported_format_logged: AtomicU32,
}

impl StreamOutputVars {
    unsafe fn capture(&self, sample_buffer: &CMSampleBuffer) {
        if !self.running.load(Ordering::Acquire) {
            return;
        }
        let generation = self.generation;
        let timestamp = self.created.elapsed();

        unsafe {
            let Some(pixel_buffer) = CMSampleBuffer::image_buffer(sample_buffer) else {
                return;
            };

            if CVPixelBufferLockBaseAddress(&pixel_buffer, CVPixelBufferLockFlags::ReadOnly) != 0 {
                return;
            }
            defer! {
                CVPixelBufferUnlockBaseAddress(&pixel_buffer, CVPixelBufferLockFlags::ReadOnly);
            };

            let format_type = CVPixelBufferGetPixelFormatType(&pixel_buffer);
            let width = CVPixelBufferGetWidth(&pixel_buffer);
            let height = CVPixelBufferGetHeight(&pixel_buffer);
            if width == 0 || height == 0 {
                return;
            }
            let (Ok(width_u32), Ok(height_u32)) = (u32::try_from(width), u32::try_from(height))
            else {
                return;
            };

            let frame = match format_type {
                PIXEL_FORMAT_32BGRA => {
                    let bytes_per_row = CVPixelBufferGetBytesPerRow(&pixel_buffer);
                    let size = CVPixelBufferGetDataSize(&pixel_buffer);
                    let base_address = CVPixelBufferGetBaseAddress(&pixel_buffer);
                    let Some(row_len) = width.checked_mul(4) else {
                        return;
                    };
                    let Some(min_size) = (height - 1)
                        .checked_mul(bytes_per_row)
                        .and_then(|offset| offset.checked_add(row_len))
                    else {
                        return;
                    };
                    if base_address.is_null() || bytes_per_row < row_len || size < min_size {
                        return;
                    }
                    let data = slice::from_raw_parts(base_address.cast::<u8>(), size);
                    let buffer = bgra_to_rgba_into(
                        data,
                        width,
                        height,
                        bytes_per_row,
                        self.buffer_pool.as_ref(),
                    );
                    Frame::new_at(width_u32, height_u32, buffer, timestamp)
                }
                PIXEL_FORMAT_420V => {
                    let matrix = ycbcr_matrix(&pixel_buffer);
                    if self
                        .biplanar_logged
                        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                    {
                        log::info!(
                            "ScreenCaptureKit delivered SDR 420v; recording as SDR (hdr_requested={} matrix={matrix:?})",
                            self.srgb_lut.is_some()
                        );
                    }
                    let chroma_width = width.div_ceil(2);
                    let chroma_height = height.div_ceil(2);
                    let luma_stride = CVPixelBufferGetBytesPerRowOfPlane(&pixel_buffer, 0);
                    let chroma_stride = CVPixelBufferGetBytesPerRowOfPlane(&pixel_buffer, 1);
                    let luma_address = CVPixelBufferGetBaseAddressOfPlane(&pixel_buffer, 0);
                    let chroma_address = CVPixelBufferGetBaseAddressOfPlane(&pixel_buffer, 1);
                    let Some(luma_len) = (height - 1)
                        .checked_mul(luma_stride)
                        .and_then(|offset| offset.checked_add(width))
                    else {
                        return;
                    };
                    let Some(chroma_row_len) = chroma_width.checked_mul(2) else {
                        return;
                    };
                    let Some(chroma_len) = (chroma_height - 1)
                        .checked_mul(chroma_stride)
                        .and_then(|offset| offset.checked_add(chroma_row_len))
                    else {
                        return;
                    };
                    if luma_address.is_null()
                        || chroma_address.is_null()
                        || luma_stride < width
                        || chroma_stride < chroma_row_len
                    {
                        return;
                    }
                    let luma = slice::from_raw_parts(luma_address.cast::<u8>(), luma_len);
                    let chroma = slice::from_raw_parts(chroma_address.cast::<u8>(), chroma_len);
                    Frame::new_at(
                        width_u32,
                        height_u32,
                        rgba_from_420v(
                            width,
                            height,
                            luma,
                            luma_stride,
                            chroma,
                            chroma_stride,
                            matrix,
                        ),
                        timestamp,
                    )
                }
                PIXEL_FORMAT_64RGBA_HALF if self.srgb_lut.is_some() => {
                    let bytes_per_row = CVPixelBufferGetBytesPerRow(&pixel_buffer);
                    let size = CVPixelBufferGetDataSize(&pixel_buffer);
                    let base_address = CVPixelBufferGetBaseAddress(&pixel_buffer);
                    let Some(row_len) = width.checked_mul(8) else {
                        return;
                    };
                    let Some(min_size) = (height - 1)
                        .checked_mul(bytes_per_row)
                        .and_then(|offset| offset.checked_add(row_len))
                    else {
                        return;
                    };
                    if base_address.is_null() || bytes_per_row < row_len || size < min_size {
                        return;
                    }
                    let data = slice::from_raw_parts(base_address.cast::<u8>(), size);
                    let linear = pixel_buffer
                        .attachment(kCVImageBufferCGColorSpaceKey, std::ptr::null_mut())
                        .and_then(|space| space.downcast::<CGColorSpace>().ok())
                        .is_some_and(|space| hdr::is_linear(Some(&space)));
                    let Some(pixel_bytes) = width
                        .checked_mul(height)
                        .and_then(|pixels| pixels.checked_mul(6))
                    else {
                        return;
                    };
                    let mut pixels = Vec::with_capacity(pixel_bytes);
                    for src_row in data.chunks(bytes_per_row).take(height) {
                        for pixel in src_row[..row_len].as_chunks::<8>().0 {
                            for bytes in pixel.as_chunks::<2>().0.iter().take(3) {
                                let bits = u16::from_le_bytes(*bytes);
                                let out = if linear {
                                    bits
                                } else {
                                    self.srgb_lut.map_or(bits, |lut| lut[bits as usize])
                                };
                                pixels.extend_from_slice(&out.to_le_bytes());
                            }
                        }
                    }
                    let Ok(hdr_image) = HdrImage::try_new(width_u32, height_u32, pixels, 203.0)
                    else {
                        return;
                    };
                    Frame::new_hdr(width_u32, height_u32, hdr_image, timestamp)
                }
                _ => {
                    if self
                        .unsupported_format_logged
                        .compare_exchange(0, format_type, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                    {
                        log::error!(
                            "unexpected ScreenCaptureKit pixel format 0x{format_type:08X}, expected BGRA, 420v or RGhA"
                        );
                    }
                    return;
                }
            };

            self.gate.deliver(generation, frame);
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "XCapStreamOutput"]
    #[ivars = StreamOutputVars]
    #[derive(Debug)]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        #[allow(non_snake_case)]
        unsafe fn stream_didOutputSampleBuffer_ofType(
            &self,
            _stream: &SCStream,
            sample_buffer: &CMSampleBuffer,
            of_type: SCStreamOutputType,
        ) {
            if of_type == SCStreamOutputType::Screen {
                unsafe { self.ivars().capture(sample_buffer) };
            }
        }
    }
);

impl StreamOutput {
    fn new(
        running: Arc<AtomicBool>,
        gate: Arc<DeliveryGate>,
        generation: u64,
        created: Instant,
        buffer_pool: Option<FrameBufferPool>,
        srgb_lut: Option<&'static [u16; 65_536]>,
    ) -> Retained<Self> {
        let this = Self::alloc().set_ivars(StreamOutputVars {
            running,
            gate,
            generation,
            created,
            buffer_pool,
            srgb_lut,
            biplanar_logged: AtomicBool::new(false),
            unsupported_format_logged: AtomicU32::new(0),
        });
        unsafe { msg_send![super(this), init] }
    }
}

#[derive(Debug, Clone)]
pub struct ImplVideoRecorder {
    queue: Retained<DispatchQueue>,
    created: Instant,
    buffer_pool: Option<FrameBufferPool>,
    running: Arc<AtomicBool>,
    gate: Arc<DeliveryGate>,
    lifecycle: Arc<Mutex<CaptureLifecycle>>,
}

#[derive(Debug)]
struct CaptureLifecycle {
    state: CaptureState,
    stream: Retained<SCStream>,
    output: Option<Retained<StreamOutput>>,
    sdr_fallback: Option<(Retained<SCContentFilter>, Retained<SCStreamConfiguration>)>,
}

#[derive(Debug)]
struct CaptureError {
    message: String,
    invalid_configuration: bool,
}

impl From<&NSError> for CaptureError {
    fn from(error: &NSError) -> Self {
        Self {
            message: error_message(error),
            invalid_configuration: error
                .domain()
                .isEqualToString(unsafe { SCStreamErrorDomain })
                && error.code() == SCStreamErrorCode::InvalidParameter.0,
        }
    }
}

type Completion = std::sync::mpsc::Receiver<Result<(), CaptureError>>;

#[derive(Debug)]
enum CaptureState {
    Stopped,
    StoppedAfterInvalidConfiguration,
    Starting(Completion),
    Running,
    Stopping(Completion),
    StopFailed,
    CompletionLost(&'static str),
}

impl CaptureState {
    fn wait_for_completion(&mut self, timeout: Duration) -> XCapResult<Result<(), CaptureError>> {
        let (operation, completion) = match self {
            Self::Starting(completion) => ("startup", completion),
            Self::Stopping(completion) => ("shutdown", completion),
            _ => unreachable!("only pending capture operations have a completion"),
        };
        match completion.recv_timeout(timeout) {
            Ok(result) => Ok(result),
            Err(RecvTimeoutError::Timeout) => Err(XCapError::new(format!(
                "ScreenCaptureKit {operation} is still unconfirmed"
            ))),
            Err(RecvTimeoutError::Disconnected) => {
                *self = Self::CompletionLost(operation);
                Err(Self::completion_lost_error(operation))
            }
        }
    }

    fn settle_start_for_stop(&mut self, timeout: Duration) -> XCapResult<()> {
        *self = match self.wait_for_completion(timeout)? {
            Ok(()) => Self::Running,
            Err(error) => Self::after_start_rejection(&error),
        };
        Ok(())
    }

    fn after_start_rejection(error: &CaptureError) -> Self {
        if error.invalid_configuration {
            Self::StoppedAfterInvalidConfiguration
        } else {
            Self::Stopped
        }
    }

    fn completion_lost_error(operation: &str) -> XCapError {
        XCapError::new(format!(
            "ScreenCaptureKit {operation} completion channel disconnected; create a new recorder"
        ))
    }
}

fn capture_completion() -> (RcBlock<dyn Fn(*mut NSError)>, Completion) {
    let (tx, rx) = sync_channel(1);
    let handler = RcBlock::new(move |error: *mut NSError| {
        let result = if error.is_null() {
            Ok(())
        } else {
            Err(CaptureError::from(unsafe { &*error }))
        };
        let _ = tx.send(result);
    });
    (handler, rx)
}

impl ImplVideoRecorder {
    pub fn new(
        cg_direct_display_id: CGDirectDisplayID,
        display_width: u32,
        display_height: u32,
        scale_factor: f32,
        options: VideoRecorderOptions,
        fps_cap: Option<u32>,
    ) -> XCapResult<(Self, crate::FrameReceiver)> {
        let created = Instant::now();
        let content = shareable_content()?;
        // Excluding the calling process's windows keeps the recorder itself out
        // of the frames; ScreenCaptureKit filters by window objects.
        let excluded: Vec<Retained<SCWindow>> = if options.excludes_own_windows {
            let own_pid = std::process::id() as i32;
            unsafe {
                content
                    .windows()
                    .iter()
                    .filter(|window| window.isOnScreen())
                    .filter(|window| {
                        window
                            .owningApplication()
                            .is_some_and(|app| app.processID() == own_pid)
                    })
                    .collect()
            }
        } else {
            Vec::new()
        };
        let excluded = NSArray::from_retained_slice(&excluded);
        let display = unsafe {
            content
                .displays()
                .iter()
                .find(|display| display.displayID() == cg_direct_display_id)
                .ok_or_else(|| XCapError::new("no shareable display with the requested id"))?
        };

        let scale = if scale_factor > 0. { scale_factor } else { 1. };
        // Keep both spaces side by side: `sourceRect` and the logical size are
        // in display points, while the native frame is that rectangle scaled
        // into pixels. Callers only ever supply the former.
        let (source_rect, logical_width, logical_height, pixel_width, pixel_height) =
            match options.region {
                Some(region) => (
                    CGRect::new(
                        CGPoint::new(region.x as f64, region.y as f64),
                        CGSize::new(region.width as f64, region.height as f64),
                    ),
                    region.width as usize,
                    region.height as usize,
                    (region.width as f32 * scale).round() as usize,
                    (region.height as f32 * scale).round() as usize,
                ),
                None => (
                    CGRect::new(
                        CGPoint::new(0., 0.),
                        CGSize::new(display_width as f64, display_height as f64),
                    ),
                    display_width as usize,
                    display_height as usize,
                    (display_width as f32 * scale).round() as usize,
                    (display_height as f32 * scale).round() as usize,
                ),
            };
        if pixel_width == 0 || pixel_height == 0 {
            return Err(XCapError::new("the recording region is empty"));
        }
        // `width`/`height` are the *output* dimensions in pixels while
        // `sourceRect` stays in display points. Asking for `Logical` means the
        // output is exactly the source rectangle's point size, so the height
        // needs no derivation: ScreenCaptureKit downscales in the compositor
        // before the sample buffer reaches our callback, and the rest of the
        // pipeline sees a quarter of the pixels on a 2x Retina display.
        // `scalesToFit = false` keeps the frame from being letterboxed. Only
        // shrink: at a scale factor of 1 there is nothing to downscale.
        let (output_width, output_height) = match options.output_size {
            OutputSize::Logical
                if logical_width > 0
                    && logical_height > 0
                    && logical_width < pixel_width
                    && logical_height < pixel_height =>
            {
                (logical_width, logical_height)
            }
            _ => (pixel_width, pixel_height),
        };

        let hdr_enabled = options.dynamic_range == DynamicRange::Hdr && hdr::supported();
        let channel_cap = options.channel_capacity.map(|c| c.clamp(1, 16));
        let (gate, rx) = DeliveryGate::new(
            channel_cap.unwrap_or(1),
            fps_cap,
            options.buffer_pool.clone(),
        );
        let running = Arc::new(AtomicBool::new(false));
        let queue = DispatchQueue::new("XCapStreamOutput", DispatchQueueAttr::SERIAL);

        unsafe {
            let filter = SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &excluded,
            );

            let make_configuration = |hdr| {
                let configuration = SCStreamConfiguration::new();
                configuration.setWidth(output_width);
                configuration.setHeight(output_height);
                if hdr {
                    configuration.setCaptureDynamicRange(SCCaptureDynamicRange::HDRLocalDisplay);
                    configuration.setPixelFormat(PIXEL_FORMAT_64RGBA_HALF);
                    configuration.setColorSpaceName(kCGColorSpaceExtendedSRGB);
                } else {
                    configuration.setPixelFormat(PIXEL_FORMAT_32BGRA);
                }
                configuration.setSourceRect(source_rect);
                configuration.setScalesToFit(false);
                configuration.setShowsCursor(options.captures_cursor);
                configuration.setQueueDepth(if channel_cap.is_some_and(|c| c <= 2) {
                    3
                } else if fps_cap.is_none_or(|fps| fps > 60) {
                    8
                } else {
                    5
                });
                if let Some(fps) = fps_cap {
                    configuration.setMinimumFrameInterval(CMTime::new(1, fps as i32));
                }

                configuration
            };
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &make_configuration(hdr_enabled),
                None,
            );
            let sdr_fallback = hdr_enabled.then(|| (filter, make_configuration(false)));

            Ok((
                ImplVideoRecorder {
                    queue: queue.into(),
                    created,
                    buffer_pool: options.buffer_pool.clone(),
                    running,
                    gate,
                    lifecycle: Arc::new(Mutex::new(CaptureLifecycle {
                        state: CaptureState::Stopped,
                        stream,
                        output: None,
                        sdr_fallback,
                    })),
                },
                rx,
            ))
        }
    }

    pub fn start(&self) -> XCapResult<()> {
        let mut capture = self.lifecycle.lock()?;
        match &capture.state {
            CaptureState::Running => return Ok(()),
            CaptureState::Stopped => capture.remove_output()?,
            CaptureState::StoppedAfterInvalidConfiguration => {
                capture.remove_output()?;
                capture.use_sdr_fallback();
                capture.state = CaptureState::Stopped;
            }
            CaptureState::CompletionLost(operation) => {
                return Err(CaptureState::completion_lost_error(operation));
            }
            _ => {
                return Err(XCapError::new(
                    "ScreenCaptureKit operation pending; call stop before restarting",
                ));
            }
        }

        match self.start_stream(&mut capture)? {
            Ok(()) => Ok(()),
            Err(error) => {
                if error.invalid_configuration && capture.use_sdr_fallback() {
                    return self
                        .start_stream(&mut capture)?
                        .map_err(|error| XCapError::new(error.message));
                }
                Err(XCapError::new(error.message))
            }
        }
    }

    fn start_stream(&self, capture: &mut CaptureLifecycle) -> XCapResult<Result<(), CaptureError>> {
        let generation = self.gate.start();
        let output = StreamOutput::new(
            self.running.clone(),
            self.gate.clone(),
            generation,
            self.created,
            self.buffer_pool.clone(),
            capture.sdr_fallback.is_some().then(hdr::srgb_to_linear_lut),
        );
        let protocol: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);
        if let Err(error) = unsafe {
            capture
                .stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    protocol,
                    SCStreamOutputType::Screen,
                    Some(&self.queue),
                )
        } {
            self.gate.stop();
            return Ok(Err(CaptureError::from(&*error)));
        }
        capture.output = Some(output);
        self.running.store(true, Ordering::Release);
        let (handler, completion) = capture_completion();
        unsafe {
            capture
                .stream
                .startCaptureWithCompletionHandler(Some(&handler))
        };
        // Let the channel disconnect if ScreenCaptureKit releases its callback.
        drop(handler);
        capture.state = CaptureState::Starting(completion);
        match capture.state.wait_for_completion(START_TIMEOUT) {
            Ok(Ok(())) => {
                capture.state = CaptureState::Running;
                Ok(Ok(()))
            }
            Ok(Err(error)) => {
                self.gate.stop();
                self.running.store(false, Ordering::Release);
                capture.state = CaptureState::after_start_rejection(&error);
                capture.remove_output()?;
                capture.state = CaptureState::Stopped;
                Ok(Err(error))
            }
            Err(error) => {
                self.gate.stop();
                self.running.store(false, Ordering::Release);
                Err(error)
            }
        }
    }

    pub fn stop(&self) -> XCapResult<()> {
        let mut capture = self.lifecycle.lock()?;
        self.gate.stop();
        self.running.store(false, Ordering::Release);

        if let CaptureState::CompletionLost(operation) = &capture.state {
            return Err(CaptureState::completion_lost_error(operation));
        }
        if matches!(capture.state, CaptureState::Starting(_)) {
            capture.state.settle_start_for_stop(START_TIMEOUT)?;
        }

        if matches!(
            capture.state,
            CaptureState::Running | CaptureState::StopFailed
        ) {
            let (handler, completion) = capture_completion();
            unsafe {
                capture
                    .stream
                    .stopCaptureWithCompletionHandler(Some(&handler))
            };
            drop(handler);
            capture.state = CaptureState::Stopping(completion);
        }

        if matches!(capture.state, CaptureState::Stopping(_)) {
            match capture.state.wait_for_completion(START_TIMEOUT)? {
                Ok(()) => capture.state = CaptureState::Stopped,
                Err(error) => {
                    capture.state = CaptureState::StopFailed;
                    return Err(XCapError::new(error.message));
                }
            }
        }
        capture.remove_output()
    }
}

impl CaptureLifecycle {
    fn use_sdr_fallback(&mut self) -> bool {
        let Some((filter, configuration)) = self.sdr_fallback.take() else {
            return false;
        };
        log::info!("ScreenCaptureKit rejected the HDR configuration, switching to SDR");
        self.stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &configuration,
                None,
            )
        };
        true
    }

    fn remove_output(&mut self) -> XCapResult<()> {
        if let Some(current) = self.output.as_deref() {
            let protocol: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(current);
            unsafe {
                self.stream
                    .removeStreamOutput_type_error(protocol, SCStreamOutputType::Screen)
            }
            .map_err(|error| XCapError::new(error_message(&error)))?;
            self.output = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_screencapturekit_invalid_parameter_triggers_configuration_fallback() {
        use objc2_foundation::NSString;

        let stream_domain = unsafe { SCStreamErrorDomain };
        let other_domain = NSString::from_str("OtherErrorDomain");
        for (domain, code, expected) in [
            (stream_domain, SCStreamErrorCode::InvalidParameter, true),
            (stream_domain, SCStreamErrorCode::UserDeclined, false),
            (&*other_domain, SCStreamErrorCode::InvalidParameter, false),
        ] {
            let error = unsafe { NSError::errorWithDomain_code_userInfo(domain, code.0, None) };
            assert_eq!(CaptureError::from(&*error).invalid_configuration, expected);
        }
    }

    #[test]
    fn pending_start_can_complete_after_a_timeout() {
        let (tx, rx) = sync_channel(1);
        let mut state = CaptureState::Starting(rx);
        let error = state.wait_for_completion(Duration::ZERO).unwrap_err();
        assert!(error.to_string().contains("startup is still unconfirmed"));
        tx.send(Ok(())).unwrap();
        assert!(state.wait_for_completion(Duration::ZERO).unwrap().is_ok());
    }

    #[test]
    fn stop_preserves_late_configuration_rejection_for_restart() {
        for invalid_configuration in [true, false] {
            let (tx, rx) = sync_channel(1);
            let mut state = CaptureState::Starting(rx);
            assert!(state.wait_for_completion(Duration::ZERO).is_err());
            assert!(matches!(state, CaptureState::Starting(_)));

            tx.send(Err(CaptureError {
                message: "start failed".into(),
                invalid_configuration,
            }))
            .unwrap();
            state.settle_start_for_stop(Duration::ZERO).unwrap();

            if invalid_configuration {
                assert!(matches!(
                    state,
                    CaptureState::StoppedAfterInvalidConfiguration
                ));
            } else {
                assert!(matches!(state, CaptureState::Stopped));
            }
        }
    }

    #[test]
    fn dropped_completion_callback_records_terminal_state() {
        for (operation, pending) in [
            (
                "startup",
                CaptureState::Starting as fn(Completion) -> CaptureState,
            ),
            ("shutdown", CaptureState::Stopping),
        ] {
            let (handler, completion) = capture_completion();
            drop(handler);
            let mut state = pending(completion);
            let error = state.wait_for_completion(Duration::ZERO).unwrap_err();
            assert!(matches!(state, CaptureState::CompletionLost(name) if name == operation));
            assert_eq!(
                error.to_string(),
                format!(
                    "ScreenCaptureKit {operation} completion channel disconnected; create a new recorder"
                ),
            );
        }
    }

    #[test]
    fn bgra_to_rgba_handles_padding_tails_and_pool_reuse() {
        let pool = FrameBufferPool::new(2);
        for width in [1usize, 15, 16, 17, 33] {
            let height = 3;
            let row_len = width * 4;
            let stride = row_len + 12;
            let mut src = vec![0xAAu8; stride * height];
            let mut expected = Vec::with_capacity(row_len * height);
            for y in 0..height {
                for x in 0..width {
                    let b = ((x * 7 + y * 13) & 0xff) as u8;
                    let g = ((x * 11 + y * 5 + 40) & 0xff) as u8;
                    let r = ((x * 19 + y * 3 + 90) & 0xff) as u8;
                    let a = ((x + y + 200) & 0xff) as u8;
                    let off = y * stride + x * 4;
                    src[off..off + 4].copy_from_slice(&[b, g, r, a]);
                    expected.extend_from_slice(&[r, g, b, a]);
                }
            }

            let out = bgra_to_rgba_into(&src, width, height, stride, Some(&pool));
            assert_eq!(out, expected, "width={width}");
            let ptr = out.as_ptr();
            pool.recycle(out);

            let reused = bgra_to_rgba_into(&src, width, height, stride, Some(&pool));
            assert_eq!(reused, expected, "width={width}");
            assert_eq!(
                reused.as_ptr(),
                ptr,
                "expected buffer reuse for width={width}"
            );
        }
    }

    #[test]
    fn biplanar_video_range_black_white_and_neutral_decode_to_rgba() {
        let mut luma = vec![0; 8 * 2];
        luma[..4].copy_from_slice(&[16, 16, 16, 16]);
        luma[8..12].copy_from_slice(&[235, 235, 235, 235]);
        let rgba = rgba_from_420v(4, 2, &luma, 8, &[128, 128, 128, 128], 6, YcbcrMatrix::Bt709);
        assert_eq!(&rgba[..16], &[0, 0, 0, 255].repeat(4));
        assert_eq!(&rgba[16..], &[255, 255, 255, 255].repeat(4));

        let neutral = rgba_from_420v(
            2,
            2,
            &[126, 126, 126, 126],
            2,
            &[128, 128],
            2,
            YcbcrMatrix::Bt709,
        );
        assert_eq!(neutral, [128, 128, 128, 255].repeat(4));
    }

    #[test]
    fn each_chroma_pair_colours_its_two_by_two_block() {
        let luma = [63; 16];
        let rgba = rgba_from_420v(
            4,
            4,
            &luma,
            4,
            &[90, 240, 90, 240, 90, 240, 90, 240],
            4,
            YcbcrMatrix::Bt709,
        );
        for y in 0..4 {
            for x in 0..2 {
                let at = (y * 4 + x) * 4;
                let pixel = &rgba[at..at + 3];
                assert!(pixel[0] > 250 && pixel[1] < 5 && pixel[2] < 5);
            }
        }
    }

    #[test]
    fn bt601_matrix_decodes_its_reference_colours() {
        let rgba = rgba_from_420v(
            6,
            1,
            &[81, 81, 145, 145, 41, 41],
            6,
            &[90, 240, 54, 30, 240, 110],
            6,
            YcbcrMatrix::Bt601,
        );
        let expected = [
            [255, 0, 0, 255],
            [255, 0, 0, 255],
            [0, 255, 1, 255],
            [0, 255, 1, 255],
            [0, 0, 255, 255],
            [0, 0, 255, 255],
        ];
        for (pixel, expected) in rgba.as_chunks::<4>().0.iter().zip(expected) {
            for (value, expected) in pixel.iter().zip(expected) {
                assert!(
                    (i32::from(*value) - expected).abs() <= 2,
                    "{pixel:?} component {value} != {expected}"
                );
            }
        }
    }

    #[test]
    fn odd_dimensions_use_rounded_up_chroma_planes() {
        let rgba = rgba_from_420v(
            3,
            3,
            &[126; 9],
            3,
            &[128, 128, 128, 128, 128, 128, 128, 128],
            4,
            YcbcrMatrix::Bt709,
        );
        assert_eq!(rgba.len(), 3 * 3 * 4);
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .all(|p| p == &[128, 128, 128, 255])
        );
    }
}
