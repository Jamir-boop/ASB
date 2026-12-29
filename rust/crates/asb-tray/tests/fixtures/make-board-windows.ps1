# Writes board-windows.json: what scripts/asb-tray.ps1 of ASB 1.26.0 does for lists of events. The script itself runs, with made-up classes in place of
# Windows Forms and of the processes. PowerShell 7 on Linux can run it:
# ASB_BASELINE=<folder of ASB 1.26.0> pwsh -NoProfile -File make-board-windows.ps1
$ErrorActionPreference = 'Stop'

Add-Type -IgnoreWarnings -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;

public static class Run {
  public static List<string> Log;
  public static string[][] Events;
  public static bool StartFails, ClipboardFails, EngineStays;
  public static long Ticks;
  // The status 0 is no reply.
  public static int Status;
  public static string Body;
  public static System.Windows.Forms.Timer Timer;
  public static void Reset(string[][] events) {
    Log = new List<string>(); Events = events; StartFails = ClipboardFails = EngineStays = false; Ticks = 638000000000000000; Timer = null;
    FakeProcess.All.Clear(); FakeProcess.Pending.Clear();
  }
  // As WinForms: an error of a handler does not end the program.
  static void Try(Action work) { try { work(); } catch (Exception) { } }
  static void Reply(string[] item) { Status = int.Parse(item[1]); Body = item[2]; }
  public static void Drive() {
    foreach (var item in Events) {
      if (Log.Count > 0 && Log[Log.Count - 1] == "stop") return;
      var icon = System.Windows.Forms.NotifyIcon.Last;
      switch (item[0]) {
        case "start fails": StartFails = item[1] == "1"; break;
        case "clipboard fails": ClipboardFails = item[1] == "1"; break;
        case "engine stays": EngineStays = item[1] == "1"; break;
        case "time": Ticks += long.Parse(item[1]); break;
        case "left": case "right": Reply(item); Try(() => icon.Click(item[0] == "left")); break;
        // The number of a process: 0 is the last one, 1 the one before it.
        case "ends": FakeProcess.End(int.Parse(item[1]), int.Parse(item[2])); break;
        case "event": Try(FakeProcess.Deliver); break;
        case "timer": if (Timer != null) Try(Timer.Fire); break;
        default: Reply(item); Try(() => icon.ContextMenuStrip.Items.Select(item[0])); break;
      }
    }
  }
}

public class FakeProcess {
  public static List<FakeProcess> All = new List<FakeProcess>();
  public static Queue<FakeProcess> Pending = new Queue<FakeProcess>();
  int number, code; bool ended, raised, watched;
  public object SynchronizingObject;
  public event EventHandler Exited;
  public static FakeProcess Start(ProcessStartInfo info) {
    var isEngine = info.Arguments.EndsWith("\" engine run");
    string window, log;
    info.Environment.TryGetValue("ASB_OPEN_WINDOW", out window);
    info.Environment.TryGetValue("ASB_ENGINE_LOG", out log);
    if (isEngine != (log == "1") || info.UseShellExecute || !info.CreateNoWindow) throw new Exception("start");
    Run.Log.Add("start " + (isEngine ? "engine" : "launcher " + window).Trim());
    if (Run.StartFails) throw new Exception("no program");
    var process = new FakeProcess { number = All.Count + 1 };
    All.Add(process);
    return process;
  }
  public static void End(int back, int code) {
    if (back >= All.Count) return;
    var process = All[All.Count - 1 - back];
    if (process.ended) return;
    process.ended = true; process.code = code;
    if (process.watched) Pending.Enqueue(process);
  }
  public static void Deliver() { if (Pending.Count > 0) Pending.Dequeue().Raise(); }
  // .NET raises Exited one time. A read of HasExited on the thread of the tray raises it in that read.
  void Raise() { if (raised) return; raised = true; if (Exited != null) Exited(this, EventArgs.Empty); }
  public bool HasExited { get { if (ended && watched) Raise(); return ended; } }
  public int ExitCode { get { if (!ended) throw new InvalidOperationException(); return code; } }
  public bool EnableRaisingEvents { set { Run.Log.Add("watch " + number); watched = true; if (ended) Pending.Enqueue(this); } get { return watched; } }
  public bool WaitForExit(int limit) {
    Run.Log.Add("wait " + number + " " + limit);
    if (!ended && !Run.EngineStays) { ended = true; code = 0; }
    if (ended && watched) Raise();
    return ended;
  }
  public void Kill() { Run.Log.Add("kill " + number); }
}

public class FakeIcon {
  public static FakeIcon FromFile(string file) { return new FakeIcon(); }
  public IntPtr GetHicon() { return IntPtr.Zero; }
  public static FakeIcon FromHandle(IntPtr icon) { return new FakeIcon(); }
}
namespace System.Windows.Forms {
  public enum ToolTipIcon { None, Info, Warning, Error }
  public enum MouseButtons { None, Left, Right }
  public class MouseEventArgs : EventArgs { public MouseButtons Button; }
  public class Control { public IntPtr Handle; }
  public class Application { public static void Run() { global::Run.Drive(); } public static void ExitThread() { global::Run.Log.Add("stop"); } }
  public class Timer {
    public int Interval; public event EventHandler Tick;
    public void Start() { global::Run.Log.Add("stop later " + Interval); global::Run.Timer = this; }
    public void Stop() { global::Run.Timer = null; }
    public void Fire() { Tick(this, EventArgs.Empty); }
  }
  public class ToolStripSeparator { }
  public class Item { public string Text; public event EventHandler Click; public void Select() { Click(this, EventArgs.Empty); } }
  public class Items {
    List<Item> items = new List<Item>();
    public Item Add(string text) { var item = new Item { Text = text }; items.Add(item); return item; }
    public int Add(ToolStripSeparator separator) { items.Add(new Item()); return items.Count - 1; }
    public void Select(string text) { items.Find(item => item.Text == text).Select(); }
    public string[] Texts() { return items.ConvertAll(item => item.Text).ToArray(); }
  }
  public class ContextMenuStrip { public Items Items = new Items(); }
  public class NotifyIcon {
    public static NotifyIcon Last;
    public NotifyIcon() { Last = this; }
    public object Icon; public string Text; public ContextMenuStrip ContextMenuStrip;
    public event EventHandler<MouseEventArgs> MouseClick;
    bool visible;
    public bool Visible { get { return visible; } set { visible = value; global::Run.Log.Add(value ? "show " + Text : "hide"); } }
    public void Dispose() { }
    public void Click(bool isLeft) { MouseClick(this, new MouseEventArgs { Button = isLeft ? MouseButtons.Left : MouseButtons.Right }); }
    public void ShowBalloonTip(int time, string title, string text, ToolTipIcon icon) {
      if (string.IsNullOrEmpty(text)) throw new ArgumentException("text");
      global::Run.Log.Add("balloon " + time + " " + title + " " + icon + " " + text);
    }
  }
}
'@

# Windows PowerShell 5.1, and Invoke-RestMethod in each version, give a list as one object. PowerShell 7 does it with -NoEnumerate.
function ConvertFrom-Json([Parameter(ValueFromPipeline)][string]$Text) {
  process { Microsoft.PowerShell.Utility\ConvertFrom-Json -InputObject $Text -NoEnumerate }
}
$token = '0' * 64
function Invoke-RestMethod($Method, $Uri, $Headers, $ContentType, $Body, $TimeoutSec) {
  $base = 'http://127.0.0.1:4321'
  if ("$Method $ContentType $TimeoutSec" -cne 'Post application/json 10' -or $Headers.'X-ASB-Source-Token' -cne $token -or $Headers.Origin -cne $base) { throw 'request' }
  [Run]::Log.Add('post ' + ([string]$Uri).Substring($base.Length) + ' ' + $Body)
  if ([Run]::Status -eq 200) {
    try { return [Run]::Body | ConvertFrom-Json } catch { return [Run]::Body }
  }
  $record = [System.Management.Automation.ErrorRecord]::new([Exception]::new('refused'), 'refused', 'InvalidOperation', $null)
  if ([Run]::Status -and [Run]::Body) { $record.ErrorDetails = [System.Management.Automation.ErrorDetails]::new([Run]::Body) }
  throw $record
}
# As in Windows PowerShell 5.1: no value or an empty list clears the clipboard, and an empty text is an error.
function Set-Clipboard([string[]]$Value) {
  if ($Value.Count -and -not ($Value -join "`r`n")) { throw 'empty' }
  [Run]::Log.Add($(if (-not $Value.Count) { 'clear clipboard' } else { 'clipboard ' + ($Value -join "`r`n") }))
  if ([Run]::ClipboardFails) { throw 'clipboard' }
}
function Get-Date { [datetime]::new([Run]::Ticks) }

$folder = Join-Path ([IO.Path]::GetTempPath()) ('asb-tray-' + [guid]::NewGuid())
[void](New-Item -ItemType Directory -Path (Join-Path $folder 'asb/run'), (Join-Path $folder 'root/scripts'))
$env:LOCALAPPDATA = $folder
Remove-Item Env:ASB_OPEN_WINDOW, Env:ASB_ENGINE_LOG -ErrorAction Ignore
[IO.File]::WriteAllText((Join-Path $folder 'asb/run/service.json'), (ConvertTo-Json @{ schema = 1; pid = 1; port = 4321; sourceToken = $token }))
$node = Join-Path $folder 'node.exe'
[IO.File]::WriteAllText($node, '')
$script = [IO.File]::ReadAllText((Join-Path $env:ASB_BASELINE 'scripts/asb-tray.ps1'))
$file = Join-Path $folder 'root/scripts/asb-tray.ps1'
foreach ($change in @('[System.Diagnostics.Process]::Start(', '[FakeProcess]::Start('), @('Add-Type -AssemblyName System.Windows.Forms, System.Drawing', ''),
  @('[System.Drawing.Bitmap]', '[FakeIcon]'), @('[System.Drawing.Icon]', '[FakeIcon]'), @("'Local\ASB-tray'", "'asb-tray-$PID'")) {
  if (-not $script.Contains($change[0])) { throw $change[0] }
  $script = $script.Replace($change[0], $change[1])
}
[IO.File]::WriteAllText($file, $script)

function Play([string[][]]$events) {
  [Run]::Reset($events)
  & $file $node
  , @([Run]::Log)
}

$shown = 'true', 'false', '1', '0', '1.0', '2', '"true"', '"TRUE"', '"1"', '""', 'null', '{}', '[]', '[true]', '[false]', '[false,1]', '[true,true]', '[[true]]'
$bodies = @($shown | ForEach-Object { "{`"shown`":$_}" }) + '{"Shown":true}', '{"shown":"x"}', '{}', 'x', '', '"shown"', 'null', '3'
$links = '{"uri":"asb://pair?x=1"}', '{"uri":"asb://\u00e9\ud83d\ude00"}', '{"URI":"a"}', '{"uri":""}', '{"uri":null}', '{"uri":7}', '{}', 'x', '', '"uri"'
$errors = '{"error":"Phone access is off."}', '{"Error":"b"}', '{"error":""}', '{"error":null}', '{"error":false}', '{}', 'x', '', '"error"', '[]', 'null'

$cases = [System.Collections.Generic.List[object]]::new()
foreach ($body in $bodies) { $cases.Add([string[][]](, @('Open ASB', '200', $body))) }
foreach ($body in $links) { $cases.Add([string[][]](, @('Copy phone pairing link', '200', $body))) }
foreach ($body in $errors) { $cases.Add([string[][]](, @('Copy phone pairing link', '409', $body))) }

# Values of another web server on the port of the engine. NAME is the property.
$values = 'true', 'false', '7', '0', '1', '-3', '1.5', '0.0', '1e2', '1e400', 'null', '"0"', '""', '{"message":"x"}', '{}', '{"a":{"b":1},"c":[1],"d":null,"e":false,"f":1.5}',
  '["a","b"]', '["a"]', '[]', '[""]', '[0]', '[1]', '[null]', '[null,null]', '[false,true]', '[{}]', '[{"a":1},{"b":2}]', '[[]]', '[[],[]]', '[[0]]', '[["a","b"],"c"]', '[["a",["b"]],null]'
$replies = @($values | ForEach-Object { "{`"NAME`":$_}"; "[{`"NAME`":$_}]"; "[{`"NAME`":$_},{`"x`":1},[{`"NAME`":`"z`"}]]" }) + '[{"x":1}]', '[{"x":1},{"x":2}]', '[{"x":1},1]',
  '[1e400,{"NAME":"x"},"NAME",null,true]', '[[],{"NAME":"x"}]', '[[[{"NAME":true}]]]', '[[{"NAME":["a","b"]},{"NAME":"c"}],{"NAME":[["d","e"]]}]', '[[1],[2]]', '[[]]', '[null,null]'
foreach ($body in $replies) {
  $cases.Add([string[][]](, @('Messages', '200', $body.Replace('NAME', 'shown'))))
  $cases.Add([string[][]](, @('Copy phone pairing link', '200', $body.Replace('NAME', 'uri'))))
  $cases.Add([string[][]](, @('Copy phone pairing link', '500', $body.Replace('NAME', 'error'))))
}

$random = [Random]::new(17)
function Pick($list) { $list[$random.Next($list.Count)] }
for ($number = 0; $number -lt 300; $number++) {
  $events = [System.Collections.Generic.List[string[]]]::new()
  for ($count = $random.Next(4, 40); $count -gt 0; $count--) {
    switch ($random.Next(20)) {
      { $_ -le 5 } { $events.Add(@((Pick ('Open ASB', 'Messages', 'Usage', 'left', 'right')), (Pick ('0', '200', '200', '403')), (Pick ('{"shown":true}', '{"shown":false}', 'x')))) }
      6 { $events.Add(@('Copy phone pairing link', '200', (Pick $links))) }
      7 { $events.Add(@('Copy phone pairing link', (Pick ('0', '409', '500')), (Pick $errors))) }
      8 { $events.Add(@((Pick ('start fails', 'clipboard fails', 'engine stays')), (Pick ('0', '0', '1')))) }
      9 { $events.Add(@('time', (Pick ('5999999999', '6000000000', '6000000001', '-36000000000', '3000000000')))) }
      10 { $events.Add(@('timer')) }
      11 { if ($random.Next(3) -eq 0) { $events.Add(@('Quit ASB', (Pick ('0', '200')), '{}')) } }
      { $_ -in 12, 13 } { $events.Add(@('event')) }
      default {
        $events.Add(@('ends', (Pick ('0', '0', '1', '2')), (Pick ('1', '1', '3', '3', '-1', '-1073741819', '1', '0'))))
        if ($random.Next(4)) { $events.Add(@('event')) }
      }
    }
  }
  $cases.Add($events.ToArray())
}
# Repeated failures: the time between them is at and beside the limit.
foreach ($step in '0', '1199999999', '1200000000', '1200000001', '1500000000', '6000000000') {
  $events = foreach ($number in 1..12) { , @('ends', '0', '1'); , @('event'); , @('time', $step) }
  $cases.Add([string[][]](@($events) + , @('timer')))
}

$rows = foreach ($case in $cases) { , @($case, (Play $case)) }
$output = @{ menu = [System.Windows.Forms.NotifyIcon]::Last.ContextMenuStrip.Items.Texts(); cases = $rows }
[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'board-windows.json'), (ConvertTo-Json -Compress -Depth 9 $output) + "`n")
Remove-Item -Recurse -LiteralPath $folder
"$($cases.Count) cases"
