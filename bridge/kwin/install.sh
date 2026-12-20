#!/bin/sh
set -eu

source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
data_home=${XDG_DATA_HOME:-"$HOME/.local/share"}
install_dir="$data_home/xcap/bridge/kwin"
unit_dir="$data_home/systemd/user"

repo_dir=$(CDPATH= cd -- "$(dirname -- "$source_dir")/.." && pwd)
build_dir="$repo_dir/target"
cargo build --manifest-path "$repo_dir/Cargo.toml" --package xcap-kwin-bridge \
    --release --target-dir "$build_dir"
mkdir -p "$install_dir" "$unit_dir" "$data_home/applications"
bridge_path="$install_dir/xcap-kwin-bridge"
install -m 0755 "$build_dir/release/xcap-kwin-bridge" "$bridge_path"
sed "s|@BRIDGE_PATH@|$bridge_path|" \
    "$source_dir/org.nashaofu.XCap.KWinCapture.desktop.in" \
    > "$data_home/applications/org.nashaofu.XCap.KWinCapture.desktop"
kbuildsycoca6
sed "s|@BRIDGE_PATH@|$bridge_path|" \
    "$source_dir/systemd/xcap-bridge.service.in" \
    > "$unit_dir/xcap-bridge.service"

systemctl --user daemon-reload
systemctl --user enable xcap-bridge.service
systemctl --user restart xcap-bridge.service
