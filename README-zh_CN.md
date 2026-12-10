# XCap

[English](README.md) | 简体中文

XCap 是一个使用 Rust 编写的跨平台的屏幕捕获库，它支持 Linux(X11,Wayland)、MacOS 与 Windows。XCap 支持截图与视频录制（实现中）。

## 功能

-   跨平台: 支持 Linux(X11,Wayland)、MacOS 与 Windows。
-   支持多种截图模式: 可以对屏幕与窗口进行截图。
-   支持视频录制：支持对屏幕或窗口进行录制（实现中）。

### 实现状态

| 功能     | Linux(X11) | Linux(Wayland) | MacOS | Windows(>=Windows 8.1) |
| -------- | ---------- | -------------- | ----- | ---------------------- |
| 屏幕截图 | ✅         | ⛔             | ✅    | ✅                     |
| 窗口截图 | ✅         | ⛔             | ✅    | ✅                     |
| 屏幕录制 | ✅         | ⛔             | ✅    | ✅                     |
| 窗口录制 | 🛠️         | 🛠️             | 🛠️    | 🛠️                     |

-   ✅: 功能可用
-   ⛔: 功能可用，但在一些特殊场景下未完全支持
-   🛠️: 待开发

## 例子

-   屏幕截图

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

- 屏幕区域截图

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

-   屏幕录制

```rust
use std::{thread, time::Duration};
use xcap::Monitor;

fn main() {
    let monitor = Monitor::from_point(100, 100).unwrap();

    let (video_recorder, sx) = monitor.video_recorder().unwrap();

    thread::spawn(move || loop {
        match sx.recv() {
            Ok(frame) => {
                println!("frame: {:?}", frame.width);
            }
            _ => continue,
        }
    });

    println!("start");
    video_recorder.start().unwrap();
    thread::sleep(Duration::from_secs(2));
    println!("stop");
    video_recorder.stop().unwrap();
    thread::sleep(Duration::from_secs(2));
    println!("start");
    video_recorder.start().unwrap();
    thread::sleep(Duration::from_secs(2));
    println!("stop");
    video_recorder.stop().unwrap();
}

```

-   带选项的屏幕录制（macOS / Windows）

`VideoRecorderOptions` 可以限制帧率、只录制显示器中的一块区域，并控制光标与
自身窗口的排除。每个 `Frame` 都带有 `timestamp`，表示从录制器创建起经过的时间。
`OutputSize::Logical` 让 ScreenCaptureKit 直接输出选区的点尺寸而非 Retina 物理
像素尺寸；DXGI 会忽略该选项，因此调用方仍需保留 CPU 降采样兜底。

显式帧率上限为 1 到 360 fps，传入 0 时按 1 fps 处理。使用
`monitor.video_recorder_with_native_fps(options)` 让后端决定采集节奏。
测试高刷显示器时，可让录制区域持续播放动态内容，再运行
`cargo run --example monitor_record_options -- --native-fps --seconds 10`
查看实际接收帧率。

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

`captures_cursor` 与 `excludes_own_windows` 仅在 macOS 上生效。
`CaptureRegion` 使用显示器单位（macOS 上是点，Windows 上是物理像素），
而帧尺寸始终是物理像素。

-   窗口截图

```rust
use fs_extra::dir;
use std::time::Instant;
use xcap::Window;

fn normalized(filename: &str) -> String {
    filename.replace(['|', '\\', ':', '/'], "")
}

fn main() {
    let start = Instant::now();
    let windows = Window::all().unwrap();

    dir::create_all("target/windows", true).unwrap();

    let mut i = 0;
    for window in windows {
        // 最小化的窗口不能截屏
        if window.is_minimized().unwrap() {
            continue;
        }

        println!(
            "Window: {:?} {:?} {:?}",
            window.title().unwrap(),
            (
                window.x().unwrap(),
                window.y().unwrap(),
                window.width().unwrap(),
                window.height().unwrap()
            ),
            (
                window.is_minimized().unwrap(),
                window.is_maximized().unwrap()
            )
        );

        let image = window.capture_image().unwrap();
        image
            .save(format!(
                "target/windows/window-{}-{}.png",
                i,
                normalized(&window.title().unwrap())
            ))
            .unwrap();

        i += 1;
    }

    println!("运行耗时: {:?}", start.elapsed());
}

```

更多例子可以在 [examples](./examples) 目录中找到。录制示例可以这样运行：

```sh
# 区域录制 + 帧率上限，首帧保存到 target/examples/monitor_record_region.png
cargo run --example monitor_record_region

# 通过命令行配置全部选项
cargo run --example monitor_record_options -- --fps 10 --width 800 --height 600
cargo run --example monitor_record_options -- --help
```

## HDR 采集

在运行 macOS 15 或更高版本的 Apple Silicon Mac 上，以及在 Windows 上，可用 `Monitor::capture_image_hdr()` 截取显示器 HDR 图像。Windows 即使启用了 `wgc`，HDR 截图也走 DXGI。两端都提供 `Monitor::capture_image_hdr_with_preview()`，返回 HDR 图像、RGBA 预览、BGRA 字节和高光标记。Windows 使用 DXGI，包括启用 `wgc` 时。

录屏可通过 `VideoRecorderOptions::default().dynamic_range(DynamicRange::Hdr)` 请求 HDR。Windows 的 HDR 录屏使用默认的 DXGI 后端，WGC 录制 SDR。请逐帧检查 `frame.hdr`。HDR 帧的像素在该字段中，`frame.raw` 为空。SDR 帧的 RGBA 字节在 `frame.raw` 中。

**源码兼容性**。完整构造 `VideoRecorderOptions` 和 `Frame` 的结构体字面量时，需要分别补上 `dynamic_range` 和 `hdr`。也可以使用选项的构建方法，以及 `Frame::new` 或 `Frame::new_at` 构造 SDR 帧。只需读取部分字段时，解构模式可用 `..` 省略其余字段。

## Linux 系统要求

在 Linux 上，需要安装下面这些依赖才能正常编译。

Debian/Ubuntu:

```sh
apt-get install pkg-config libclang-dev libxcb1-dev libxrandr-dev libdbus-1-dev libpipewire-0.3-dev libwayland-dev libegl-dev
```

Alpine:

```sh
apk add pkgconf llvm19-dev clang19-dev libxcb-dev libxrandr-dev dbus-dev pipewire-dev wayland-dev mesa-dev
```

ArchLinux:

```sh
pacman -S base-devel clang libxcb libxrandr dbus libpipewire
```

## License

本项目采用 Apache 许可证。详情请查看 [LICENSE](./LICENSE) 文件。
