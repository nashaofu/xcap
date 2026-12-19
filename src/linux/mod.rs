pub mod impl_monitor;
pub mod impl_video_recorder;

mod wayland;
mod xorg;

pub(crate) use wayland::video_recorder::ReceiverShutdown;
pub(crate) use xorg::window as impl_window;
