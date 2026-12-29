# Starts the ASB tray program. The HKCU Run value and the Start menu link of ASB 1.x name this script:
# powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "<root>\scripts\asb-tray.ps1" "<node.exe>"
# With -Open (the Start menu link), the program only opens the board.
param([string]$Node = '', [switch]$Open)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$tray = Join-Path $root 'bin\asb-tray.exe'
if ($Node -and -not $env:ASB_NODE) { $env:ASB_NODE = $Node }
if (-not (Test-Path -LiteralPath $tray -PathType Leaf)) {
  # npm can install ASB without its programs. asb.mjs gets them.
  if (-not $Node -or -not (Test-Path -LiteralPath $Node -PathType Leaf)) { $Node = (Get-Command node.exe).Source }
  Start-Process -FilePath $Node -ArgumentList ('"' + (Join-Path $root 'scripts\asb.mjs') + '" --help') -WindowStyle Hidden -Wait
}
if ($Open) { Start-Process -FilePath $tray -ArgumentList '-Open' } else { Start-Process -FilePath $tray }
