# XCap

English | [简体中文](README-zh_CN.md)

XCap is a cross-platform screen capture library written in Rust. It supports Linux (X11, Wayland), MacOS, and Windows. XCap supports screenshot and video recording (WIP).

## Features

-   Cross-platform: Supports Linux (X11, Wayland), MacOS, and Windows.
-   Supports multiple screenshot modes: Can take screenshots of the screen and windows.
-   Supports video recording: Supports recording of the screen or window (WIP).

### Implementation Status

| Feature          | Linux(X11) | Linux(Wayland) | MacOS | Windows(>=Windows 8.1) |
| ---------------- | ---------- | -------------- | ----- | ---------------------- |
| Screen Capture   | ✅         | ⛔             | ✅    | ✅                     |
| Window Capture   | ✅         | ⛔             | ✅    | ✅                     |
| Screen Recording | ✅         | ⛔             | ✅    | ✅                     |
| Window Recording | 🛠️         | 🛠️             | 🛠️    | 🛠️                     |

-   ✅: Feature available
-   ⛔: Feature available, but not fully supported in some special scenarios
-   🛠️: To be developed

## Examples

-   Screen Capture

```rust
use fs_extra::dir;
use std::time::Instant;
use xcap::Monitor;

fn normalized(filename: String) -> String {
    filename.replace(['|', '\\', ':', '/'], "")
}

fn main() {
    let start = Instant::now();
    let monitors = Monitor::all().unwrap();

    dir::create_all("target/monitors", true).unwrap();

    for monitor in monitors {
        let image = monitor.capture_image().unwrap();

        image
            .save(format!(
                "target/monitors/monitor-{}.png",
                normalized(monitor.friendly_name().unwrap())
            ))
            .unwrap();
    }

    println!("运行耗时: {:?}", start.elapsed());
}

```

-   Region Capture

```rust
use fs_extra::dir;
use std::time::Instant;
use xcap::Monitor;

fn normalized(filename: String) -> String {
    filename.replace(['|', '\\', ':', '/'], "")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let monitors = Monitor::all()?;
    dir::create_all("target/monitors", true).unwrap();

    let monitor = monitors
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .expect("No primary monitor found");

    let monitor_width = monitor.width()?;
    let monitor_height = monitor.height()?;

    let region_width = 400u32;
    let region_height = 300u32;

    let x = ((monitor_width as i32) - (region_width as i32)) / 2;
    let y = ((monitor_height as i32) - (region_height as i32)) / 2;
    let start = Instant::now();

    let image = monitor.capture_region(x, y, region_width, region_height)?;
    println!(
        "Time to record region of size {}x{}: {:?}",
        image.width(),
        image.height(),
        start.elapsed()
    );

    image
        .save(format!(
            "target/monitors/monitor-{}-region.png",
            normalized(monitor.friendly_name().unwrap())
        ))
        .unwrap();

    Ok(())
}

```

-   Screen Record

```rust
use std::time::Duration;
use xcap::Monitor;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let monitor = Monitor::from_point(100, 100)?;
    let (recorder, frames) = monitor.video_recorder()?;

    for _ in 0..2 {
        recorder.start()?;
        let received = frames.recv_timeout(Duration::from_secs(10));
        recorder.stop()?;
        let frame = received?;
        println!("{} x {}", frame.width, frame.height);
    }
    Ok(())
}
```

-   Screen Record with Options (macOS / Windows)

Recorder constructors return an `xcap::FrameReceiver`. Use that type
in explicit annotations instead of `std::sync::mpsc::Receiver<xcap::Frame>`.
The receiver supports `recv`, `recv_timeout`, `try_recv`, `iter`, and `try_iter`.
On macOS and Windows the queue defaults to one frame, replaces its oldest frame
when full, and clears pending frames on `stop()`. On OHOS the queue holds up
to ten frames, drops incoming frames when full, and clears pending frames on
`stop()`. On OHOS, `start()` can return while the system is waiting for
authorization. If the system cancels or ends the session, the receiver reports
disconnection. Call `start()` again and begin a new receive loop to reuse the
same receiver. On Linux the queue keeps the latest two frames and clears on
`stop()`. On Wayland, `Monitor::video_recorder()` usually opens a sharing dialog.
Select the requested monitor. The portal must report its position and size.

The recording smoke test works on macOS and Windows. It records a region of the
primary display as a three-second silent H.264 MP4 and verifies that capture
restarts after stopping. Run it in a logged-in
desktop session with `ffmpeg` and `libx264` available on `PATH`. On macOS, grant
screen recording permission. On Windows, move a window on the primary display
if capture times out waiting for a desktop update.

```sh
cargo run --example monitor_record_smoke
```

To verify capture continues after the first frame, keep the recorded region
moving and pass `-- --require-live-frames`. That mode requires at least two
captured frames with increasing timestamps and a pixel change in the recorded
region before restart. The example reports the captured and encoded frame counts.

On Windows, add `--features wgc` to use Windows Graphics Capture. The default
output is `target/examples/monitor_record_smoke.mp4`. Pass a new path after
`--` to choose a different file. On macOS, the output filesystem must support hard links
so the example can publish the completed MP4 atomically.

`VideoRecorderOptions` caps the frame rate, records a sub-rectangle in monitor
units, and controls the cursor and own-window exclusion. Every `Frame` carries a
`timestamp` measured from when the recorder was created. `OutputSize::Logical`
asks ScreenCaptureKit to deliver frames at the region's point size instead of
its Retina pixel size; DXGI ignores it, so keep a CPU downscale as a fallback.

Explicit caps range from 1 to 360 fps, and a zero cap is clamped to 1 fps.
Use `monitor.video_recorder_with_native_fps(options)` to request the backend's
own capture cadence. To measure delivered frames on a high-refresh display,
run `cargo run --example monitor_record_options -- --native-fps --seconds 10`
while the capture region has continuous motion.

```rust
use std::time::{Duration, Instant};
use xcap::{CaptureRegion, Monitor, OutputSize, VideoRecorderOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let monitor = Monitor::from_point(100, 100)?;

    let options = VideoRecorderOptions::default()
        .fps(15)
        .region(CaptureRegion {
            x: 100,
            y: 100,
            width: 640,
            height: 400,
        })
        .captures_cursor(false)
        .excludes_own_windows(true)
        .output_size(OutputSize::Logical);

    let (recorder, frames) = monitor.video_recorder_with_options(options)?;

    recorder.start()?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(3) {
        let frame = frames.recv_timeout(Duration::from_secs(1))?;
        println!(
            "{}x{} at {:?}",
            frame.width, frame.height, frame.timestamp
        );
    }
    recorder.stop()?;

    Ok(())
}
```

`captures_cursor` and `excludes_own_windows` only take effect on macOS.
`CaptureRegion` uses monitor units (points on macOS, physical pixels on
Windows); frame dimensions are always physical pixels.

-   Window Capture

Add XCap to your application with `cargo add xcap`. To try changes from a local
XCap checkout, use a path dependency such as `xcap = { path = "../xcap" }` in
`Cargo.toml`.

Use `Window::all()` to enumerate windows and `capture_image()` to capture each
target. Handle `NotSupported` for individual windows so a window that cannot be
captured does not interrupt the rest. See [GNOME Wayland integration](#gnome-wayland-integration)
for the optional extension and its capture limitations.

```rust
use xcap::{Window, XCapError};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for (index, window) in Window::all()?.into_iter().enumerate() {
        println!("{index}: {}", window.title().unwrap_or_default());

        match window.capture_image() {
            Ok(image) => image.save(format!("window-{index}.png"))?,
            Err(XCapError::NotSupported) => {
                eprintln!("Window {index}: capture is unavailable");
            }
            Err(error) => eprintln!("Window {index}: {error}"),
        }
    }
    Ok(())
}
```

Run the [examples](./examples) from a graphical session with capture permission.
Use `bash scripts/run-examples.sh` on macOS or Linux. On Windows, run these
commands in PowerShell to test the default DXGI backend and WGC respectively.

```powershell
.\scripts\run-examples.ps1
.\scripts\run-examples.ps1 --features wgc
```

Each run stores logs, screenshots and recordings in a new directory under
`target/examples/`. The runner continues after failures and exits with a
nonzero status if any example fails. Both scripts skip unsupported platforms
and the two interactive GPU reset tests. To run the latter manually on Windows,
follow the instructions in [wgc_device_lost](examples/wgc_device_lost.rs)
and [wgc_device_lost_record](examples/wgc_device_lost_record.rs).

The recording examples can also be run individually:

```sh
# Region + frame-rate cap, saves target/examples/monitor_record_region.png
cargo run --example monitor_record_region

# Every option from the command line
cargo run --example monitor_record_options -- --fps 10 --width 800 --height 600
cargo run --example monitor_record_options -- --help
```

## HDR capture

Use `Monitor::capture_image_hdr()` for HDR monitor screenshots on Apple Silicon Macs running macOS 15 or later and on Windows. Windows uses DXGI for HDR screenshots even with the `wgc` feature enabled. `Monitor::capture_image_hdr_with_preview()` returns the HDR image, an RGBA preview, BGRA bytes, and a highlight flag on both platforms. Windows uses DXGI for this method, including with the `wgc` feature.

To request HDR recording, set `VideoRecorderOptions::default().dynamic_range(DynamicRange::Hdr)`. On Windows, use the default DXGI backend. WGC records in SDR. Check `frame.hdr` on each frame. HDR frames carry their pixels there and have an empty `frame.raw`. SDR frames carry RGBA bytes in `frame.raw`.

**Source compatibility.** Complete struct literals for `VideoRecorderOptions` and `Frame` now require `dynamic_range` and `hdr`, respectively. Use the options builder and `Frame::new` or `Frame::new_at` for SDR frames, or add the new fields to existing literals. Use `..` in destructuring patterns when you only need selected fields.

### Linux capture

- **Window enumeration and screenshots.** X11 also handles XWayland windows. Direct X11 window capture requires a viewable window and may return incomplete pixels for obscured regions. Native Wayland support depends on the compositor's window-list and capture protocols. Window properties are snapshots, and unavailable properties return `XCapError::NotSupported`. See the [COSMIC patch](patches/README.md) for native client PIDs and stacking order, or the desktop integrations below.
- **Monitor screenshots.** Pass monitor-relative coordinates to `capture_region` in the units returned by `Monitor::width()` and `height()`. Scaling can change the returned pixel dimensions. X11 screenshots do not require user selection. The Wayland screenshot portal fallback requires a readable Wayland output layout with uniform scaling and can show a permission prompt. If the desktop layout changes during capture, enumerate again and retry.
- **Recording.** X11 records the selected monitor directly. KDE Wayland uses KWin, and GNOME Wayland uses Mutter. COSMIC Wayland records the selected monitor directly when the compositor exposes native output capture on a dedicated Wayland connection. Native COSMIC recording uses shared-memory buffers at up to 30 fps. When using the portal, creating a recorder requests sharing. Restarting the same recorder reuses the portal session and opens a new PipeWire stream. Creating another recorder requests a new portal session. A portal restart timeout can leave the request pending, and `stop()` can cancel it. Dropping the receiver ends the session. After an X11 or native COSMIC capture error, restore the display and call `start()` to reuse the receiver.

`Monitor::video_recorder()` automatically requests persistent Wayland authorization
when using a supported portal. After you select and share a display, XCap stores the
restore token per executable path and monitor name under
`$XDG_STATE_HOME/xcap/screencast` (default `~/.local/state/xcap/screencast`).
A successful restore skips the picker on later launches. The portal may prompt
again if it cannot restore authorization or state storage is unavailable.

To verify stop and restart in a graphical session, run `cargo test --lib linux_recording_smoke -- --ignored`. If a portal picker opens, select the first enumerated monitor.

### GNOME Wayland recording

XCap uses Mutter's private ScreenCast D-Bus API to record the selected native
Wayland output without a picker. The host application needs access to
`org.gnome.Mutter.ScreenCast` on the session bus. If the API or the selected output
is unavailable, creating the recorder returns an error.

### KDE Plasma 6 Wayland integration

Monitor recording uses KWin's native screencast protocol without a screen picker.
The host application must declare
`X-KDE-Wayland-Interfaces=zkde_screencast_unstable_v1` in its desktop entry,
with `Exec` pointing to the executable that calls XCap. KWin must grant that
interface to the application. If it is unavailable, `Monitor::video_recorder()`
returns an error. The recording path does not invoke the ScreenCast Portal.

**Run the recording example.** In a logged-in KDE Wayland session, run this from the repository root:

```sh
./scripts/kwin-monitor-record.sh
```

The script uses Python 3 to find the executable reported by Cargo, including with a custom Cargo target. It runs the example and removes its temporary KWin desktop entry on exit.

When distributing an app, add the same interface to the
app's installed desktop entry. Keep any existing interface declarations and append
`zkde_screencast_unstable_v1` to that list.

The optional KWin bridge provides window enumeration and screenshots when native
Wayland support is incomplete. The installer is available in the XCap repository
and GitHub release source archives. The crates.io package provides the client library. From the root of the source tree, run:

```sh
./kwin-bridge/install.sh
```

While the bridge runs, applications on the session D-Bus can request window metadata and screenshots. Run `./kwin-bridge/disable.sh` to stop it and disable autostart, or `./kwin-bridge/uninstall.sh` to also remove its files and screenshot permission. [Bridge protocol](kwin-bridge/README.md)

### GNOME Wayland integration

On GNOME Shell 50, the optional `xcap@nashaofu` extension provides native window enumeration and screenshots. Build the ZIP from the repository root and install it in the target user's graphical session:

```sh
gnome-extensions pack --out-dir . gnome-extension
gnome-extensions install xcap@nashaofu.shell-extension.zip
gnome-extensions enable xcap@nashaofu
```

If GNOME Shell does not recognize the extension after installation, sign out and back in. To enable screenshots, run `gnome-extensions prefs xcap@nashaofu` and turn on **Allow window capture**. This allows apps on the session D-Bus to capture windows by ID.

The enumeration extension provides logical frame geometry and stacking order.
XCap matches the frame to the monitor with the largest positive overlap.
When the extension is inactive or absent and neither list protocol is available,
XCap falls back to XWayland.

For GNOME window screenshots, open the preferences for the same extension and
turn on **Allow window capture**. It is off by default.

```sh
gnome-extensions prefs xcap@nashaofu
cargo run --example window_capture
```

Turning on capture allows applications on the session D-Bus to capture window
images by ID. `Window::capture_image()` captures the specified window without a
picker or a focus change. Minimized or closed windows may be unavailable.

Disable the older `xcap-windows@nashaofu` and `xcap-window-capture@nashaofu`
extensions if installed. For upgrades, add `--force` to
`gnome-extensions install`.

## Linux System Requirements

On Linux, the following dependencies need to be installed to compile properly.

Debian/Ubuntu:

```sh
apt-get install pkg-config libclang-dev libxcb1-dev libxrandr-dev libdbus-1-dev libpipewire-0.3-dev libwayland-dev
```

Alpine:

```sh
apk add pkgconf llvm19-dev clang19-dev libxcb-dev libxrandr-dev dbus-dev pipewire-dev wayland-dev
```

ArchLinux:

```sh
pacman -S base-devel clang libxcb libxrandr dbus libpipewire
```

## License

This project is licensed under the Apache License. See the [LICENSE](./LICENSE) file for details.
