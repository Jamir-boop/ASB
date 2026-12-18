# ASB console input helper (Windows; PowerShell 7, or Windows PowerShell 5.1 when pwsh is missing). One run types keys into the
# console of one live agent process (a MiniMax Code session in Windows Terminal), and only after the visible console window shows
# the expected lines. It reads the screen only for that check: it never prints, logs, or stores screen text.
#
# Input: one UTF-8 JSON object on stdin (never in argv or in a file):
#   { "pid": <agent PID>, "startTicks": "<CreationDate.ToFileTimeUtc() of that PID>",
#     "expect": { "lines": [<regex of one whole row, or null for up to 12 other rows>, ...], "region": "bottom", "absent": [<regex>, ...],
#                 "cutOf": { "text": "<text without whitespace>", "min": <count> } (optional) },
#     "keys": [ { "text": "<one line>" } | { "key": "enter" | "escape" } | { "check": <expect>, "done": <expect> (optional) } ... ] }
# Rows are the visible window only (no scrollback), each with its trailing spaces removed. The `lines` match consecutive rows, and
# with region "bottom" the last row of the block is the last visible row that matches the last pattern. No visible row may match an
# `absent` pattern. With `cutOf`, a match whose group `cut` took part must show a start of that text: the group without whitespace
# and frame borders has at least `min` characters, fewer than the text, and the text starts with it. A `check` item waits (up to
# 3 s) until its expect matches before the next keys. When its `done` expect matches first, the run types no more keys and ends as
# complete with after "gone" (the agent took the keys before that step).
# Output: one JSON line { "ok", "reason", "typed", "complete", "after" }. typed: a key went out. complete: all keys went out. after:
# "gone" (the last matched expect no longer matches), "same" (it matches, and the screen did not change), or "changed".
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$script:typed = $false
$script:complete = $false
$output = [Console]::Out

function Send-Result([bool]$ok, [string]$reason, $after = $null) {
  $output.WriteLine((@{ ok = $ok; reason = $reason; typed = $script:typed; complete = $script:complete; after = $after } | ConvertTo-Json -Compress))
  $output.Flush()
  exit 0
}

try {
  $reader = New-Object IO.StreamReader([Console]::OpenStandardInput(), (New-Object Text.UTF8Encoding($false)))
  $request = $reader.ReadToEnd() | ConvertFrom-Json
} catch { Send-Result $false 'input' }

$targetPid = $request.pid
$startTicks = [string]$request.startTicks
if (-not ($targetPid -is [int] -or $targetPid -is [long]) -or $targetPid -le 1 -or $targetPid -gt 4294967295 -or $startTicks -notmatch '^\d{1,20}$') {
  Send-Result $false 'input'
}

function New-Regex([string]$pattern) {
  New-Object Text.RegularExpressions.Regex($pattern, [Text.RegularExpressions.RegexOptions]::CultureInvariant, [TimeSpan]::FromSeconds(2))
}

# An expect as one regex over the screen text, and its absent regexes.
function New-Expect($expect) {
  $lines = @($expect.lines)
  if ($lines.Count -eq 0 -or $null -eq $lines[-1]) { throw 'An expect needs lines that end with a row pattern.' }
  $parts = foreach ($line in $lines) { if ($null -eq $line) { '(?:[^\n]*\n){0,12}?' } else { '(?:' + [string]$line + ')\n' } }
  $pattern = '(?m)^' + ($parts -join '')
  if ([string]$expect.region -eq 'bottom') { $pattern += '(?![\s\S]*^(?:' + [string]$lines[-1] + ')$)' }
  @{ block = (New-Regex $pattern); cutOf = $expect.cutOf
    absent = @(@($expect.absent) | Where-Object { $null -ne $_ } | ForEach-Object { New-Regex ('(?m)^(?:' + [string]$_ + ')$') }) }
}

# 'match', 'blocked' (an absent pattern matched), or 'no-match'.
function Test-Expect($compiled, [string]$screen) {
  try {
    foreach ($absent in $compiled.absent) { if ($absent.IsMatch($screen)) { return 'blocked' } }
    $found = $compiled.block.Match($screen)
    if ($found.Success -and $compiled.cutOf -and $found.Groups['cut'].Success) {
      $shown = $found.Groups['cut'].Value -replace '[\s\u2502]+', ''
      $text = [string]$compiled.cutOf.text
      if ($shown.Length -ge [int]$compiled.cutOf.min -and $shown.Length -lt $text.Length -and $text.StartsWith($shown, [StringComparison]::Ordinal)) { return 'match' }
      return 'no-match'
    }
    if ($found.Success) { return 'match' }
  } catch { }
  return 'no-match'
}

$keys = New-Object Collections.ArrayList
try {
  $first = New-Expect $request.expect
  foreach ($item in @($request.keys)) {
    if ($null -ne $item.check) { [void]$keys.Add(@{ check = (New-Expect $item.check); done = $(if ($null -ne $item.done) { New-Expect $item.done } else { $null }) }) }
    elseif ($item.key -eq 'enter') { [void]$keys.Add(@{ text = "`r" }) }
    elseif ($item.key -eq 'escape') { [void]$keys.Add(@{ text = [string][char]27 }) }
    elseif ($item.text -is [string] -and $item.text.Length -gt 0 -and $item.text -notmatch '[\x00-\x1f\x7f]') { [void]$keys.Add(@{ text = $item.text }) }
    else { throw 'Bad key item.' }
  }
  if ($keys.Count -eq 0 -or $keys[$keys.Count - 1].check) { throw 'The keys must end with a key.' }
} catch { Send-Result $false 'input' }

# The start time first: a reused PID gets no keys.
try {
  $process = Get-CimInstance Win32_Process -Filter "ProcessId=$targetPid"
  if (-not $process -or [string]$process.CreationDate.ToFileTimeUtc() -ne $startTicks) { Send-Result $false 'start-time' }
} catch { Send-Result $false 'start-time' }

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class AsbConsoleInput {
  [StructLayout(LayoutKind.Explicit, CharSet = CharSet.Unicode)]
  public struct INPUT_RECORD {
    [FieldOffset(0)] public ushort EventType;
    [FieldOffset(4)] public int bKeyDown;
    [FieldOffset(8)] public ushort wRepeatCount;
    [FieldOffset(10)] public ushort wVirtualKeyCode;
    [FieldOffset(12)] public ushort wVirtualScanCode;
    [FieldOffset(14)] public char UnicodeChar;
    [FieldOffset(16)] public uint dwControlKeyState;
  }
  [StructLayout(LayoutKind.Sequential)] public struct COORD { public short X, Y; }
  [StructLayout(LayoutKind.Sequential)] public struct SMALL_RECT { public short Left, Top, Right, Bottom; }
  [StructLayout(LayoutKind.Sequential)] public struct CSBI { public COORD dwSize, dwCursorPosition; public ushort wAttributes; public SMALL_RECT srWindow; public COORD dwMaximumWindowSize; }
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool FreeConsole();
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool AttachConsole(uint pid);
  [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr sa, uint disposition, uint flags, IntPtr template);
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool WriteConsoleInputW(IntPtr h, INPUT_RECORD[] records, uint count, out uint written);
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetConsoleScreenBufferInfo(IntPtr h, out CSBI info);
  // CharSet.Unicode is required: without it the char[] is marshaled as ANSI and the call corrupts the heap.
  [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool ReadConsoleOutputCharacterW(IntPtr h, [Out] char[] buffer, uint length, COORD start, out uint read);
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool CloseHandle(IntPtr h);
  [DllImport("user32.dll")] static extern short VkKeyScanW(char c);
  static IntPtr input = IntPtr.Zero, output = IntPtr.Zero;
  static readonly IntPtr INVALID = new IntPtr(-1);

  // 0 when attached; else the Win32 error (5: another session, for example a service in session 0).
  public static int Attach(uint pid) {
    FreeConsole();
    if (!AttachConsole(pid)) return Marshal.GetLastWin32Error();
    input = CreateFileW("CONIN$", 0xC0000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero);
    output = CreateFileW("CONOUT$", 0xC0000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero);
    return input == INVALID || output == INVALID ? -1 : 0;
  }

  public static void Detach() {
    if (input != INVALID && input != IntPtr.Zero) CloseHandle(input);
    if (output != INVALID && output != IntPtr.Zero) CloseHandle(output);
    FreeConsole();
  }

  // The buffer and the visible window, or "" when it cannot be read.
  public static string Size() {
    CSBI i;
    if (!GetConsoleScreenBufferInfo(output, out i)) return "";
    return string.Format("{0}x{1}:{2},{3},{4},{5}", i.dwSize.X, i.dwSize.Y, i.srWindow.Left, i.srWindow.Top, i.srWindow.Right, i.srWindow.Bottom);
  }

  // The rows of the visible window, each without trailing spaces and with a newline, or null when it cannot be read.
  public static string Screen() {
    CSBI i;
    if (!GetConsoleScreenBufferInfo(output, out i)) return null;
    int width = i.srWindow.Right - i.srWindow.Left + 1;
    if (width <= 0) return null;
    var buffer = new char[width];
    var text = new StringBuilder();
    for (short y = i.srWindow.Top; y <= i.srWindow.Bottom; y++) {
      uint read;
      if (!ReadConsoleOutputCharacterW(output, buffer, (uint)width, new COORD { X = i.srWindow.Left, Y = y }, out read)) return null;
      text.Append(new string(buffer, 0, (int)read).TrimEnd(' ')).Append('\n');
    }
    return text.ToString();
  }

  static void Key(List<INPUT_RECORD> list, ushort vk, ushort scan, char ch) {
    foreach (int down in new[] { 1, 0 })
      list.Add(new INPUT_RECORD { EventType = 1, bKeyDown = down, wRepeatCount = 1, wVirtualKeyCode = vk, wVirtualScanCode = scan, UnicodeChar = ch });
  }

  // One key down and up per UTF-16 unit; CR is Enter and ESC is Escape. True when every record went in.
  public static bool Write(string text) {
    var list = new List<INPUT_RECORD>();
    foreach (char c in text) {
      if (c == '\r') Key(list, 0x0D, 0x1C, '\r');
      else if (c == (char)27) Key(list, 0x1B, 0x01, (char)27);
      else { short k = VkKeyScanW(c); Key(list, k == -1 ? (ushort)0 : (ushort)(k & 0xFF), 0, c); }
    }
    for (int at = 0; at < list.Count; at += 256) {
      var chunk = list.GetRange(at, Math.Min(256, list.Count - at)).ToArray();
      uint written;
      if (!WriteConsoleInputW(input, chunk, (uint)chunk.Length, out written) || written != chunk.Length) return false;
    }
    return true;
  }
}
'@

$attached = [AsbConsoleInput]::Attach([uint32]$targetPid)
if ($attached -ne 0) { Send-Result $false 'attach' }
try {
  $size = [AsbConsoleInput]::Size()
  $screen = [AsbConsoleInput]::Screen()
  if (-not $size -or $null -eq $screen) { Send-Result $false 'read' }
  $state = Test-Expect $first $screen
  if ($state -ne 'match') { Send-Result $false $state }
  $last = $first
  $lastScreen = $screen
  foreach ($item in $keys) {
    if ($item.check) {
      $deadline = [DateTime]::UtcNow.AddMilliseconds(3000)
      $matched = $false
      do {
        Start-Sleep -Milliseconds 200
        if ([AsbConsoleInput]::Size() -ne $size) { Send-Result $false 'resized' }
        $screen = [AsbConsoleInput]::Screen()
        if ($null -ne $screen -and (Test-Expect $item.check $screen) -eq 'match') { $matched = $true }
        elseif ($null -ne $screen -and $item.done -and (Test-Expect $item.done $screen) -eq 'match') {
          $script:complete = $true
          Send-Result $true '' 'gone'
        }
      } until ($matched -or [DateTime]::UtcNow -gt $deadline)
      if (-not $matched) { Send-Result $false 'check' }
      $last = $item.check
      $lastScreen = $screen
      continue
    }
    # The window must keep the size of the read that matched, so the keys reach the prompt that the check saw.
    if ([AsbConsoleInput]::Size() -ne $size) { Send-Result $false 'resized' }
    $script:typed = $true
    if (-not [AsbConsoleInput]::Write($item.text)) { Send-Result $false 'write' }
  }
  $script:complete = $true
  $after = 'same'
  $deadline = [DateTime]::UtcNow.AddMilliseconds(1500)
  do {
    Start-Sleep -Milliseconds 300
    $screen = [AsbConsoleInput]::Screen()
    if ($null -eq $screen) { Send-Result $false 'read' }
    $after = if ((Test-Expect $last $screen) -ne 'match') { 'gone' } elseif ($screen -ceq $lastScreen) { 'same' } else { 'changed' }
  } until ($after -eq 'gone' -or [DateTime]::UtcNow -gt $deadline)
  if ([AsbConsoleInput]::Size() -ne $size) { Send-Result $false 'resized' $after }
  Send-Result ($after -eq 'gone') '' $after
} finally { [AsbConsoleInput]::Detach() }
