mod error;
mod hdr_image;
mod monitor;
mod video_recorder;
mod window;

#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
mod platform;

#[cfg(target_os = "windows")]
#[path = "windows/mod.rs"]
mod platform;

#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
#[path = "linux/mod.rs"]
mod platform;

#[cfg(target_os = "android")]
#[path = "android/mod.rs"]
mod platform;

#[cfg(target_env = "ohos")]
#[path = "ohos/mod.rs"]
mod platform;

pub use image;

pub use error::{XCapError, XCapResult};
pub use hdr_image::{HdrCapture, HdrImage};
pub use monitor::Monitor;
pub use window::Window;

pub use video_recorder::CaptureRegion;
pub use video_recorder::DynamicRange;
pub use video_recorder::Frame;
pub use video_recorder::FrameBufferPool;
pub use video_recorder::FrameReceiver;
pub use video_recorder::OutputSize;
pub use video_recorder::VideoRecorder;
pub use video_recorder::VideoRecorderOptions;
