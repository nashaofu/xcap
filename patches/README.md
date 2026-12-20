# COSMIC 窗口元数据补丁

[cosmic-comp-toplevel-metadata.patch](cosmic-comp-toplevel-metadata.patch)
适用于 `pop-os/cosmic-comp` 的上游提交
`78c40659fbcda30382c51195f23d4e4f22528f72`。补丁提供
`zcosmic_toplevel_metadata_manager_v1`，供 COSMIC 客户端按需查询 PID
或各输出的顶层窗口层叠顺序。快照沿用
`ext_foreign_toplevel_handle_v1` 的标识符，同一标识符可以出现在多个输出的
层叠列表里。序号只在同一输出的同一次快照内可比较，数值越大越靠前。

窗口枚举、状态和几何信息使用上游协议。此补丁用于补充 PID 和层叠顺序，需应用在
`cosmic-comp` 服务端源码中。

服务端沿用 COSMIC 外部窗口列表的非沙箱客户端访问策略，并仅向同 UID
的请求方报告原生 Wayland 对端 PID。XWayland 窗口、无法获取凭据的窗口以及
没有可用层叠顺序的窗口由服务端省略对应事件。XCap 使用单一显示器上的序号作为
`Window::z()`。

在 XCap 仓库根目录执行以下命令，将补丁应用到单独的 `cosmic-comp` 源码目录。
此提交使用 `rust-toolchain.toml` 指定的 Rust 1.95。系统开发包见上游源码
`debian/control` 中的 `Build-Depends`。

```sh
patch_path="$PWD/patches/cosmic-comp-toplevel-metadata.patch"
git clone https://github.com/pop-os/cosmic-comp.git ../cosmic-comp-metadata
cd ../cosmic-comp-metadata
git switch --detach 78c40659fbcda30382c51195f23d4e4f22528f72
git apply --check "$patch_path"
git apply "$patch_path"
cargo build --locked --bin cosmic-comp
```

## 安装到用户目录

以下步骤适用于通过 `start-cosmic` 启动桌面、登录 shell 为 Zsh 的 Pop!_OS。
在刚构建完成的 `cosmic-comp` 源码目录执行：

```sh
install_dir="$HOME/.local/libexec/xcap-cosmic"
install -d -m 0755 "$install_dir" &&
new_binary=$(mktemp "$install_dir/cosmic-comp.XXXXXX") &&
install -m 0755 target/debug/cosmic-comp "$new_binary" &&
mv -f "$new_binary" "$install_dir/cosmic-comp"
```

如果 `~/.zprofile` 中还没有以下配置，将它加到文件末尾。配置只在
`start-cosmic` 启动登录会话且用户目录中存在可执行文件时改变查找路径。

```zsh
case "$ZSH_EXECUTION_STRING" in
    'start-cosmic --in-login-shell'|*/start-cosmic\ --in-login-shell)
        if [[ -x "$HOME/.local/libexec/xcap-cosmic/cosmic-comp" ]]; then
            export PATH="$HOME/.local/libexec/xcap-cosmic:$PATH"
        fi
        ;;
esac
```

保存工作，注销 COSMIC 桌面并重新登录。然后在 XCap 仓库根目录运行：

```sh
pgrep -u "$(id -u)" -x cosmic-comp | while read -r pid; do
    readlink "/proc/$pid/exe"
done
cargo run --example window
```

桌面进程应指向 `~/.local/libexec/xcap-cosmic/cosmic-comp`。示例的 `pid` 和 `position`
第三项 `z` 会显示扩展提供的值。原版 COSMIC 的原生窗口，以及补丁未提供对应字段的窗口，
会在该字段上返回 `NotSupported`。

## 恢复系统版本

将用户目录里的构建改名，再注销并重新登录。

```sh
mv -i "$HOME/.local/libexec/xcap-cosmic/cosmic-comp" \
    "$HOME/.local/libexec/xcap-cosmic/cosmic-comp.disabled"
```
