# Builds Mic Filter. Cargo's download cache is kept inside this folder (.cargo-home)
# so nothing is written outside the project directory.
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
$env:CARGO_HOME = Join-Path $PSScriptRoot ".cargo-home"

cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$running = Get-Process -Name "MicFilter" -ErrorAction SilentlyContinue
if ($running) {
    Write-Host ""
    Write-Host "Build succeeded (target\release\mic_filter.exe), but MicFilter.exe is currently running (PID $($running.Id -join ', '))." -ForegroundColor Yellow
    Write-Host "Right-click the Mic Filter tray icon -> Quit, then run build.ps1 again to update MicFilter.exe." -ForegroundColor Yellow
    exit 0
}

Copy-Item "target\release\mic_filter.exe" "MicFilter.exe" -Force
Write-Host "Built: $PSScriptRoot\MicFilter.exe" -ForegroundColor Green
