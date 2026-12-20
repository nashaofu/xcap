// Protocol XML from https://github.com/pop-os/cosmic-protocols/tree/7410f60f26c711ee4b69e42453cb913fbfeb1922/unstable
#![allow(dead_code, unused_imports, clippy::all)]

mod workspace {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "src/linux/wayland/protocols/cosmic-workspace-unstable-v1.xml"
        );
    }

    use self::__interfaces::*;
    wayland_scanner::generate_client_code!(
        "src/linux/wayland/protocols/cosmic-workspace-unstable-v1.xml"
    );
}

pub(super) mod toplevel {
    use super::workspace::*;
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::ext::{foreign_toplevel_list::v1::client::*, workspace::v1::client::*};

    pub mod __interfaces {
        use super::super::workspace::__interfaces::*;
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::ext::{
            foreign_toplevel_list::v1::client::__interfaces::*,
            workspace::v1::client::__interfaces::*,
        };
        wayland_scanner::generate_interfaces!(
            "src/linux/wayland/protocols/cosmic-toplevel-info-unstable-v1.xml"
        );
    }

    use self::__interfaces::*;
    wayland_scanner::generate_client_code!(
        "src/linux/wayland/protocols/cosmic-toplevel-info-unstable-v1.xml"
    );
}

pub(super) mod metadata {
    use wayland_client;

    pub mod __interfaces {
        wayland_scanner::generate_interfaces!(
            "src/linux/wayland/protocols/xcap-cosmic-window-metadata-v1.xml"
        );
    }

    use self::__interfaces::*;
    wayland_scanner::generate_client_code!(
        "src/linux/wayland/protocols/xcap-cosmic-window-metadata-v1.xml"
    );
}

pub(super) mod toplevel_metadata {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "src/linux/wayland/protocols/cosmic-toplevel-metadata-unstable-v1.xml"
        );
    }

    use self::__interfaces::*;
    wayland_scanner::generate_client_code!(
        "src/linux/wayland/protocols/cosmic-toplevel-metadata-unstable-v1.xml"
    );
}
