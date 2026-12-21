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

在应用项目中运行 `cargo add xcap` 添加依赖。如果要试用本地 XCap 源码中的改动，
可以在 `Cargo.toml` 中使用路径依赖，例如 `xcap = { path = "../xcap" }`。

用 `Window::all()` 枚举窗口，再调用每个目标窗口的 `capture_image()`。
遇到单个窗口返回 `NotSupported` 时可继续处理其他窗口。GNOME 扩展的安装方式和截图限制
见 [GNOME Wayland 接入](#gnome-wayland-接入)。

```rust
use xcap::{Window, XCapError};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for (index, window) in Window::all()?.into_iter().enumerate() {
        println!("{index}: {}", window.title().unwrap_or_default());

        match window.capture_image() {
            Ok(image) => image.save(format!("window-{index}.png"))?,
            Err(XCapError::NotSupported) => {
                eprintln!("窗口 {index} 无法截图");
            }
            Err(error) => eprintln!("窗口 {index} 截图失败：{error}"),
        }
    }
    Ok(())
}
```

更多例子见 [examples](./examples)。在 Linux 和 macOS 上运行
`bash scripts/run-examples.sh`，Windows 上运行 `.\scripts\run-examples.ps1`。
两个脚本都会跳过当前平台不支持的示例。需要手动重启显卡驱动的两个 WGC 测试
请在 Windows 上按 [窗口截图](examples/wgc_device_lost.rs) 和
[屏幕录制](examples/wgc_device_lost_record.rs) 中的说明单独运行。

录制示例可以这样运行：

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

### Linux 采集行为

- **窗口枚举和截图**。X11 也处理 XWayland 窗口。原生 Wayland 支持取决于合成器提供的窗口列表和截图协议。窗口属性是枚举时的快照，不可用的属性返回 `XCapError::NotSupported`。原生客户端 PID 和窗口层叠顺序见 [COSMIC 补丁](patches/README.md)，桌面环境接入方式见下文。
- **显示器截图**。`capture_region` 的坐标相对于显示器，单位与 `Monitor::width()` 和 `height()` 一致。缩放可能改变返回图像的像素尺寸。Wayland 原生截图协议不可用时，XCap 在 GNOME 上从 Mutter 取一帧，在 KDE 上从 KWin 取一帧。其他 Wayland 桌面缺少原生采集接口时使用 ScreenCast Portal，可能需要手动共享指定显示器。截图期间显示器断开或移动时，请重新枚举后重试。
- **录屏**。KDE Wayland 使用 KWin，GNOME Wayland 使用 Mutter，均可直接录制指定显示器。COSMIC Wayland 在独立 Wayland 连接可使用原生采集协议时，也可直接录制指定显示器，最高 30 fps。通过 Portal 录屏时，创建录屏器会请求共享，重启同一个录屏器会复用会话并创建新的 PipeWire 流。重启超时后请求可能仍在处理，可调用 `stop()` 取消。丢弃接收端会结束 Wayland 录屏。X11 或 COSMIC 原生采集出错后，恢复显示器并调用 `start()` 即可复用接收端。

在图形会话中运行 `cargo test --lib linux_recording_smoke -- --ignored` 可验证停止和重启。如果 Portal 弹出共享界面，请选择枚举到的第一台显示器。

### GNOME Wayland 录屏

XCap 通过 Mutter 的私有 ScreenCast D-Bus 接口录制指定的原生 Wayland 输出，无需弹出选屏窗口。
宿主应用需要能访问会话总线上的 `org.gnome.Mutter.ScreenCast`。接口或指定输出不可用时，创建录屏器会返回错误。

### KDE Plasma 6 Wayland 接入

显示器录屏可直接使用 KWin，无需弹出选屏。宿主应用需要在其桌面条目中声明
`X-KDE-Wayland-Interfaces=zkde_screencast_unstable_v1`，并让 `Exec` 指向调用
XCap 的可执行文件。KWin 未授予接口时，`Monitor::video_recorder()` 会返回错误。

**运行录屏示例。** 在已登录的 KDE Wayland 会话中，从仓库根目录运行：

```sh
./scripts/kwin-monitor-record.sh
```

脚本使用 Python 3 从 Cargo 的输出定位可执行文件，支持自定义 Cargo target。退出时会移除临时 KWin 桌面条目。

发布宿主应用时，把此接口声明加入应用随包安装的桌面条目。如果已有接口列表，
在列表中追加 `zkde_screencast_unstable_v1`。

原生 Wayland 窗口枚举或截图支持不足时，可安装 KWin 桥接服务。安装脚本随 XCap
仓库和 GitHub Release 源码归档分发。crates.io 包提供客户端库。
请在源码根目录运行以下命令。

```sh
./kwin-bridge/install.sh
```

桥接服务运行时，会话 D-Bus 上的应用可以请求窗口信息和截图。运行 `./kwin-bridge/disable.sh` 可停止服务并取消自启动，运行 `./kwin-bridge/uninstall.sh` 还会移除已安装文件和截图权限。[桥接协议](kwin-bridge/README.md)

### GNOME Wayland 接入

在 GNOME Shell 50 上，可安装 `xcap@nashaofu` 扩展来枚举和截取原生窗口。先在仓库根目录打包，再到目标用户的图形会话中安装并启用：

```sh
gnome-extensions pack --out-dir . gnome-extension
gnome-extensions install xcap@nashaofu.shell-extension.zip
gnome-extensions enable xcap@nashaofu
```

如果安装后 GNOME Shell 未识别扩展，请注销并重新登录。窗口截图需要运行 `gnome-extensions prefs xcap@nashaofu` 并开启 **Allow window capture**。开启后，会话 D-Bus 上的应用可以按窗口 ID 截图。

枚举扩展提供窗口的逻辑坐标、尺寸和层叠顺序。XCap 以窗口边框和各显示器的逻辑重叠面积
判断所在显示器。两种列表协议都不可用且枚举扩展未安装或未运行时，XCap 回退到 XWayland。

在 GNOME 下截取窗口时，打开同一个扩展的设置，开启 **Allow window capture**。
截图开关默认关闭。开启后，会话 D-Bus 上的应用可以按窗口 ID 截图。
`Window::capture_image()` 直接截取指定窗口，无需选窗或切换焦点。已最小化或关闭的窗口可能无法截图。
可以按下面的顺序打开设置并运行截图示例：

```sh
gnome-extensions prefs xcap@nashaofu
cargo run --example window_capture
```

如果安装过旧版，请停用 `xcap-windows@nashaofu` 和
`xcap-window-capture@nashaofu`。升级时给 `gnome-extensions install` 加上
`--force`。

## Linux 系统要求

在 Linux 上，需要安装下面这些依赖才能正常编译。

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

本项目采用 Apache 许可证。详情请查看 [LICENSE](./LICENSE) 文件。
