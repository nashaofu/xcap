#!/bin/sh
set -eu

data_home=${XDG_DATA_HOME:-"$HOME/.local/share"}
install_dir="$data_home/xcap/bridge/kwin"
unit_dir="$data_home/systemd/user"

systemctl --user disable --now xcap-bridge.service
rm -f "$unit_dir/xcap-bridge.service"
rm -f "$install_dir/xcap-kwin-bridge"
rm -f "$data_home/applications/org.nashaofu.XCap.KWinCapture.desktop"
kbuildsycoca6
systemctl --user daemon-reload
