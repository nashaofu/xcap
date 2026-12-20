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

`capture_region` 使用相对显示器原点的坐标，单位与 `Monitor::width()` 和
`height()` 一致。启用缩放时，返回图像的像素数可能更多。Wayland 的 Portal
截图回退按整个桌面等比缩放换算坐标，截图宽高比与桌面不匹配时会返回错误。

Wayland 合成器公开标准窗口截图协议和共享内存时，窗口枚举优先使用
`ext_foreign_toplevel_list_v1`。其他情况下优先使用 `zwlr_foreign_toplevel_manager_v1`。
两种协议都提供窗口标题和应用 ID。wlr 协议和 COSMIC
扩展（`zcosmic_toplevel_info_v1` 第 2 版及以上）还提供激活、最小化、最大化状态和
窗口所在的输出。合成器恰好报告一个输出且能读取该输出的显示器信息时，
`current_monitor()` 返回对应的显示器。COSMIC 的窗口位置和尺寸使用逻辑单位。
全局位置需要唯一输出及其逻辑原点。窗口跨屏时，如果各输出都报告了相同的正数宽高，
XCap 也会返回其尺寸。原生 Wayland 窗口属性是枚举时的快照。
可选的 [COSMIC 合成器补丁](patches/README.md) 提供 `zcosmic_toplevel_metadata_manager_v1`，
用于获取原生 Wayland 客户端 PID 和各输出的窗口层叠顺序。XCap 为单个输出的当前工作区内
可见顶层窗口返回层叠序号，同一输出内数值越大越靠前。
无法获取的属性返回 `XCapError::NotSupported`。合成器未公开这两种列表协议时，可通过
[GNOME Wayland 接入](#gnome-wayland-接入)枚举 GNOME 原生窗口。X11 可用时，
XWayland 窗口仍通过 X11 枚举。

原生 Wayland 窗口截图使用窗口捕获源和图像复制捕获协议，帧数据通过共享内存传递。
该路径要求窗口由 `ext_foreign_toplevel_list_v1` 枚举，并且合成器公开这两项捕获协议。
截图尺寸以缓冲区像素为准。窗口在枚举后关闭时，截图会返回错误。

Wayland 显示器位置变更后，截图会跟随原来的输出设备。如果显示器断开或在桌面截图期间
发生移动，请重新枚举显示器后重试。部分合成器无法提供主显示器信息。

X11 缩放低于 100% 时，截图会覆盖区域触及的所有物理像素，相邻区域可能共用像素。
Wayland 录屏时，每帧 RGBA 数据和跨缓冲区边界的临时拷贝各自上限为 160 MiB，
可容纳 8192 × 4320 的视频帧。队列中的多帧合计可能超过此上限。

X11 采集失败时，当前接收循环会收到断开错误。显示器恢复后可再次调用
`start()` 并复用接收端。丢弃接收端会结束 Wayland 录屏会话。

Wayland 录屏重启时会复用 Portal 授权并创建新的 PipeWire 流。
重启会等待新流就绪并成功激活。超时后请求仍可能完成，可调用 `stop()` 取消。
标记为空的视频缓冲区会生成不透明黑帧，损坏的缓冲区会被丢弃。
遇到不支持的视频格式或连续三个无效缓冲区时，会话会结束。
此时需要重新创建录屏器。

在图形会话中运行 `cargo test --lib linux_recording_smoke -- --ignored`
可验证停止和重启。在 Wayland 的 Portal 中请选择枚举到的第一台显示器。

### GNOME Wayland 接入

合成器未公开 XCap 支持的窗口列表协议时，可选的 `xcap@nashaofu` 扩展让
`Window::all()` 枚举 GNOME 原生 Wayland 窗口。扩展在 GNOME Shell 中运行，通过会话
D-Bus 提供窗口元数据和可选的截图功能。用户安装并启用扩展后，依赖 XCap 的应用可直接通过
现有 API 枚举原生窗口，无需额外配置。窗口截图还需开启 **Allow window capture**。
扩展源码位于 `gnome-extension/`。

如果你的应用需要在 GNOME Shell 50 上枚举原生窗口，可以在 XCap 仓库根目录打包扩展，
再把 ZIP 随应用交付：

```sh
gnome-extensions pack --out-dir . gnome-extension
```

在目标机器的用户图形会话中，安装并启用一次：

```sh
gnome-extensions install xcap@nashaofu.shell-extension.zip
gnome-extensions enable xcap@nashaofu
gnome-extensions info xcap@nashaofu
```

在桌面解锁时确认状态为 `ACTIVE`。如果安装后 Shell 未识别扩展，请注销并重新登录，
再启用扩展。使用仓库源码验证时，可运行 `cargo run --example window`。

枚举扩展提供窗口的逻辑坐标、尺寸和层叠顺序。XCap 以窗口边框和各显示器的逻辑重叠面积
判断所在显示器。两种列表协议都不可用且枚举扩展未安装或未运行时，XCap 回退到 XWayland。

在 GNOME 下截取窗口时，打开同一个扩展的设置，开启 **Allow window capture**。
截图开关默认关闭。

```sh
gnome-extensions prefs xcap@nashaofu
```

开启后，会话 D-Bus 上的应用可以按窗口 ID 截图。`Window::capture_image()` 直接截取指定的窗口，
无需选窗或切换焦点。已最小化或关闭的窗口可能无法截图。可以运行
`cargo run --example window_capture` 验证。

如果安装过旧版，请先停用已安装的 `xcap-windows@nashaofu` 和
`xcap-window-capture@nashaofu`，再用上面的命令安装并启用 `xcap@nashaofu`。
升级 `xcap@nashaofu` 时，给 `gnome-extensions install` 加上 `--force`。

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
