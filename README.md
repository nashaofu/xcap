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
`stop()`. Wayland recording requires the user to select the requested monitor
in the Portal and requires the Portal to report its position and size.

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

On Wayland, window enumeration prefers `ext_foreign_toplevel_list_v1` when the
compositor advertises the standard window capture protocols and shared memory.
Otherwise, XCap tries `zwlr_foreign_toplevel_manager_v1` first. Both provide the window title
and application ID. The wlr protocol and the COSMIC extension
(`zcosmic_toplevel_info_v1` version 2 or later) also report activation,
minimization, maximization and output membership. XCap resolves the current
monitor when the compositor reports exactly one output and its monitor metadata
is available. On COSMIC, window geometry uses logical units. Global position
requires a single output and its logical origin. For a window spanning
multiple outputs, XCap reports its size when all outputs report the same
positive dimensions. Native Wayland window properties are snapshots.
The optional [COSMIC compositor patch](patches/README.md) adds
`zcosmic_toplevel_metadata_manager_v1` for native Wayland client PIDs and per-output
window stacking order. XCap reports a stacking index for visible top-level
windows in the active workspace of a single output. Higher values are closer
to the front on that output.
Unavailable properties return `XCapError::NotSupported`.
When neither list protocol is available, see
[GNOME Wayland integration](#gnome-wayland-integration) for native GNOME window enumeration.
XWayland windows still use X11 when available.

Native Wayland window capture uses the foreign toplevel capture source and
image copy capture protocols with shared-memory buffers. This path requires a
window enumerated through `ext_foreign_toplevel_list_v1` and a compositor that
exposes both capture protocols. The image uses the capture buffer's pixel
dimensions. A window may become unavailable after enumeration.

On Wayland, X11 window-to-monitor lookup matches XRandR and native Wayland outputs
by name when native outputs are available. Reporting a primary monitor also
requires a matching XRandR output. If primary information is unavailable,
`Monitor::is_primary()` returns `XCapError::NotSupported`.

### Linux capture behavior

Pass monitor-relative coordinates to `capture_region` in the same units as
`Monitor::width()` and `height()`. On scaled displays, the image can contain
more pixels. The Wayland screenshot portal fallback assumes a uniformly scaled
desktop canvas and rejects incompatible aspect ratios.

Wayland screenshots follow the selected output after a layout change.
If it disconnects or moves during a desktop screenshot, enumerate the monitors
again and retry. A compositor may not report which monitor is primary.

At X11 scales below 100%, each requested region includes every physical pixel
it touches. Adjacent regions can share a pixel. For Wayland recording, each
decoded RGBA frame and each temporary copy of a wrapped PipeWire buffer is
limited to 160 MiB. This accommodates 8192 × 4320 video. The limit applies
per allocation, so queued frames can use more memory in total.

X11 capture errors disconnect the current receive loop. After restoring the
display, call `start()` again to reuse the receiver. Dropping the receiver
ends the Wayland recording session.

Restarting a Wayland recorder creates a new PipeWire stream within the same
portal session. A restart waits for the stream to become ready and for
activation to succeed. A timeout leaves the request pending and `stop()` can
cancel it. Empty video buffers produce opaque black frames. Corrupted buffers
are discarded. An unsupported format or three consecutive invalid buffers end
the session. Create a new recorder to recover.

Run `cargo test --lib linux_recording_smoke -- --ignored` in a graphical
session to verify stop and restart. On Wayland select the first enumerated
monitor in the portal.

### GNOME Wayland integration

The optional `xcap@nashaofu` extension lets `Window::all()` enumerate
native GNOME Wayland windows when the compositor does not expose a supported
window-list protocol. The extension runs in GNOME Shell and provides window
metadata and optional screenshots over the session D-Bus. Once the user
installs and enables the extension, applications that depend on XCap can
enumerate native windows through the existing API without extra setup.
Window screenshots also require enabling **Allow window capture**. The extension
source is in `gnome-extension/`.

If your application needs native window enumeration on GNOME Shell 50, package
the extension from the XCap repository root and distribute the ZIP to users:

```sh
gnome-extensions pack --out-dir . gnome-extension
```

On the target machine, install the ZIP and enable the extension once in the
user's graphical session:

```sh
gnome-extensions install xcap@nashaofu.shell-extension.zip
gnome-extensions enable xcap@nashaofu
gnome-extensions info xcap@nashaofu
```

Check for `State: ACTIVE` with the desktop unlocked. If GNOME Shell does not
recognize the extension after installation, sign out and back in before
enabling it. To verify enumeration from a checkout, run `cargo run --example window`.

The enumeration extension provides logical frame geometry and stacking order.
XCap matches the frame to the monitor with the largest positive overlap.
When the extension is inactive or absent and neither list protocol is available,
XCap falls back to XWayland.

For GNOME window screenshots, open the preferences for the same extension and
turn on **Allow window capture**. It is off by default.

```sh
gnome-extensions prefs xcap@nashaofu
```

Turning on capture allows applications on the session D-Bus to capture window
images by ID. `Window::capture_image()` captures the specified window without a
picker or a focus change. Minimized or closed windows may be unavailable. Run
`cargo run --example window_capture` to verify capture from a checkout.

If you have an older installation, disable `xcap-windows@nashaofu` and
`xcap-window-capture@nashaofu` if present before enabling `xcap@nashaofu`.
When upgrading `xcap@nashaofu`, pass `--force` to `gnome-extensions install`.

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
