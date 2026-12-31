param(
    [string]$OutputDir = "$PSScriptRoot\dist"
)

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

# The GNU toolchain ships dlltool.exe in its self-contained binutils folder but does not put it
# on PATH; without it crates like windows-sys fail to build import libraries.
$toolchainBin = Join-Path $env:USERPROFILE ".rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained"
if (Test-Path $toolchainBin) { $env:PATH = "$toolchainBin;$env:PATH" }

Write-Host "==> Running workspace tests..."
cargo test --workspace
if ($LASTEXITCODE -ne 0) { throw "Tests failed" }

Write-Host "==> Building release binary (embedded ffmpeg + AVS3 plugin)..."
cargo build --release -p vividcar-gui
if ($LASTEXITCODE -ne 0) { throw "Release build failed" }

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
Copy-Item "target\release\VividCar.exe" (Join-Path $OutputDir "VividCar.exe") -Force

Get-ChildItem $OutputDir | Where-Object { $_.Name -eq "VividCar.exe" } |
    ForEach-Object { Write-Host ("Done! {0} ({1:N1} MB)" -f $_.FullName, ($_.Length / 1MB)) }
