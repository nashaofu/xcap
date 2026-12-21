use std::{env::temp_dir, fs, path::PathBuf, sync::Mutex};

use ashpd::{
    desktop::screenshot::Screenshot,
    zbus::{self, Connection},
};
use image::RgbaImage;
use percent_encoding::percent_decode_str;
use scopeguard::defer;
use url::Url;

use crate::{
    error::{XCapError, XCapResult},
    platform::impl_monitor::ImplMonitor,
};

use super::{global_region, screencopy};

async fn org_gnome_shell_screenshot(
    conn: &Connection,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> XCapResult<RgbaImage> {
    let proxy = zbus::Proxy::new(
        conn,
        "org.gnome.Shell.Screenshot",
        "/org/gnome/Shell/Screenshot",
        "org.gnome.Shell.Screenshot",
    )
    .await
    .map_err(|e| XCapError::new(e.to_string()))?;

    let filename = rand::random::<u32>();

    let dirname = temp_dir().join("screenshot");
    fs::create_dir_all(&dirname)?;

    let mut path = dirname.join(filename.to_string());
    path.set_extension("png");
    defer!({
        let _ = fs::remove_file(&path);
    });

    let filename = path.to_string_lossy().to_string();

    // https://github.com/vinzenz/gnome-shell/blob/master/data/org.gnome.Shell.Screenshot.xml
    proxy
        .call_method("ScreenshotArea", &(x, y, width, height, false, &filename))
        .await
        .map_err(|e| XCapError::new(e.to_string()))?;

    // ScreenshotArea has already cropped in compositor coordinates.
    Ok(image::open(&path)?.into_rgba8())
}

/// https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Screenshot.html
async fn org_freedesktop_portal_screenshot(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> XCapResult<RgbaImage> {
    let layout = portal_layout()?;
    if layout.is_empty() {
        return Err(XCapError::NotSupported);
    }
    // The portal returns a single image without per-output pixel offsets.
    if !can_share_scale(
        layout
            .iter()
            .map(|output| (output.height, output.pixel_height)),
    ) {
        return Err(XCapError::new(
            "Cannot map portal screenshot with mixed output scales",
        ));
    }
    let screenshot_response = Screenshot::request()
        .interactive(false)
        .send()
        .await
        .map_err(|e| XCapError::new(e.to_string()))?
        .response()
        .map_err(|e| XCapError::new(e.to_string()))?;

    let filename = safe_uri_to_path(screenshot_response.uri().as_str())?;
    defer! { let _ = fs::remove_file(&filename); }
    let image = image::open(&filename)?;
    if portal_layout()? != layout {
        return Err(XCapError::new(
            "Desktop layout changed during portal screenshot",
        ));
    }
    let mut bounds = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
    for output in layout {
        let left = i64::from(output.x);
        let top = i64::from(output.y);
        bounds[0] = bounds[0].min(left);
        bounds[1] = bounds[1].min(top);
        bounds[2] = bounds[2].max(left + i64::from(output.width));
        bounds[3] = bounds[3].max(top + i64::from(output.height));
    }
    let [x, y, w, h] = portal_region(
        bounds,
        [image.width(), image.height()],
        [x, y, width, height],
    )?;
    Ok(image.crop_imm(x, y, w, h).into_rgba8())
}

fn portal_layout() -> XCapResult<Vec<screencopy::MonitorInfo>> {
    let mut outputs = screencopy::monitors()?;
    outputs.sort_unstable_by_key(|output| output.id);
    Ok(outputs)
}

fn can_share_scale(heights: impl IntoIterator<Item = (u32, u32)>) -> bool {
    let (mut min_scale, mut max_scale) = (0.0_f64, f64::INFINITY);
    for (logical, physical) in heights {
        let logical = f64::from(logical);
        let physical = f64::from(physical);
        // An integer logical height represents a rounded compositor dimension.
        min_scale = min_scale.max(physical / (logical + 0.5));
        max_scale = max_scale.min(physical / (logical - 0.5));
    }
    min_scale <= max_scale
}

#[test]
fn portal_accepts_uniform_fractional_scale_with_rounded_output_sizes() {
    assert!(can_share_scale([(617, 1080), (823, 1440)]));
    assert!(!can_share_scale([(617, 1080), (960, 1440)]));
}

// Portal screenshots have no per-output metadata. Only crop a desktop canvas
// whose aspect ratio agrees with the logical layout to within pixel rounding.
fn portal_region(
    [left, top, right, bottom]: [i64; 4],
    [pw, ph]: [u32; 2],
    [x, y, w, h]: [i32; 4],
) -> XCapResult<[u32; 4]> {
    let invalid = || XCapError::new("Cannot map desktop coordinates to portal screenshot");
    if right <= left || bottom <= top || w <= 0 || h <= 0 {
        return Err(invalid());
    }
    let (dw, dh) = (right - left, bottom - top);
    let (x, y) = (i64::from(x) - left, i64::from(y) - top);
    let (end_x, end_y) = (x + i64::from(w), y + i64::from(h));
    if x < 0
        || y < 0
        || end_x > dw
        || end_y > dh
        || (i128::from(pw) * i128::from(dh) - i128::from(ph) * i128::from(dw)).abs()
            > i128::from(dw.max(dh))
    {
        return Err(invalid());
    }
    let edge = |v: i64, size: i64, pixels: u32| {
        ((v as f64 / size as f64) * f64::from(pixels)).round() as u32
    };
    let (left, top) = (edge(x, dw, pw), edge(y, dh, ph));
    let (width, height) = (edge(end_x, dw, pw) - left, edge(end_y, dh, ph) - top);
    if width == 0 || height == 0 {
        return Err(invalid());
    }
    Ok([left, top, width, height])
}

#[test]
fn portal_maps_negative_origins_and_scaled_edges() {
    let desktop = [-1920, -100, 1920, 980];
    let image = [5760, 1620];
    assert_eq!(
        portal_region(desktop, image, [-1920, -100, 1920, 1080]).unwrap(),
        [0, 0, 2880, 1620]
    );
    assert_eq!(
        portal_region(desktop, image, [0, 0, 1920, 980]).unwrap(),
        [2880, 150, 2880, 1470]
    );
    assert!(portal_region(desktop, image, [-1921, 0, 1, 1]).is_err());
    assert!(portal_region(desktop, [1920, 1080], [0, 0, 1, 1]).is_err());
}

static DBUS_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn wayland_capture(
    monitor: &ImplMonitor,
    region: Option<[u32; 4]>,
) -> XCapResult<RgbaImage> {
    match screencopy::capture(monitor, region) {
        Ok(image) => return Ok(image),
        Err(error @ XCapError::InvalidCaptureRegion(_)) => return Err(error),
        Err(error) => log::debug!("Wayland screencopy failed: {error}"),
    }

    let _lock = DBUS_LOCK.lock()?;
    // D-Bus backends address a rectangle rather than an output. The layout
    // may change while waiting for the lock or the portal permission dialog.
    let bounds = monitor.current_wayland_bounds()?;
    let [x, y, width, height] = global_region(bounds, region)?;
    let image = pollster::block_on(async {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| XCapError::new(e.to_string()))?;
        match org_gnome_shell_screenshot(&conn, x, y, width, height).await {
            Ok(img) => Ok(img),
            Err(e) => {
                log::debug!("org_gnome_shell_screenshot failed {e}");
                org_freedesktop_portal_screenshot(x, y, width, height).await
            }
        }
    })?;
    if monitor.current_wayland_bounds()? != bounds {
        return Err(XCapError::WaylandError(
            "Monitor layout changed during screenshot".into(),
        ));
    }
    Ok(image)
}
#[test]
fn screnshot_multithreaded() {
    fn make_screenshots() {
        let monitors = crate::monitor::Monitor::all().unwrap();
        for monitor in monitors {
            monitor.capture_image().unwrap();
        }
    }
    // Try making screenshots in paralel. If this times out, then this means that there is a threading issue.
    const PARALELISM: usize = 10;
    let handles: Vec<_> = (0..PARALELISM)
        .map(|_| {
            std::thread::spawn(|| {
                make_screenshots();
            })
        })
        .collect();
    make_screenshots();
    handles
        .into_iter()
        .for_each(|handle| handle.join().unwrap());
}

/// uri 转换为 path
fn safe_uri_to_path(uri: &str) -> XCapResult<PathBuf> {
    let url = Url::parse(uri)?;

    if url.scheme() != "file" || url.host_str().is_some_and(|host| host != "localhost") {
        return Err(XCapError::new("Uri scheme is not file"));
    }

    // 获取已解码的路径
    let decoded_path = percent_decode_str(url.path())
        .decode_utf8_lossy()
        .to_string();

    let path = PathBuf::from(&decoded_path);

    Ok(path)
}
