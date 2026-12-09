#!/usr/bin/env bash
set -u

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
host="$(uname -s)" || exit 1
mkdir -p "$root/target/examples" || exit 1
run_dir="$(mktemp -d "$root/target/examples/run-XXXXXX")" || exit 1
cd -- "$run_dir" || exit 1
mkdir -p target || exit 1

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
        monitor_record_macos_smoke)
            if [[ "$host" != Darwin ]]; then
                printf 'SKIP %s (macOS only)\n' "$name"
                skipped=$((skipped + 1))
                continue
            fi
            if ! command -v ffmpeg >/dev/null 2>&1; then
                printf 'FAIL %s (ffmpeg is required on PATH)\n' "$name"
                failed=$((failed + 1))
                continue
            fi
            ;;
        monitor_record_options|monitor_record_region)
            case "$host" in
                Darwin|MINGW*|MSYS*|CYGWIN*) ;;
                *)
                    printf 'SKIP %s (macOS and Windows only)\n' "$name"
                    skipped=$((skipped + 1))
                    continue
                    ;;
            esac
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
