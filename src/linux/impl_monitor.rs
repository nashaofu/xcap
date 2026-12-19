use std::ffi::CStr;

use image::RgbaImage;
use xcb::{
    Xid,
    randr::{
        GetCrtcInfo, GetMonitors, GetOutputInfo, GetOutputProperty, GetScreenResources, Mode,
        ModeFlag, ModeInfo, Output, Rotation,
    },
    x::{ATOM_ANY, ATOM_RESOURCE_MANAGER, ATOM_STRING, CURRENT_TIME, GetProperty},
};

use crate::{
    FrameReceiver,
    error::{XCapError, XCapResult},
};

use super::{
    capture::{capture_monitor, capture_region},
    impl_video_recorder::ImplVideoRecorder,
    utils::{
        get_atom, get_current_screen_buf, get_monitor_info_buf, get_xcb_connection_and_index,
        wayland_detect,
    },
    wayland_screencopy,
};

#[derive(Debug, Clone)]
pub(crate) struct ImplMonitor {
    output: Option<Output>,
    pub(super) use_wayland: bool,
    pub(super) wayland: Option<wayland_screencopy::MonitorInfo>,
}

// Use the same global edge for adjacent monitors, including negative origins.
pub(super) fn logical_axis(origin: i16, pixels: u16, scale: f64) -> (i32, u32) {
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

impl ImplMonitor {
    fn new(output: Output, use_wayland: bool) -> ImplMonitor {
        ImplMonitor {
            output: Some(output),
            use_wayland,
            wayland: None,
        }
    }

    pub(super) fn xorg_output(&self) -> XCapResult<Output> {
        self.output
            .ok_or_else(|| XCapError::new("Monitor has no XRandR output"))
    }

    pub fn all() -> XCapResult<Vec<ImplMonitor>> {
        let use_wayland = wayland_detect();
        if use_wayland && let Ok(monitors) = wayland_screencopy::monitors() {
            return Ok(monitors
                .into_iter()
                .map(|info| Self {
                    output: None,
                    use_wayland: true,
                    wayland: Some(info),
                })
                .collect());
        }
        Self::randr_monitors(use_wayland)
    }

    pub(super) fn xorg_monitors() -> XCapResult<Vec<Self>> {
        Self::randr_monitors(wayland_detect())
    }

    fn randr_monitors(use_wayland: bool) -> XCapResult<Vec<Self>> {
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
                impl_monitors.push(ImplMonitor::new(output, use_wayland));
            }
        }

        Ok(impl_monitors)
    }

    pub(super) fn into_session_monitor(self) -> XCapResult<Self> {
        if !self.use_wayland {
            return Ok(self);
        }
        let Ok(monitors) = wayland_screencopy::monitors() else {
            return Ok(self);
        };
        let name = self.name()?;
        let info = monitors
            .into_iter()
            .find(|info| !name.is_empty() && info.name == name)
            .ok_or_else(|| {
                XCapError::new(format!(
                    "Cannot match XRandR output {name} to a Wayland monitor"
                ))
            })?;
        Ok(Self {
            output: None,
            use_wayland: true,
            wayland: Some(info),
        })
    }

    pub fn from_point(x: i32, y: i32) -> XCapResult<ImplMonitor> {
        for monitor in Self::all()? {
            let left = i64::from(monitor.x()?);
            let top = i64::from(monitor.y()?);
            if (left..left + i64::from(monitor.width()?)).contains(&i64::from(x))
                && (top..top + i64::from(monitor.height()?)).contains(&i64::from(y))
            {
                return Ok(monitor);
            }
        }
        Err(XCapError::new("Not found monitor"))
    }
}

impl ImplMonitor {
    pub fn id(&self) -> XCapResult<u32> {
        if let Some(info) = &self.wayland {
            return Ok(info.id);
        }
        Ok(self.xorg_output()?.resource_id())
    }

    pub fn name(&self) -> XCapResult<String> {
        if let Some(info) = &self.wayland {
            return Ok(info.name.clone());
        }
        let (conn, _) = get_xcb_connection_and_index()?;
        let get_output_info_cookie = conn.send_request(&GetOutputInfo {
            output: self.xorg_output()?,
            config_timestamp: CURRENT_TIME,
        });
        let get_output_info_reply = conn.wait_for_reply(get_output_info_cookie)?;

        let name = String::from_utf8_lossy(get_output_info_reply.name()).into_owned();
        Ok(name)
    }

    pub fn friendly_name(&self) -> XCapResult<String> {
        self.name()
    }

    pub fn x(&self) -> XCapResult<i32> {
        if let Some(info) = &self.wayland {
            return Ok(info.x);
        }
        let info = get_monitor_info_buf(self.xorg_output()?)?;
        Ok(logical_axis(info.x(), info.width(), self.randr_scale()).0)
    }

    pub fn y(&self) -> XCapResult<i32> {
        if let Some(info) = &self.wayland {
            return Ok(info.y);
        }
        let info = get_monitor_info_buf(self.xorg_output()?)?;
        Ok(logical_axis(info.y(), info.height(), self.randr_scale()).0)
    }

    pub fn width(&self) -> XCapResult<u32> {
        if let Some(info) = &self.wayland {
            return Ok(info.width);
        }
        let info = get_monitor_info_buf(self.xorg_output()?)?;
        Ok(logical_axis(info.x(), info.width(), self.randr_scale()).1)
    }

    pub fn height(&self) -> XCapResult<u32> {
        if let Some(info) = &self.wayland {
            return Ok(info.height);
        }
        let info = get_monitor_info_buf(self.xorg_output()?)?;
        Ok(logical_axis(info.y(), info.height(), self.randr_scale()).1)
    }

    pub fn rotation(&self) -> XCapResult<f32> {
        if let Some(info) = &self.wayland {
            return Ok(info.rotation);
        }
        let mode_infos = get_mode_infos()?;
        let (rotation, _) =
            get_rotation_frequency(mode_infos, &self.xorg_output()?).unwrap_or((0.0, 0.0));

        Ok(rotation)
    }

    pub fn scale_factor(&self) -> XCapResult<f32> {
        if let Some(info) = &self.wayland {
            return Ok(info.scale);
        }
        Ok(self.randr_scale() as f32)
    }

    pub(super) fn randr_scale(&self) -> f64 {
        if self.use_wayland {
            1.0
        } else {
            get_scale_factor().unwrap_or(1.0)
        }
    }

    pub fn frequency(&self) -> XCapResult<f32> {
        if let Some(info) = &self.wayland {
            return Ok(info.frequency);
        }
        let mode_infos = get_mode_infos()?;
        let (_, frequency) =
            get_rotation_frequency(mode_infos, &self.xorg_output()?).unwrap_or((0.0, 0.0));
        Ok(frequency)
    }

    pub fn is_primary(&self) -> XCapResult<bool> {
        if let Some(info) = &self.wayland {
            let monitors = Self::randr_monitors(true).map_err(|_| XCapError::NotSupported)?;
            for monitor in monitors {
                if !info.name.is_empty() && monitor.name()? == info.name {
                    return Ok(get_monitor_info_buf(monitor.xorg_output()?)?.primary());
                }
            }
            return Err(XCapError::NotSupported);
        }
        let primary = get_monitor_info_buf(self.xorg_output()?)?.primary();

        Ok(primary)
    }

    pub fn is_builtin(&self) -> XCapResult<bool> {
        let name = self.name()?;

        if name.starts_with("eDP") || name.starts_with("LVDS") {
            return Ok(true);
        }

        if self.wayland.is_some() {
            return Ok(false);
        }
        let edid = get_output_edid(self.xorg_output()?)?;

        Ok(is_builtin_edid(&edid))
    }

    // Wayland handles retain their output identity, not a permanent desktop
    // rectangle. Never substitute an XRandR output for a lost native output.
    pub(super) fn current_wayland_bounds(&self) -> XCapResult<[i32; 4]> {
        if let Some(target) = &self.wayland {
            return target.bounds_in(&wayland_screencopy::monitors()?);
        }
        let info = get_monitor_info_buf(self.xorg_output()?)?;
        Ok([
            info.x().into(),
            info.y().into(),
            info.width().into(),
            info.height().into(),
        ])
    }

    pub fn capture_image(&self) -> XCapResult<RgbaImage> {
        capture_monitor(self)
    }

    pub fn capture_region(&self, x: u32, y: u32, width: u32, height: u32) -> XCapResult<RgbaImage> {
        capture_region(self, x, y, width, height)
    }

    pub fn video_recorder(&self) -> XCapResult<(ImplVideoRecorder, FrameReceiver)> {
        ImplVideoRecorder::new(self.clone())
    }
}
