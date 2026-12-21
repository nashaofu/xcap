use crate::FrameReceiver;
use image::RgbaImage;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::HdrImage;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::video_recorder::VideoRecorderOptions;
use crate::{VideoRecorder, error::XCapResult, platform::impl_monitor::ImplMonitor};

#[derive(Debug, Clone)]
pub struct Monitor {
    pub(crate) impl_monitor: ImplMonitor,
}

impl Monitor {
    pub(crate) fn new(impl_monitor: ImplMonitor) -> Monitor {
        Monitor { impl_monitor }
    }
}

impl Monitor {
    pub fn all() -> XCapResult<Vec<Monitor>> {
        let monitors = ImplMonitor::all()?
            .iter()
            .map(|impl_monitor| Monitor::new(impl_monitor.clone()))
            .collect();

        Ok(monitors)
    }

    pub fn from_point(x: i32, y: i32) -> XCapResult<Monitor> {
        let impl_monitor = ImplMonitor::from_point(x, y)?;

        Ok(Monitor::new(impl_monitor))
    }
}

impl Monitor {
    /// Unique identifier associated with the screen.
    pub fn id(&self) -> XCapResult<u32> {
        self.impl_monitor.id()
    }
    /// The display name
    pub fn name(&self) -> XCapResult<String> {
        self.impl_monitor.name()
    }
    /// The display friendly name
    pub fn friendly_name(&self) -> XCapResult<String> {
        self.impl_monitor.friendly_name()
    }
    /// The screen x coordinate.
    pub fn x(&self) -> XCapResult<i32> {
        self.impl_monitor.x()
    }
    /// The screen x coordinate.
    pub fn y(&self) -> XCapResult<i32> {
        self.impl_monitor.y()
    }
    /// Screen width in monitor units, which can be logical units on Linux.
    pub fn width(&self) -> XCapResult<u32> {
        self.impl_monitor.width()
    }
    /// Screen height in monitor units, which can be logical units on Linux.
    pub fn height(&self) -> XCapResult<u32> {
        self.impl_monitor.height()
    }
    /// Can be 0, 90, 180, 270, represents screen rotation in clock-wise degrees.
    pub fn rotation(&self) -> XCapResult<f32> {
        self.impl_monitor.rotation()
    }
    /// Output device's pixel scale factor.
    pub fn scale_factor(&self) -> XCapResult<f32> {
        self.impl_monitor.scale_factor()
    }
    /// The screen refresh rate.
    pub fn frequency(&self) -> XCapResult<f32> {
        self.impl_monitor.frequency()
    }
    /// Whether the screen is the main screen
    pub fn is_primary(&self) -> XCapResult<bool> {
        self.impl_monitor.is_primary()
    }

    /// Whether the screen is builtin
    pub fn is_builtin(&self) -> XCapResult<bool> {
        self.impl_monitor.is_builtin()
    }
}

impl Monitor {
    /// Capture an image of the monitor.
    ///
    /// On Wayland, capture follows the selected output after layout changes.
    /// If the output disappears, enumerate monitors again before retrying.
    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        self.impl_monitor.capture_image()
    }

    /// Capture a rectangle relative to the monitor origin, in the same units
    /// as [Self::width] and [Self::height]. Scaling can change the image size.
    /// On Wayland the bounds are checked against the current output layout.
    pub fn capture_region(&self, x: u32, y: u32, width: u32, height: u32) -> XCapResult<RgbaImage> {
        self.impl_monitor.capture_region(x, y, width, height)
    }

    /// Capture the monitor as half-float scRGB pixels.
    ///
    /// On macOS, this requires Apple Silicon and macOS 15 or later.
    /// On Windows, this uses DXGI even when the `wgc` feature is enabled.
    /// The method can return [`crate::XCapError::NotSupported`] when the backend
    /// cannot provide HDR pixels.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn capture_image_hdr(&self) -> XCapResult<HdrImage> {
        self.impl_monitor.capture_image_hdr()
    }

    /// Capture an HDR monitor image with SDR RGBA and BGRA previews.
    ///
    /// Available on Apple Silicon Macs with macOS 15 or later and on Windows.
    /// Windows uses DXGI, including when the `wgc` feature is enabled.
    /// Both platforms return the same HDR image, RGBA preview, BGRA bytes, and
    /// highlight flag. Windows generates the SDR preview from the decoded HDR
    /// image, while macOS creates it during pixel conversion.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn capture_image_hdr_with_preview(&self) -> XCapResult<crate::HdrCapture> {
        self.impl_monitor.capture_image_hdr_with_preview()
    }

    /// Create a video recorder and its frame receiver.
    ///
    /// On KDE Wayland, creation uses KWin directly and requires native screencast authorization.
    /// On GNOME Wayland, creation uses Mutter directly and requires access to its ScreenCast API.
    /// On COSMIC Wayland, an available native output capture interface and a dedicated
    /// connection allow recording the selected monitor directly at up to 30 FPS.
    /// Native COSMIC capture begins in the background after starting the recorder.
    /// If capture fails, the receiver reports disconnection and the recorder can be restarted.
    /// The Wayland portal path requests screen sharing when creating the recorder.
    /// The first request usually prompts the user to select and share the monitor.
    /// When the portal grants persistent authorization, later requests can restore it.
    /// Stopping and restarting the same recorder reuses the existing portal session.
    pub fn video_recorder(&self) -> XCapResult<(VideoRecorder, FrameReceiver)> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            self.video_recorder_with_options(VideoRecorderOptions::default())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let (impl_video_recorder, receiver) = self.impl_monitor.video_recorder()?;
            Ok((VideoRecorder::new(impl_video_recorder), receiver))
        }
    }

    /// Create a video recorder with a region, frame-rate cap and cursor options.
    ///
    /// Only macOS and Windows implement the options; the other platforms keep
    /// the plain [`Self::video_recorder`]. The cursor options are macOS-only;
    /// Windows duplication does not include the cursor.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn video_recorder_with_options(
        &self,
        options: VideoRecorderOptions,
    ) -> XCapResult<(VideoRecorder, FrameReceiver)> {
        let fps_cap = options.frame_rate_cap();
        self.video_recorder_with_frame_rate(options, Some(fps_cap))
    }

    /// Create a video recorder without an xcap frame-rate cap.
    ///
    /// This overrides `options.fps`. On macOS, ScreenCaptureKit uses its
    /// maximum supported frame rate. DXGI uses the desktop update cadence. WGC
    /// requests a 1 ms minimum update interval where supported and otherwise
    /// uses the system default. Actual delivery depends on screen updates and
    /// how fast frames can be captured and consumed.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn video_recorder_with_native_fps(
        &self,
        options: VideoRecorderOptions,
    ) -> XCapResult<(VideoRecorder, FrameReceiver)> {
        self.video_recorder_with_frame_rate(options, None)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn video_recorder_with_frame_rate(
        &self,
        options: VideoRecorderOptions,
        fps_cap: Option<u32>,
    ) -> XCapResult<(VideoRecorder, FrameReceiver)> {
        let (impl_video_recorder, receiver) = self.impl_monitor.video_recorder(options, fps_cap)?;
        Ok((VideoRecorder::new(impl_video_recorder), receiver))
    }
}

#[cfg(test)]
mod tests {
    use crate::XCapError;

    use super::*;

    #[test]
    fn test_capture_region_out_of_bounds() {
        let monitors = Monitor::all().unwrap();
        let monitor = &monitors[0]; // Get first monitor

        // Try to capture a region that extends beyond monitor bounds
        let x = monitor.width().unwrap() / 2;
        let y = monitor.height().unwrap() / 2;
        let width = monitor.width().unwrap();
        let height = monitor.height().unwrap();

        let result = monitor.capture_region(x, y, width, height);

        match result {
            Err(XCapError::InvalidCaptureRegion(_)) => (),
            _ => panic!("Expected InvalidCaptureRegion error"),
        }
    }
}
