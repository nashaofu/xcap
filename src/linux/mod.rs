mod capture;
pub mod utils;
mod wayland_capture;
mod wayland_screencopy;
mod wayland_video_recorder;
pub mod xorg_capture;
mod xorg_video_recorder;

pub mod impl_monitor;
pub mod impl_video_recorder;
pub mod impl_window;

pub(crate) use wayland_video_recorder::ReceiverShutdown;
