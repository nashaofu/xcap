pub mod impl_monitor;
pub mod impl_video_recorder;
pub mod impl_window;

mod wayland;
mod x11;

pub(crate) use wayland::video_recorder::ReceiverShutdown;
