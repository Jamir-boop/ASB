# Checks asb-tray.exe on a real Windows PC with a made-up engine and launcher (examples/fake-asb.rs). It needs a signed-in desktop session with no ASB tray:
# select Quit ASB first. It uses a temporary folder, changes the text of the clipboard, and reads no ASB data. A run needs about 90 s.
#
# Build on Linux:
#   rcargo build --release -p asb-tray --target x86_64-pc-windows-gnu
#   rcargo build --release -p asb-tray --example fake-asb --target x86_64-pc-windows-gnu
# Copy asb-tray.exe, fake-asb.exe, assets\icons\asb-tray-32.png, and this file to one folder on the PC. Run there, not through SSH:
#   powershell -NoProfile -ExecutionPolicy Bypass -File check-tray.ps1
# -RestartExplorer also ends the Explorer for a moment. -Baseline <folder of ASB 1.26.0> only shows what Windows PowerShell 5.1 does with a refused pairing
# and with the clipboard in scripts\asb-tray.ps1. Expected: "ErrorDetails [{"error":"A made-up refusal."}]", an empty clipboard, and an error.
#
# Each line starts with "ok" or "FAILED". The lines with "LOOK" need a person at the screen:
#   LOOK 1  The icon is the ASB icon, sharp at 100%, and its hover text is "ASB".
#   LOOK 2  A right click opens the menu: Open ASB, Messages, Usage, a line, Copy phone pairing link, Quit ASB. A click outside the menu closes it. A second
#           right click opens it again. The keys and Escape work.
#   LOOK 3  Each balloon has the title "ASB" and the warning or the error icon.
#
# The board, with the complete package of 2.0.0 and MSYS2 (test/windows-board.test.mjs of 1.26.0 as steps for the CI job board-windows):
#   1  Start the made-up engine of that test (/api/service, /api/dashboard, /api/events) with a temporary LOCALAPPDATA and APPDATA.
#   2  Start bin\asb.exe with ASB_SNAPSHOT=<file>. Expected in 90 s: the image, and an asb-board.exe below the launcher (find it by its ancestors, never by
#      its name alone: the board of the user has the same one).
#   3  End the engine. Expected in 25 s: the launcher ends with code 0, and no asb-board.exe is left below it.
#   4  Start the engine again and "bin\asb-tray.exe -Open" with a new ASB_SNAPSHOT. Expected: the image, then as in 3.
#   5  Do 4 with "powershell -NoProfile -ExecutionPolicy Bypass -File scripts\asb-tray.ps1 <node.exe> -Open".
#   6  LOOK: the board has its own taskbar button with the ASB icon in the taskbar, the title bar, and Alt+Tab, also the Messages and the Usage window. Pin
#      it: the pin starts ASB, not asb-board.exe.
#   7  In the board process, PATH does not start with the MSYS2 folder, and the SVG icons of the cards show (Process Explorer shows the environment).
#   8  Send the event "sound" with opencode_staplebops_01.wav to the newest board. Expected: one sound, no wait of the board. With a renamed file:
#      no beep, and one line "ASB cannot play a sound: Failed to play sound" on stderr for the process.
#   9  Preferences, Phone: "Windows shows no QR code. Use Copy link."
param([string]$Baseline = '', [switch]$RestartExplorer)

$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class Native {
  [StructLayout(LayoutKind.Sequential)] public struct IconId { public uint size; public IntPtr window; public uint id; public Guid guid; }
  [StructLayout(LayoutKind.Sequential)] public struct Rect { public int left, top, right, bottom; }
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string kind, string title);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr wparam, IntPtr lparam);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern uint RegisterWindowMessage(string name);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
  [DllImport("user32.dll")] public static extern bool OpenClipboard(IntPtr window);
  [DllImport("user32.dll")] public static extern bool CloseClipboard();
  [DllImport("shell32.dll")] public static extern int Shell_NotifyIconGetRect(ref IconId id, out Rect place);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect place);
  public static bool HasIcon(IntPtr window) {
    var id = new IconId { window = window, id = 1 };
    id.size = (uint)Marshal.SizeOf(id);
    Rect place;
    return Shell_NotifyIconGetRect(ref id, out place) == 0;
  }
}
'@
Add-Type -AssemblyName System.Windows.Forms

$here = $PSScriptRoot
$data = [System.Windows.Forms.Clipboard]::GetDataObject()
$kinds = @(if ($data) { $data.GetFormats() })
$hasText = [System.Windows.Forms.Clipboard]::ContainsText()
if ($kinds.Count -and -not $hasText) { 'The clipboard has no text, so this run would lose it. Stopped.'; exit 3 }
$savedText = if ($hasText) { [System.Windows.Forms.Clipboard]::GetText() } else { $null }
$folder = Join-Path $env:TEMP ('asb-check-' + [guid]::NewGuid())
$package = Join-Path $folder 'package'
[void](New-Item -ItemType Directory -Path "$package\bin", "$package\assets\icons", "$folder\local")
Copy-Item "$here\asb-tray.exe" "$package\bin\asb-tray.exe"
Copy-Item "$here\fake-asb.exe" "$package\bin\asb.exe"
Copy-Item "$here\asb-tray-32.png" "$package\assets\icons\asb-tray-32.png"
$env:LOCALAPPDATA = "$folder\local"
$env:ASB_CHECK = $folder
Remove-Item Env:ASB_OPEN_WINDOW, Env:ASB_ENGINE_LOG -ErrorAction Ignore

function Check([string]$name, [bool]$isRight) { $(if ($isRight) { 'ok      ' } else { 'FAILED  ' }) + $name | Out-Host }
function Set-Check([string]$name, [string]$value) { [IO.File]::WriteAllText("$folder\$name", $value) }
$script:skipped = 0
function Read-Log {
  if (-not (Test-Path "$folder\log.txt")) { return }
  $reader = New-Object IO.StreamReader ([IO.File]::Open("$folder\log.txt", 'Open', 'Read', 'ReadWrite'))
  try { $reader.ReadToEnd() -split "`n" | Where-Object { $_ } } finally { $reader.Dispose() }
}
function Get-Log { Read-Log | Select-Object -Skip $script:skipped }
function Clear-Log { $script:skipped = @(Read-Log).Count }
function Wait-For([scriptblock]$condition, [int]$seconds = 5) {
  for ($end = (Get-Date).AddSeconds($seconds); (Get-Date) -lt $end; Start-Sleep -Milliseconds 50) { if (& $condition) { return $true } }
  return $false
}
function Get-Starts([string]$text) { @(Get-Log | Where-Object { $_.StartsWith("start [$text]") }) }
function Get-Fake { @(Get-Process asb -ErrorAction Ignore | Where-Object { $_.Path -eq "$package\bin\asb.exe" }) }
function Stop-All { Get-Process asb, asb-tray -ErrorAction Ignore | Where-Object { "$($_.Path)".StartsWith($package) } | Stop-Process -Force }
function Get-Window { [Native]::FindWindow('ASB-tray', $null) }
function Start-Tray {
  Clear-Log
  $process = Start-Process -PassThru "$package\bin\asb-tray.exe"
  [void]$process.Handle
  [void](Wait-For { (Get-Log) -contains 'ready' })
  $process
}
# The place of the item in the menu, from 1. The mouse messages of the icon have the number of WM_APP.
function Select-Item([int]$number) { [void][Native]::PostMessage((Get-Window), 0x111, [IntPtr]$number, [IntPtr]::Zero) }
function Send-Mouse([int[]]$messages) { foreach ($message in $messages) { [void][Native]::PostMessage((Get-Window), 0x8000, [IntPtr]::Zero, [IntPtr]$message) } }
# Another program of the PC, for example a shared clipboard, can hold it for a moment.
function Get-Text { try { [System.Windows.Forms.Clipboard]::GetText() } catch { '(shut)' } }
function Set-Text([string]$text) { for ($i = 0; $i -lt 20; $i++) { try { if ($text) { [System.Windows.Forms.Clipboard]::SetText($text) } else { [System.Windows.Forms.Clipboard]::Clear() }; return } catch { Start-Sleep -Milliseconds 200 } } }

if ($Baseline) {
  # The answers of Windows PowerShell 5.1 itself, for the two places that need it: with no menu and no icon.
  Set-Check 'reply' '409 {"error":"A made-up refusal."}'
  $engine = Start-Process -PassThru -WindowStyle Hidden "$package\bin\asb.exe" 'engine run'
  [void](Wait-For { (Get-Log) -contains 'ready' })
  $text = [IO.File]::ReadAllText((Join-Path $Baseline 'scripts\asb-tray.ps1'))
  $start = $text.IndexOf('function Read-Runtime'); $end = $text.IndexOf('# An open board shows the window itself')
  . ([scriptblock]::Create($text.Substring($start, $end - $start)))
  try { [void](Invoke-Engine '/api/phone/pairing') } catch { "1.26.0, a refusal: ErrorDetails [$($_.ErrorDetails.Message)], length $($_.Exception.Response.ContentLength)" }
  Set-Clipboard -Value 'before'
  Set-Check 'reply' '200 x'
  try { Set-Clipboard -Value (Invoke-Engine '/api/phone/pairing').uri; "1.26.0, the clipboard after no uri: [$(Get-Text)]" } catch { "1.26.0, no uri is an error: $_" }
  Set-Clipboard -Value 'before'
  try { Set-Clipboard -Value ''; "1.26.0, the clipboard after an empty text: [$(Get-Text)]" } catch { "1.26.0, an empty text is an error: $_" }
  Stop-Process -Force -InputObject $engine
  Start-Sleep 1
  Remove-Item -Recurse -Force $folder
  exit 0
}

$isFree = $false
$mutex = New-Object System.Threading.Mutex($true, 'Local\ASB-tray', [ref]$isFree)
if (-not $isFree) { 'An ASB tray runs in this session. Select Quit ASB first.'; Remove-Item -Recurse -Force $folder; exit 1 }
$mutex.ReleaseMutex()
$mutex.Dispose()

try {
  $tray = Start-Tray
  Check 'the tray starts "asb engine run" with ASB_ENGINE_LOG=1' ((Get-Starts 'engine run') -like '*ASB_ENGINE_LOG=`[1`] ASB_OPEN_WINDOW=`[`]')
  Check 'the icon shows' (Wait-For { [Native]::HasIcon((Get-Window)) })
  $second = Start-Process -PassThru -Wait "$package\bin\asb-tray.exe"
  Check 'a second tray ends with code 0 and starts nothing' ($second.ExitCode -eq 0 -and @(Get-Log | Where-Object { $_ -like 'start*' }).Count -le 1)
  Add-Type -AssemblyName System.Drawing
  function Save-Place([int]$x, [int]$y, [int]$w, [int]$h, [string]$name) {
    if ($w -lt 4 -or $h -lt 4 -or $w -gt 500 -or $h -gt 500) { "no capture of ${name}: ${w}x$h" | Out-Host; return }
    try { $bitmap = New-Object System.Drawing.Bitmap($w, $h); [System.Drawing.Graphics]::FromImage($bitmap).CopyFromScreen($x, $y, 0, 0, $bitmap.Size)
      $bitmap.Save("$here\out\$name.png", [System.Drawing.Imaging.ImageFormat]::Png); "captured ${name}: ${w}x$h" | Out-Host } catch { "no capture of ${name}: $_" | Out-Host }
  }
  [void](New-Item -ItemType Directory -Force "$here\out")
  $id = New-Object Native+IconId; $id.window = (Get-Window); $id.id = 1; $id.size = [uint32][Runtime.InteropServices.Marshal]::SizeOf($id)
  $place = New-Object Native+Rect
  if ([Native]::Shell_NotifyIconGetRect([ref]$id, [ref]$place) -eq 0) { Save-Place $place.left $place.top ($place.right - $place.left) ($place.bottom - $place.top) 'icon' }
  foreach ($turn in 1, 2) {
    Send-Mouse 0x204, 0x205
    $menu = [IntPtr]::Zero
    $shown = Wait-For { $script:menu = [Native]::FindWindow('#32768', $null); $script:menu -ne [IntPtr]::Zero -and [Native]::IsWindowVisible($script:menu) }
    Start-Sleep -Milliseconds 400
    Check "right click $turn opens the menu" $shown
    if ($shown -and $turn -eq 1) { $r = New-Object Native+Rect; [void][Native]::GetWindowRect($script:menu, [ref]$r); Save-Place $r.left $r.top ($r.right - $r.left) ($r.bottom - $r.top) 'menu' }
    [void][Native]::PostMessage($script:menu, 0x100, [IntPtr]0x1B, [IntPtr]::Zero)
    [void][Native]::PostMessage((Get-Window), 0x100, [IntPtr]0x1B, [IntPtr]::Zero)
    Check "Escape closes the menu ($turn)" (Wait-For { $w = [Native]::FindWindow('#32768', $null); $w -eq [IntPtr]::Zero -or -not [Native]::IsWindowVisible($w) } 3)
  }

  Clear-Log
  Set-Check 'reply' '200 {"shown":true}'
  Select-Item 1; Select-Item 2; Select-Item 3
  Send-Mouse 0x201, 0x202, 0x203, 0x202
  [void](Wait-For { @(Get-Log).Count -ge 4 })
  Start-Sleep 1
  $windows = (Get-Log | ForEach-Object { ($_ -split ' \| ')[-1] }) -join ''
  Check 'an open board gets each request, and a double click is one click' ($windows -ceq '{"window":"board"}{"window":"messages"}{"window":"usage"}{"window":"board"}')
  Check 'a request has the token, the origin, and the type' (@(Get-Log)[0] -like 'POST /api/engine/show-window * X-ASB-Source-Token: 0000* Origin: http://127.0.0.1:* Content-Type: application/json *')

  Clear-Log
  Set-Check 'reply' '200 {"shown":false}'
  Set-Check 'launcher' '3000 0'
  Select-Item 3
  [void](Wait-For { @(Get-Starts '').Count -eq 1 })
  Select-Item 2
  Start-Sleep 1
  Check 'with no board, the launcher starts with the window, and a second click is lost' (@(Get-Starts '').Count -eq 1 -and (Get-Starts '') -like '*ASB_OPEN_WINDOW=`[usage`]')
  Start-Sleep 3
  Set-Check 'launcher' '0 3'
  Select-Item 1
  Check 'LOOK 3: the balloon "ASB has no window on this PC. Run asb doctor." (warning)' (Wait-For { @(Get-Starts '').Count -eq 2 })
  Start-Sleep 4

  Set-Check 'reply' '200 {"uri":"asb://pair?x=\u00e9"}'
  Set-Text 'before'
  Select-Item 5
  Check 'the pairing link is on the clipboard' (Wait-For { (Get-Text) -ceq "asb://pair?x=$([char]0xe9)" })
  Set-Text 'before'
  [void][Native]::OpenClipboard([IntPtr]::Zero)
  Select-Item 5
  Start-Sleep -Milliseconds 500
  [void][Native]::CloseClipboard()
  Check 'also when another program holds the clipboard for 0.5 s' (Wait-For { (Get-Text) -clike 'asb://*' })
  Set-Text 'before'
  [void][Native]::OpenClipboard([IntPtr]::Zero)
  Select-Item 5
  Start-Sleep 2
  [void][Native]::CloseClipboard()
  Check 'LOOK 3: the balloon "ASB cannot make a pairing link." (warning), and the clipboard stays' ((Get-Text) -ceq 'before')
  Set-Check 'reply' '200 x'
  Select-Item 5
  Check 'a reply with no link clears the clipboard' (Wait-For { (Get-Text) -ceq '' })
  Set-Check 'reply' '409 {"error":"A made-up refusal."}'
  Select-Item 5
  Start-Sleep 1
  'LOOK 3: the balloon "A made-up refusal." (warning). See also -Baseline.' | Out-Host
  Start-Sleep 4

  $window = Get-Window
  [void][Native]::PostMessage($window, [Native]::RegisterWindowMessage('TaskbarCreated'), [IntPtr]::Zero, [IntPtr]::Zero)
  Start-Sleep 1
  Check 'the icon stays after TaskbarCreated' ([Native]::HasIcon($window))
  if ($RestartExplorer) {
    Stop-Process -Force -Name explorer
    Check 'the icon comes back after a restart of the Explorer' ((Wait-For { -not [Native]::HasIcon($window) } 3) -and (Wait-For { [Native]::HasIcon($window) } 30))
  }

  Clear-Log
  Get-Fake | Stop-Process -Force
  Check 'an engine that crashes starts again at once' (Wait-For { @(Get-Starts 'engine run').Count -eq 1 } 3)
  [void](Wait-For { (Get-Log) -contains 'ready' })
  Set-Check 'stop' 'stays'
  $time = [Diagnostics.Stopwatch]::StartNew()
  Select-Item 6
  Check 'Quit ends an engine that stays after 10 s, then the tray with code 0' ($tray.WaitForExit(15000) -and $tray.ExitCode -eq 0 -and $time.Elapsed.TotalSeconds -gt 9 -and -not (Get-Fake))
  Set-Check 'stop' ''

  $tray = Start-Tray
  Select-Item 6
  Check 'Quit ends the engine and the tray, and the engine does not start again' ($tray.WaitForExit(5000) -and @(Get-Starts 'engine run').Count -eq 1 -and (Get-Window) -eq [IntPtr]::Zero)

  $tray = Start-Tray
  Set-Check 'engine' '1'
  $time.Restart()
  Get-Fake | Stop-Process -Force
  'LOOK 3: the balloon "ASB stopped after repeated failures." (error)' | Out-Host
  Check 'after 5 new starts, the tray ends 10 s later' ($tray.WaitForExit(20000) -and @(Get-Starts 'engine run').Count -eq 6 -and $time.Elapsed.TotalSeconds -gt 9)
  Clear-Log
  Set-Check 'engine' '0'
  $tray = Start-Process -PassThru "$package\bin\asb-tray.exe"
  [void]$tray.Handle
  Check 'an engine that ends with code 0 ends the tray, also when it ends at once' ($tray.WaitForExit(5000) -and $tray.ExitCode -eq 0)
  Set-Check 'engine' ''

  # The reader of the output must not wait for the engine (C-09).
  $info = New-Object System.Diagnostics.ProcessStartInfo "$package\bin\asb-tray.exe"
  $info.UseShellExecute = $false
  $info.RedirectStandardOutput = $true
  Clear-Log
  $tray = [System.Diagnostics.Process]::Start($info)
  [void](Wait-For { (Get-Log) -contains 'ready' })
  $read = $tray.StandardOutput.ReadToEndAsync()
  $tray.Kill()
  Check 'the engine does not hold the output of the tray open' ($read.Wait(3000) -and @(Get-Fake).Count -eq 1)
  Stop-All

  Rename-Item "$package\assets\icons\asb-tray-32.png" 'other.png'
  $tray = Start-Tray
  Check 'with no icon file, the tray ends with code 1 and the engine runs' ($tray.WaitForExit(5000) -and $tray.ExitCode -eq 1 -and @(Get-Fake).Count -eq 1)
  Rename-Item "$package\assets\icons\other.png" 'asb-tray-32.png'
  Stop-All

  # Windows starts the Start menu link minimized.
  foreach ($style in 'Normal', 'Minimized') {
    Clear-Log
    Set-Check 'launcher' '500 3'
    $open = Start-Process -PassThru -WindowStyle $style "$package\bin\asb-tray.exe" '-Open'
    [void]$open.Handle
    $box = [IntPtr]::Zero
    [void](Wait-For { $script:box = [Native]::FindWindow('#32770', 'ASB'); $script:box -ne [IntPtr]::Zero })
    Start-Sleep -Milliseconds 500
    $isShown = [Native]::IsWindowVisible($script:box) -and -not [Native]::IsIconic($script:box)
    [void][Native]::PostMessage($script:box, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)
    Check "-Open ($style) shows the message box for code 3, and ends with 0" ($isShown -and $open.WaitForExit(3000) -and $open.ExitCode -eq 0 -and @(Get-Starts 'engine run').Count -eq 0)
  }
  Set-Check 'launcher' '0 1'
  $open = Start-Process -PassThru -Wait "$package\bin\asb-tray.exe" '-Open'
  Check '-Open shows nothing for another code' ($open.ExitCode -eq 0)

  $none = & "$package\bin\asb-tray.exe" --probe | Out-String
  Check "--probe with no GTK in PATH gives null: $($none.Trim())" ($none.Trim() -ceq '{"gtk":null,"adw":null,"glib":null,"trayHost":null}' -or (Get-Command libgtk-4-1.dll -ErrorAction Ignore))
  $path = $env:PATH
  $env:PATH = "C:\msys64\ucrt64\bin;$path"
  $versions = & "$package\bin\asb-tray.exe" --probe | Out-String
  $env:PATH = $path
  Check "--probe with MSYS2 gives the versions: $($versions.Trim())" ($versions -match '"gtk":\[4,\d+,\d+\],"adw":\[1,\d+,\d+\],"glib":\[2,\d+,\d+\]')
} finally {
  Set-Text $savedText
  Stop-All
  Start-Sleep 1
  Remove-Item -Recurse -Force $folder
}
