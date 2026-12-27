# Installs LightBar: builds it, starts it, and adds its shortcuts.
# Only needed once. After that LightBar installs updates by itself.
Set-Location $PSScriptRoot
$env:Path += ";$env:USERPROFILE\.cargo\bin"
$folder = Join-Path $env:LOCALAPPDATA 'LightBar'
$app = Join-Path $folder 'lightbar.exe'
$built = Join-Path $PSScriptRoot 'target\release\lightbar.exe'
New-Item -ItemType Directory -Force $folder | Out-Null

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Host 'Rust was not found. Install it from https://rustup.rs, then try again.' -ForegroundColor Red
    exit 1
}

# A bar started with "cargo run" locks the file we need to build, so close it.
Get-Process lightbar -ErrorAction SilentlyContinue | Where-Object { $_.Path -ne $app } | ForEach-Object {
    taskkill /PID $_.Id 2>$null | Out-Null
    if (-not $_.WaitForExit(3000)) { $_.Kill() }
}

Write-Host 'Installing LightBar. This can take a minute...' -ForegroundColor Cyan
cmd /c 'cargo build --release > build.log 2>&1'
if ($LASTEXITCODE -ne 0) {
    Get-Content build.log | Write-Host
    Write-Host 'The build failed. Any bar you already have keeps running.' -ForegroundColor Red
    exit 1
}
try {
    # Windows lets a running program be renamed, just not overwritten.
    if (Test-Path $app) { Move-Item -Force $app (Join-Path $folder 'previous.exe') -ErrorAction Stop }
    Copy-Item $built $app -ErrorAction Stop
    Start-Process $app -WorkingDirectory $folder   # the new copy closes the old one
} catch {
    Write-Host "Could not start LightBar: $_" -ForegroundColor Red
    exit 1
}
Write-Host 'Done. LightBar is now on your desktop.' -ForegroundColor Green
Start-Sleep -Seconds 3
exit 0
