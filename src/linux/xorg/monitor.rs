use std::ffi::CStr;

use xcb::{
    Xid,
    randr::{
        GetCrtcInfo, GetMonitors, GetOutputInfo, GetOutputProperty, GetScreenResources, Mode,
        ModeFlag, ModeInfo, MonitorInfoBuf, Output, Rotation,
    },
    x::{ATOM_ANY, ATOM_RESOURCE_MANAGER, ATOM_STRING, CURRENT_TIME, GetProperty},
};

use crate::{XCapError, XCapResult};

use super::connection::{
    get_atom, get_current_screen_buf, get_monitor_info_buf, get_xcb_connection_and_index,
};

#[derive(Debug, Clone)]
pub(crate) struct XorgMonitor {
    pub(super) output: Output,
}

// Use the same global edge for adjacent monitors, including negative origins.
pub(in crate::platform) fn logical_axis(origin: i16, pixels: u16, scale: f64) -> (i32, u32) {
    let edge = |p: i32| {
        let v = f64::from(p) / scale;
        // Decimal DPI and division can round an exact edge just below an integer.
        let nearest = v.round();
        if (v - nearest).abs() <= 4.0 * f64::EPSILON * v.abs() {
            nearest as i32
        } else {
            v.floor() as i32
        }
    };
    let start = edge(i32::from(origin));
    let end = edge(i32::from(origin) + i32::from(pixels));
    (start, end.abs_diff(start))
}

// per https://gitlab.freedesktop.org/xorg/app/xrandr/-/blob/master/xrandr.c#L576
fn get_current_frequency(mode_infos: Vec<ModeInfo>, mode: Mode) -> f32 {
    let mode_info = match mode_infos.iter().find(|m| m.id == mode.resource_id()) {
        Some(mode_info) => mode_info,
        _ => return 0.0,
    };

    let vtotal = {
        let mut val = mode_info.vtotal;
        if mode_info.mode_flags.contains(ModeFlag::DOUBLE_SCAN) {
            val *= 2;
        }
        if mode_info.mode_flags.contains(ModeFlag::INTERLACE) {
            val /= 2;
        }
        val
    };

    if vtotal != 0 && mode_info.htotal != 0 {
        (mode_info.dot_clock as f32) / (vtotal as f32 * mode_info.htotal as f32)
    } else {
        0.0
    }
}

fn get_scale_factor() -> XCapResult<f64> {
    let (conn, _) = get_xcb_connection_and_index()?;

    let screen_buf = get_current_screen_buf()?;

    let get_property_cookie = conn.send_request(&GetProperty {
        delete: false,
        window: screen_buf.root(),
        property: ATOM_RESOURCE_MANAGER,
        r#type: ATOM_STRING,
        long_offset: 0,
        long_length: 16384,
    });

    let get_property_reply = conn.wait_for_reply(get_property_cookie)?;

    let resources = String::from_utf8_lossy(get_property_reply.value());
    xft_scale(&resources).ok_or_else(|| XCapError::new("Invalid or missing Xft.dpi"))
}

fn xft_scale(resources: &str) -> Option<f64> {
    let dpi = resources.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim() != "Xft.dpi" {
            return None;
        }
        value.trim().parse::<f64>().ok()
    })?;
    let scale = dpi / 96.0;
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

#[test]
fn exact_fractional_dpi_edges_keep_their_logical_size() {
    let scale = xft_scale("Xft.dpi: 153.6").unwrap();
    for (pixels, logical) in [
        (1920, 1200),
        (1080, 675),
        (2560, 1600),
        (1440, 900),
        (3840, 2400),
        (2160, 1350),
    ] {
        assert_eq!(logical_axis(0, pixels, scale), (0, logical));
        assert_eq!(
            logical_axis(-(pixels as i16), pixels, scale),
            (-(logical as i32), logical)
        );
    }
    assert_eq!(
        logical_axis(0, 2200, xft_scale("Xft.dpi: 110").unwrap()),
        (0, 1920)
    );
    assert_eq!(logical_axis(0, 1919, scale), (0, 1199));
    assert_eq!(logical_axis(0, 1920, 1.6000001), (0, 1199));
}

#[test]
fn parses_xft_resources() {
    assert_eq!(xft_scale("Xft.antialias: 1\nXft.dpi: 144\n"), Some(1.5));
    assert_eq!(xft_scale("Xft.dpi:\t192"), Some(2.0));
    assert_eq!(xft_scale("Xft.dpi: 0"), None);
    assert_eq!(xft_scale("Xft.dpi: inf"), None);
}

fn get_rotation_frequency(mode_infos: Vec<ModeInfo>, output: &Output) -> XCapResult<(f32, f32)> {
    let (conn, _) = get_xcb_connection_and_index()?;
    let get_output_info_cookie = conn.send_request(&GetOutputInfo {
        output: *output,
        config_timestamp: CURRENT_TIME,
    });

    let get_output_info_reply = conn.wait_for_reply(get_output_info_cookie)?;

    let get_crtc_info_cookie = conn.send_request(&GetCrtcInfo {
        crtc: get_output_info_reply.crtc(),
        config_timestamp: CURRENT_TIME,
    });

    let get_crtc_info_reply = conn.wait_for_reply(get_crtc_info_cookie)?;

    let mode = get_crtc_info_reply.mode();

    let rotation = match get_crtc_info_reply.rotation() {
        Rotation::ROTATE_0 => 0.0,
        Rotation::ROTATE_90 => 90.0,
        Rotation::ROTATE_180 => 180.0,
        Rotation::ROTATE_270 => 270.0,
        _ => 0.0,
    };

    let frequency = get_current_frequency(mode_infos, mode);

    Ok((rotation, frequency))
}

fn get_mode_infos() -> XCapResult<Vec<ModeInfo>> {
    let (conn, _) = get_xcb_connection_and_index()?;

    let screen_buf = get_current_screen_buf()?;

    let get_screen_resources_cookie = conn.send_request(&GetScreenResources {
        window: screen_buf.root(),
    });

    let get_screen_resources_reply = conn.wait_for_reply(get_screen_resources_cookie)?;

    let mode_infos = get_screen_resources_reply.modes().to_vec();

    Ok(mode_infos)
}

fn get_output_edid(output: Output) -> XCapResult<Vec<u8>> {
    let (conn, _) = get_xcb_connection_and_index()?;
    let atom = get_atom("EDID")?;

    let get_output_property_cookie = conn.send_request(&GetOutputProperty {
        output,
        property: atom,
        r#type: ATOM_ANY,
        long_offset: 0,
        long_length: 128,
        delete: false,
        pending: false,
    });
    let get_output_property_reply = conn.wait_for_reply(get_output_property_cookie)?;

    let edid = get_output_property_reply.data::<u8>().to_vec();

    Ok(edid)
}

fn is_builtin_edid(edid: &[u8]) -> bool {
    const DESCRIPTOR_OFFSET: usize = 0x36;

    // 遍历 EDID 描述符块
    for i in 0..4 {
        let offset = DESCRIPTOR_OFFSET + i * 18;
        if offset + 5 >= edid.len() {
            break;
        }

        // 检查描述符类型 (0xFC 为显示器名称)
        if edid[offset] == 0xFC {
            let text = &edid[offset + 5..offset + 18];
            if let Ok(name) = CStr::from_bytes_until_nul(text)
                && name.to_string_lossy().contains("Internal")
            {
                return true;
            }
        }
    }

    false
}

impl XorgMonitor {
    pub(crate) fn all() -> XCapResult<Vec<Self>> {
        let (conn, _) = get_xcb_connection_and_index()?;

        let screen_buf = get_current_screen_buf()?;

        let get_monitors_cookie = conn.send_request(&GetMonitors {
            window: screen_buf.root(),
            get_active: true,
        });

        let get_monitors_reply = conn.wait_for_reply(get_monitors_cookie)?;

        let monitor_info_iterator = get_monitors_reply.monitors();

        let mut impl_monitors = Vec::new();

        for monitor_info in monitor_info_iterator {
            for &output in monitor_info.outputs() {
                impl_monitors.push(Self { output });
            }
        }

        Ok(impl_monitors)
    }

    pub(crate) fn info(&self) -> XCapResult<MonitorInfoBuf> {
        get_monitor_info_buf(self.output)
    }

    pub(crate) fn id(&self) -> u32 {
        self.output.resource_id()
    }

    pub(crate) fn name(&self) -> XCapResult<String> {
        let (conn, _) = get_xcb_connection_and_index()?;
        let request = conn.send_request(&GetOutputInfo {
            output: self.output,
            config_timestamp: CURRENT_TIME,
        });
        let reply = conn.wait_for_reply(request)?;
        Ok(String::from_utf8_lossy(reply.name()).into_owned())
    }

    pub(crate) fn scale() -> f64 {
        get_scale_factor().unwrap_or(1.0)
    }

    pub(crate) fn rotation_frequency(&self) -> XCapResult<(f32, f32)> {
        let modes = get_mode_infos()?;
        Ok(get_rotation_frequency(modes, &self.output).unwrap_or((0.0, 0.0)))
    }

    pub(crate) fn is_builtin(&self) -> XCapResult<bool> {
        let name = self.name()?;
        if name.starts_with("eDP") || name.starts_with("LVDS") {
            return Ok(true);
        }
        Ok(is_builtin_edid(&get_output_edid(self.output)?))
    }
}
