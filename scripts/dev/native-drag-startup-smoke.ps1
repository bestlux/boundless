# Explicit interactive-desktop check using the production helper and a synthetic
# file. It never authorizes a drop, injects input, changes the clipboard, or
# contacts the installed daemon. A temporary native drag cursor may appear.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$HelperPath,
    [Parameter(Mandatory = $true)][string]$OutputPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT -or
    [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) {
    throw 'Run this check in the signed-in Windows desktop session.'
}
if (-not ('DragStartupDesktop' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class DragStartupDesktop {
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X; public int Y; }
    [DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT point);
}
'@
}
foreach ($key in @(1, 2, 4, 5, 6)) {
    if (([DragStartupDesktop]::GetAsyncKeyState($key) -band 0x8000) -ne 0) { throw 'A physical mouse button is held; refusing to start the probe.' }
}
$program = (Resolve-Path -LiteralPath $HelperPath).Path
$foreground = [DragStartupDesktop]::GetForegroundWindow()
[uint32]$foregroundPid = 0
$foregroundThread = [DragStartupDesktop]::GetWindowThreadProcessId($foreground, [ref]$foregroundPid)
$cursor = [DragStartupDesktop+POINT]::new()
$cursorAvailable = [DragStartupDesktop]::GetCursorPos([ref]$cursor)
$fixtureDirectory = Join-Path ([IO.Path]::GetTempPath()) ('boundless-native-start-' + [guid]::NewGuid())
[IO.Directory]::CreateDirectory($fixtureDirectory) | Out-Null
$fixturePath = Join-Path $fixtureDirectory 'cancel-only-fixture.txt'
[IO.File]::WriteAllText($fixturePath, 'Boundless startup probe. Drop is never authorized.')
$startInfo = [Diagnostics.ProcessStartInfo]::new()
$startInfo.FileName = $program
$startInfo.Arguments = '--boundless-shell-drag-helper'
$startInfo.UseShellExecute = $false
$startInfo.CreateNoWindow = $true
$startInfo.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
$startInfo.RedirectStandardInput = $true
$startInfo.RedirectStandardOutput = $true
$startInfo.RedirectStandardError = $true
$process = [Diagnostics.Process]::new()
$process.StartInfo = $startInfo
$milestones = [Collections.Generic.List[object]]::new()
$prepared = $false
$started = $false
$watch = [Diagnostics.Stopwatch]::StartNew()
$exitCode = $null
$stderr = ''
$processStarted = $false
try {
    if (-not $process.Start()) { throw 'Native helper did not start.' }
    $processStarted = $true
    $errors = $process.StandardError.ReadToEndAsync()
    $bootstrap = @{ version = 1; id = [guid]::NewGuid().ToString(); path = $fixturePath; lifetime_ms = 5000 }
    $process.StandardInput.WriteLine(($bootstrap | ConvertTo-Json -Compress))
    $process.StandardInput.Flush()
    $reply = $process.StandardOutput.ReadLineAsync()
    while ($watch.ElapsedMilliseconds -lt 3500 -and -not $process.HasExited) {
        if ($reply.IsCompleted) {
            $line = $reply.GetAwaiter().GetResult()
            if ($null -eq $line) { break }
            $milestones.Add([ordered]@{ ms = $watch.ElapsedMilliseconds; reply = $line })
            if ($line -ceq '"Prepared"') { $prepared = $true }
            if ($line -ceq '"Started"') { $started = $true; break }
            $reply = $process.StandardOutput.ReadLineAsync()
        }
        # No code path ever sets released=true, so IDropSource cannot return DROP.
        $pulse = @{ authorized = $prepared; lease_ms = 500; released = $false; cancelled = $false }
        $process.StandardInput.WriteLine(($pulse | ConvertTo-Json -Compress))
        $process.StandardInput.Flush()
        Start-Sleep -Milliseconds 20
    }
}
finally {
    if ($processStarted) {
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
    Remove-Item -LiteralPath $fixturePath
    Remove-Item -LiteralPath $fixtureDirectory
}
$result = [ordered]@{
    helper = $program
    sha256 = (Get-FileHash -LiteralPath $program -Algorithm SHA256).Hash
    foreground_pid = $foregroundPid
    foreground_thread = $foregroundThread
    cursor_available = $cursorAvailable
    prepared = $prepared
    started = $started
    elapsed_ms = $watch.ElapsedMilliseconds
    drop_authorized = $false
    input_injected = $false
    exit_code = $exitCode
    milestones = @($milestones.ToArray())
    stderr = $stderr
}
$result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutputPath -Encoding utf8
$result | ConvertTo-Json -Depth 5
if (-not $prepared) { throw 'Native preparation failed.' }
if (-not $started) { throw 'Native drag did not acknowledge startup without additional input.' }
