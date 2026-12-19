#!/usr/bin/env bash
set -u

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
host="$(uname -s)" || exit 1

if [[ "$host" == Linux ]]; then
    runtime_dir="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
    export XDG_RUNTIME_DIR="$runtime_dir"

    if [[ -z "${WAYLAND_DISPLAY:-}" && -S "$runtime_dir/wayland-0" ]]; then
        export WAYLAND_DISPLAY=wayland-0
    fi
    if [[ -z "${DISPLAY:-}" && -S /tmp/.X11-unix/X0 ]]; then
        export DISPLAY=:0
    fi
    if [[ -z "${XAUTHORITY:-}" ]]; then
        for authority in "$runtime_dir"/.mutter-Xwaylandauth.*; do
            if [[ -r "$authority" ]]; then
                export XAUTHORITY="$authority"
                break
            fi
        done
    fi
    if [[ -z "${DBUS_SESSION_BUS_ADDRESS:-}" && -S "$runtime_dir/bus" ]]; then
        export DBUS_SESSION_BUS_ADDRESS="unix:path=$runtime_dir/bus"
    fi
fi

mkdir -p "$root/target/examples" || exit 1
run_dir="$(mktemp -d "$root/target/examples/run-XXXXXX")" || exit 1
cd -- "$run_dir" || exit 1
mkdir -p target || exit 1

on_windows=false
case "$host" in
  MINGW*|MSYS*|CYGWIN*) on_windows=true ;;
esac

passed=0
failed=0
skipped=0

for source in "$root"/examples/*.rs; do
  name="${source##*/}"
  name="${name%.rs}"
  args=(--)

  case "$name" in
    focused_window)
      args+=(--once)
      ;;
    wgc_device_lost|wgc_device_lost_record)
      # These require a manual graphics driver reset, even with WGC enabled.
      printf 'SKIP %s (manual Windows test, requires --features wgc)\n' "$name"
      skipped=$((skipped + 1))
      continue
      ;;
    windows_window_capture)
      if [[ "$on_windows" != true ]]; then
        printf 'SKIP %s (Windows only)\n' "$name"
        skipped=$((skipped + 1))
        continue
      fi
      ;;
    capture_image_hdr|monitor_record_smoke|monitor_record_options|monitor_record_region)
      if [[ "$host" != Darwin && "$on_windows" != true ]]; then
        printf 'SKIP %s (macOS and Windows only)\n' "$name"
        skipped=$((skipped + 1))
        continue
      fi
      if [[ "$name" == monitor_record_smoke ]] && ! command -v ffmpeg >/dev/null 2>&1; then
        printf 'FAIL %s (ffmpeg is required on PATH)\n' "$name"
        failed=$((failed + 1))
        continue
      fi
      ;;
  esac

  printf 'RUN  %s\n' "$name"
  if cargo run --manifest-path "$root/Cargo.toml" "$@" --example "$name" "${args[@]}" >"$name.log" 2>&1; then
    printf 'PASS %s\n' "$name"
    passed=$((passed + 1))
  else
    status=$?
    printf 'FAIL %s (exit %s, see %s.log)\n' "$name" "$status" "$name"
    failed=$((failed + 1))
  fi
done

printf '\n%d passed, %d failed, %d skipped\nLogs and captures: %s\n' "$passed" "$failed" "$skipped" "$run_dir"
(( failed == 0 ))
