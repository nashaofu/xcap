pub(super) mod cosmic;

// Protocol XML from KDE/plasma-wayland-protocols.
pub(super) mod kwin {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "src/linux/wayland/protocols/zkde-screencast-unstable-v1.xml"
        );
    }

    use self::__interfaces::*;
    wayland_scanner::generate_client_code!(
        "src/linux/wayland/protocols/zkde-screencast-unstable-v1.xml"
    );
}
