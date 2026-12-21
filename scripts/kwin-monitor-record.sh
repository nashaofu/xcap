#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
messages=$(mktemp)
entry=
cleanup() {
    unlink "$messages"
    if [ -n "$entry" ]; then
        unlink "$entry"
        kbuildsycoca6 >/dev/null 2>&1 || :
    fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

cargo build --example monitor_record --message-format=json-render-diagnostics > "$messages"
exe=$(python3 - "$messages" <<'PYTHON'
import json
import os
import sys

with open(sys.argv[1], encoding="utf-8") as messages:
    for line in messages:
        event = json.loads(line)
        target = event.get("target", {})
        if (event.get("reason") == "compiler-artifact"
                and target.get("name") == "monitor_record"
                and "example" in target.get("kind", [])
                and event.get("executable")):
            print(os.path.realpath(event["executable"]))
            break
    else:
        sys.exit("Cargo did not report the monitor_record executable")
PYTHON
)

app_dir="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$app_dir"
entry=$(mktemp "$app_dir/org.nashaofu.XCap.MonitorRecord.XXXXXX.desktop")

cat > "$entry" <<DESKTOP
[Desktop Entry]
Type=Application
Name=XCap Monitor Record Example
Exec="$exe"
NoDisplay=true
X-KDE-Wayland-Interfaces=zkde_screencast_unstable_v1
DESKTOP
kbuildsycoca6
"$exe"
