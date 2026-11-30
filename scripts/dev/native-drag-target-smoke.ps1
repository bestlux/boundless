# Explicit native OLE target test. A temporary window accepts only a per-run
# private marker format. No files, text, images or clipboard contents are offered,
# and no system input is injected. The production receiver loop owns the drag.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$HelperPath,
    [Parameter(Mandatory = $true)][string]$OutputPath,
    [switch]$Cancel
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$program = (Resolve-Path -LiteralPath $HelperPath).Path
$reportPath = [IO.Path]::GetFullPath($OutputPath)
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT -or
    [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) {
    throw 'Run this explicit native check in the signed-in Windows desktop session.'
}
if ([IO.Path]::GetFileName($program) -notmatch '^platform_windows-[0-9a-f]+\.exe$') {
    throw 'HelperPath must identify the freshly built platform-windows libtest executable.'
}
# The target uses the Windows PowerShell WinForms runtime, with an STA pump.
if ($PSVersionTable.PSEdition -ne 'Desktop' -or
    [Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') {
    $hostArguments = @('-NoProfile', '-Sta', '-ExecutionPolicy', 'Bypass', '-File', $PSCommandPath, '-HelperPath', $program, '-OutputPath', $reportPath)
    if ($Cancel) { $hostArguments += '-Cancel' }
    & "$env:SystemRoot/System32/WindowsPowerShell/v1.0/powershell.exe" @hostArguments
    if ($LASTEXITCODE -ne 0) { throw "Native target fixture failed ($LASTEXITCODE)." }
    return
}
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
if (-not ('BoundlessMarkerDropTarget' -as [type])) {
Add-Type -ReferencedAssemblies System.Windows.Forms, System.Drawing -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;
public sealed class BoundlessMarkerDropTarget : Form {
    [DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out Point point);
    [DllImport("user32.dll")] public static extern bool GetPhysicalCursorPos(out Point point);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
    public readonly List<string> Observations = new List<string>();
    public int EnterCount, OverCount, LeaveCount, DropCount;
    public bool MarkerReceived;
    private readonly string format;
    protected override bool ShowWithoutActivation { get { return true; } }
    protected override CreateParams CreateParams {
        get { var value = base.CreateParams; value.ExStyle |= 0x08000000; return value; }
    }
    public BoundlessMarkerDropTarget(string markerFormat) {
        format = markerFormat;
        FormBorderStyle = FormBorderStyle.FixedToolWindow;
        ShowInTaskbar = false;
        TopMost = true;
        Text = "Boundless native drop check - synthetic marker only";
        BackColor = Color.LightGray;
        StartPosition = FormStartPosition.Manual;
        AllowDrop = true;
        DragEnter += (sender, e) => {
            bool marker = e.Data.GetDataPresent(format);
            EnterCount++;
            Observations.Add("enter marker=" + marker + " x=" + e.X + " y=" + e.Y);
            e.Effect = marker ? DragDropEffects.Copy : DragDropEffects.None;
        };
        DragOver += (sender, e) => { OverCount++; e.Effect = DragDropEffects.Copy; };
        DragLeave += (sender, e) => { LeaveCount++; Observations.Add("leave"); };
        DragDrop += (sender, e) => {
            DropCount++;
            var stream = e.Data.GetData(format) as MemoryStream;
            MarkerReceived = stream != null && stream.Length == 16 &&
                Encoding.ASCII.GetString(stream.ToArray()) == "BoundlessTarget!";
            Observations.Add("drop marker=" + MarkerReceived);
            e.Effect = MarkerReceived ? DragDropEffects.Copy : DragDropEffects.None;
        };
    }
}
'@
}
foreach ($key in @(1, 2, 4, 5, 6)) {
    if (([BoundlessMarkerDropTarget]::GetAsyncKeyState($key) -band 0x8000) -ne 0) {
        throw 'A mouse button is held; refusing to begin the native fixture.'
    }
}
$point = [Drawing.Point]::new(0, 0)
if (-not [BoundlessMarkerDropTarget]::GetCursorPos([ref]$point)) {
    throw 'The fixture requires the current input desktop.'
}
$physicalStart = [Drawing.Point]::new(0, 0)
if (-not [BoundlessMarkerDropTarget]::GetPhysicalCursorPos([ref]$physicalStart)) {
    throw 'The fixture could not read the physical pointer position.'
}
$formatId = [guid]::NewGuid().ToString()
$target = [BoundlessMarkerDropTarget]::new('BoundlessNativeTargetFixture-' + $formatId)
$startInfo = [Diagnostics.ProcessStartInfo]::new()
$startInfo.FileName = $program
$startInfo.Arguments = '--quiet --ignored --exact shell_drag::target_fixture::receiver_for_native_target_fixture --nocapture'
$startInfo.EnvironmentVariables['BOUNDLESS_NATIVE_TARGET_FIXTURE'] = '1'
$startInfo.EnvironmentVariables['BOUNDLESS_NATIVE_TARGET_FIXTURE_FORMAT'] = $formatId
$startInfo.UseShellExecute = $false
$startInfo.CreateNoWindow = $true
$startInfo.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
$startInfo.RedirectStandardInput = $true
$startInfo.RedirectStandardOutput = $true
$startInfo.RedirectStandardError = $true
$process = [Diagnostics.Process]::new()
$process.StartInfo = $startInfo
$processStarted = $false
$prepared = $false
$started = $false
$phaseStartMs = $null
$movedAway = $false
$movedBack = $false
$finished = $false
$dropped = $false
$cancelled = $false
$milestones = [Collections.Generic.List[object]]::new()
$watch = [Diagnostics.Stopwatch]::StartNew()
$stderr = ''
$exitCode = $null
$targetStartBounds = $null
$targetMonitorBounds = $null
$targetDpi = $null
try {
    $target.Bounds = [Drawing.Rectangle]::new($point.X - 150, $point.Y - 100, 300, 200)
    $originalLeft = $target.Left
    $target.Show()
    [Windows.Forms.Application]::DoEvents()
    $targetStartBounds = $target.Bounds.ToString()
    $targetMonitorBounds = [Windows.Forms.Screen]::FromPoint($point).Bounds.ToString()
    $targetDpi = [BoundlessMarkerDropTarget]::GetDpiForWindow($target.Handle)
    if (-not $process.Start()) { throw 'Could not start the native fixture helper.' }
    $processStarted = $true
    $errors = $process.StandardError.ReadToEndAsync()
    $bootstrap = @{
        version = 1; id = [guid]::NewGuid().ToString(); lifetime_ms = 5000
        path = (Join-Path ([IO.Path]::GetTempPath()) 'boundless-marker-only-no-file')
    }
    $process.StandardInput.WriteLine(($bootstrap | ConvertTo-Json -Compress))
    $process.StandardInput.Flush()
    $reply = $process.StandardOutput.ReadLineAsync()
    while ($watch.ElapsedMilliseconds -lt 6000) {
        [Windows.Forms.Application]::DoEvents()
        if ($reply.IsCompleted) {
            $line = $reply.GetAwaiter().GetResult()
            if ($null -eq $line) { break }
            # --quiet libtest also writes a header/result; only protocol frames
            # drive authority. They come from this exact child over private pipes.
            if ($line -ceq '"Prepared"') { $prepared = $true }
            elseif ($line -ceq '"Started"' -and -not $started) {
                $started = $true
                $phaseStartMs = $watch.ElapsedMilliseconds
            }
            elseif ($line.StartsWith('{"Finished":')) {
                $finished = $true
                $dropped = $line -ceq '{"Finished":"Dropped"}'
                $cancelled = $line -ceq '{"Finished":"Cancelled"}'
            }
            if ($line -ceq '"Prepared"' -or $line -ceq '"Started"' -or $finished) {
                $milestones.Add([ordered]@{ ms = $watch.ElapsedMilliseconds; reply = $line })
            }
            if ($finished) { break }
            $reply = $process.StandardOutput.ReadLineAsync()
        }
        # A clean helper can exit before we consume its already-written final
        # frame. Drain that pipe before interpreting process exit as a failure.
        if ($process.HasExited) {
            $null = $reply.Wait(100)
            continue
        }
        # Measure target movement and terminal authority from native startup.
        # Cold process startup must not collapse separate OLE pump phases.
        $phaseElapsedMs = if ($started) { $watch.ElapsedMilliseconds - $phaseStartMs } else { -1 }
        if ($phaseElapsedMs -ge 400 -and -not $movedAway) {
            $target.Left = $originalLeft + 400
            $movedAway = $true
        }
        if ($phaseElapsedMs -ge 900 -and -not $movedBack) {
            $target.Left = $originalLeft
            $movedBack = $true
        }
        $pulse = @{
            authorized = $prepared; lease_ms = 500
            cancelled = ($Cancel -and $phaseElapsedMs -ge 1400)
            released = (-not $Cancel -and $phaseElapsedMs -ge 1400)
        }
        $process.StandardInput.WriteLine(($pulse | ConvertTo-Json -Compress))
        $process.StandardInput.Flush()
        Start-Sleep -Milliseconds 15
    }
}
finally {
    if ($processStarted) {
        if ($finished) { $null = $process.WaitForExit(500) }
        if (-not $process.HasExited) {
            try {
                $process.StandardInput.WriteLine('{"authorized":false,"lease_ms":0,"released":false,"cancelled":true}')
                $process.StandardInput.Flush()
                $process.StandardInput.Close()
            } catch { }
            if (-not $process.WaitForExit(1000)) { $process.Kill(); $process.WaitForExit() }
        }
        $exitCode = $process.ExitCode
        $stderr = $errors.GetAwaiter().GetResult()
    }
    $process.Dispose()
    $target.Close()
    $target.Dispose()
}
$physicalEnd = [Drawing.Point]::new(0, 0)
$physicalEndAvailable = [BoundlessMarkerDropTarget]::GetPhysicalCursorPos([ref]$physicalEnd)
$result = [ordered]@{
    helper = $program; sha256 = (Get-FileHash -LiteralPath $program -Algorithm SHA256).Hash
    prepared = $prepared; started = $started; finished = $finished; dropped = $dropped
    cancel_requested = $Cancel.IsPresent; cancelled = $cancelled
    enter_count = $target.EnterCount; over_count = $target.OverCount
    leave_count = $target.LeaveCount; drop_count = $target.DropCount
    marker_received = $target.MarkerReceived; private_marker_only = $true
    physical_pointer_start = @{ x = $physicalStart.X; y = $physicalStart.Y }
    physical_pointer_end = @{ x = $physicalEnd.X; y = $physicalEnd.Y; available = $physicalEndAvailable }
    target_start_bounds = $targetStartBounds; target_monitor_bounds = $targetMonitorBounds
    target_window_dpi = $targetDpi
    input_injected = $false; elapsed_ms = $watch.ElapsedMilliseconds; exit_code = $exitCode
    milestones = @($milestones.ToArray()); target_events = @($target.Observations.ToArray())
    stderr = $stderr
}
$result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportPath -Encoding utf8
$result | ConvertTo-Json -Depth 5
$terminalValid = if ($Cancel) {
    $cancelled -and -not $dropped -and $target.DropCount -eq 0 -and -not $target.MarkerReceived
} else {
    $dropped -and $target.MarkerReceived -and $target.DropCount -eq 1
}
if (-not $started -or -not $terminalValid -or $target.EnterCount -lt 2 -or
    $target.OverCount -lt 1 -or $target.LeaveCount -lt 1) {
    throw 'Native target tracking/drop failed. Moving the pointer outside the fixture can invalidate this interactive check.'
}
