mod capture;
mod dxgi;
#[cfg(not(feature = "wgc"))]
mod dxgi_video_recorder;
mod gdi;
mod utils;
#[cfg(feature = "wgc")]
mod wgc;
#[cfg(feature = "wgc")]
mod wgc_video_recorder;

pub mod impl_monitor;
pub mod impl_video_recorder;
pub mod impl_window;
