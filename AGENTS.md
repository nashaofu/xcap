# XCap 开发指南

XCap 是一个 Rust 2024 屏幕捕获库，提供显示器和窗口枚举、截图以及录屏功能。修改前先确认目标平台和后端。相同的公开方法在各平台上的能力和权限要求可能不同。

## 代码位置

- `src/lib.rs` 导出公开类型。显示器、窗口和录屏接口分别位于 `src/monitor.rs`、`src/window.rs`、`src/video_recorder.rs`。
- `src/macos/`、`src/windows/`、`src/linux/`、`src/ohos/` 和 `src/android/` 是平台实现。以 `src/lib.rs` 的目标平台条件和 `Cargo.toml` 的 feature 为准。
- macOS 录屏使用 ScreenCaptureKit。Windows 默认用 DXGI，启用 `wgc` feature 时使用 Windows Graphics Capture。Linux 的 Xorg 和 Wayland 路径需要分别考虑。
- `examples/` 存放公开 API 用法和手动验证示例。公开 API 或平台行为发生变化时，同步检查示例、rustdoc 及相关 README。

## 修改约定

- 公开类型、返回值或 feature 发生变化时，检查其他平台及已有调用方式，记录需要迁移的用法。
- 处理像素缓冲区时，区分逻辑坐标与物理像素，检查像素格式、行跨度和有效字节数。新增 `unsafe` 操作需说明指针有效性、边界和资源锁定条件。
- 修改录屏时，检查慢消费者、队列满、停止、重启、接收端断开及系统回调失败。区分已确认的启停结果、仍可能完成的超时操作以及无法再收到结果的断开。旧会话的回调应与新会话隔离。
- 按平台资源的所有权管理线程、回调、帧及缓冲区。测试优先验证可观察行为，避免依赖固定睡眠来制造并发交错。

## 提交信息

- 自动生成或建议的 Git 提交信息须遵循 [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/)。根据暂存区的实际改动撰写，首行使用 `type(scope): summary`。范围可省略，例如 `docs: add contributor guidelines`。
- 按主要变更选择类型，例如 `feat` 新功能、`fix` 缺陷修复、`docs` 文档、`refactor` 重构、`test` 测试、`chore` 维护。范围可用 `macos`、`windows`、`linux` 或 `video-recorder` 等实际模块名。
- 标题简短，写明实际行为变化，例如 `fix(macos): distinguish lost capture callbacks from timeouts`。需要正文时，与标题空一行，说明原因或影响。
- 不兼容的公开 API 变更须用 `!` 或 `BREAKING CHANGE:` 标明，并说明调用方如何迁移。

## 验证

在仓库根目录运行，按改动范围选择检查：

```sh
cargo fmt --all -- --check
cargo check --all-targets
cargo test --lib
cargo clippy --all-features
```

Windows 录屏改动要检查默认 DXGI 和 `--features wgc` 两种配置。在安装了相应 Rust target 的主机上，可以运行：

```sh
cargo check --all-targets --target x86_64-pc-windows-gnu
cargo check --all-targets --target x86_64-pc-windows-gnu --features wgc
```

macOS 和 Windows 录屏改动可在已登录的图形会话中运行 `cargo run --example monitor_record_smoke`。该示例需要系统录屏权限和 PATH 中支持 `libx264` 的 `ffmpeg`，录制主显示器的一块区域到 `target/examples/monitor_record_smoke.mp4`，并检查停止后清队列和重启。可在 `--` 后传入新的输出路径。回调超时和断开由单元测试模拟。

Linux 构建依赖见 [CI 配置](.github/workflows/ci.yaml) 和 [README](README.md)。报告验证结果时，区分编译检查、单元测试与实际采集，说明因系统、权限或依赖未执行的检查。
