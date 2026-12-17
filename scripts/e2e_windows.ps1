# Local end-to-end checks on Windows (software suite + real hardware paths).
$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)

function Invoke-Cargo {
    param([string[]]$CargoArgs)
    Write-Host ">> cargo $($CargoArgs -join ' ')"
    & cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $($CargoArgs -join ' ') failed with exit code $LASTEXITCODE"
    }
}

Write-Host "== format / clippy / workspace tests =="
Invoke-Cargo @("fmt", "--all", "--", "--check")
Invoke-Cargo @("clippy", "--workspace", "--all-targets", "--", "-D", "warnings")
Invoke-Cargo @("test", "--workspace", "--all-targets")

Write-Host "== platform decoder parity (Media Foundation) =="
$env:REFLET_E2E_REQUIRE_DECODER = "1"
Invoke-Cargo @("test", "-p", "reflet-media")

Write-Host "== wgpu offscreen shader test =="
$env:REFLET_E2E_GPU = "1"
Invoke-Cargo @("test", "-p", "reflet-stream-window")

if ($env:REFLET_E2E_1080P_H265) {
    Write-Host "== 1080p60 decode budget =="
    Invoke-Cargo @("test", "-p", "reflet-media", "--lib", "--", "--ignored")
}

Write-Host "== doctor (platform decoder + real audio device) =="
Remove-Item Env:REFLET_NULL_AUDIO -ErrorAction SilentlyContinue
Invoke-Cargo @("run", "-q", "-p", "reflet-cli", "--", "doctor", "--decoder", "--audio", "--strict")

Write-Host "== controller diagnostics =="
if ($env:REFLET_E2E_HID -eq "1") {
    Invoke-Cargo @("run", "-q", "-p", "reflet-cli", "--", "doctor", "--controllers", "--strict")
} else {
    Invoke-Cargo @("run", "-q", "-p", "reflet-cli", "--", "doctor", "--controllers")
}

Write-Host "== headless loopback with real audio =="
$env:REFLET_FORCE_LOOPBACK = "1"
$env:REFLET_HEADLESS = "1"
$env:REFLET_E2E_AUDIO = "1"
Invoke-Cargo @("run", "-q", "-p", "reflet-cli", "--", "stream", "--headless", "--seconds", "0.5")

Write-Host "== native window smoke =="
$env:REFLET_SMOKE_WINDOW_MS = "1500"
Invoke-Cargo @("run", "-q", "-p", "reflet-stream-window", "--example", "smoke_window")

Write-Host "Windows E2E complete"
