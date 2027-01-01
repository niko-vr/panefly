# Build a ready-to-run Windows zip. End users do not need Rust.
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root
$Version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"').Matches[0].Groups[1].Value
$Dist = Join-Path $Root "dist"
New-Item -ItemType Directory -Force -Path $Dist | Out-Null
cargo build --release
$Name = "panefly-v$Version-windows-x64"
$Stage = Join-Path $Dist $Name
if (Test-Path $Stage) { Remove-Item -Recurse -Force $Stage }
New-Item -ItemType Directory -Force -Path $Stage | Out-Null
Copy-Item "target\release\panefly.exe" $Stage
Copy-Item "target\release\paneflyw.exe" $Stage
@"
Panefly $Version for Windows x64

Keep paneflyw.exe next to panefly.exe.
Run:
  .\panefly.exe --help
  .\panefly.exe doctor

The binaries are unsigned, so SmartScreen may warn on first run.
"@ | Set-Content -Encoding UTF8 (Join-Path $Stage "README.txt")
$Zip = Join-Path $Dist "$Name.zip"
if (Test-Path $Zip) { Remove-Item -Force $Zip }
Compress-Archive -Path $Stage -DestinationPath $Zip
Write-Output $Zip
