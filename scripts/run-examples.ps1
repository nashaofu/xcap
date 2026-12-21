# Pass Cargo options after the script path, for example --features wgc.
$cargoArgs = $args
$root = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $root 'Cargo.toml'
$runDir = Join-Path $root ('target/examples/run-' + [guid]::NewGuid().ToString('N'))
$onWindows = $env:OS -eq 'Windows_NT'
$onMacOS = (Get-Variable IsMacOS -ValueOnly -ErrorAction SilentlyContinue) -eq $true

Get-Command cargo -CommandType Application -ErrorAction Stop | Out-Null
New-Item -ItemType Directory -Path (Join-Path $runDir 'target') -Force -ErrorAction Stop | Out-Null
$sources = Get-ChildItem -LiteralPath (Join-Path $root 'examples') -Filter '*.rs' -File -ErrorAction Stop |
  Sort-Object Name

$passed = $failed = $skipped = 0
Push-Location -LiteralPath $runDir -ErrorAction Stop
try {
  $PSNativeCommandUseErrorActionPreference = $false
  foreach ($source in $sources) {
    $name = $source.BaseName
    if ($name -in 'wgc_device_lost', 'wgc_device_lost_record') {
      Write-Host "SKIP $name (manual Windows test, requires --features wgc)"
      $skipped++
      continue
    }
    $requiresDesktopApi = $name -in 'capture_image_hdr', 'monitor_record_smoke', 'monitor_record_options', 'monitor_record_region'
    if (($name -eq 'windows_window_capture' -and -not $onWindows) -or
      ($requiresDesktopApi -and -not ($onWindows -or $onMacOS))) {
      Write-Host "SKIP $name (unsupported on this platform)"
      $skipped++
      continue
    }

    $exampleArgs = @()
    if ($name -eq 'focused_window') {
      $exampleArgs += '--once'
    }
    $log = Join-Path $runDir "$name.log"
    if ($name -eq 'monitor_record_smoke' -and
      -not (Get-Command ffmpeg -CommandType Application -ErrorAction SilentlyContinue)) {
      'ffmpeg with libx264 is required on PATH' | Set-Content -LiteralPath $log
      Write-Host "FAIL $name (ffmpeg is required on PATH)"
      $failed++
      continue
    }

    Write-Host "RUN  $name"
    & cargo run --manifest-path $manifest @cargoArgs --example $name -- @exampleArgs 2>&1 |
      ForEach-Object { $_.ToString() } |
      Set-Content -LiteralPath $log -Encoding UTF8
    $status = $LASTEXITCODE
    if ($status -eq 0) {
      Write-Host "PASS $name"
      $passed++
    } else {
      Write-Host "FAIL $name (exit $status, see $name.log)"
      $failed++
    }
  }
} finally {
  Pop-Location
}

Write-Host "`n$passed passed, $failed failed, $skipped skipped"
Write-Host "Logs and captures: $runDir"
exit [int]($failed -ne 0)
