# Exercises temporary native execution-state leases in this process's user
# session. Does not change the installed app, power plans, or private clipboard.
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'This smoke check requires Windows.'
}
$displaySessionId = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
if ($displaySessionId -eq 0) {
    throw 'Run this smoke check in the signed-in desktop session, not as a Session 0 service.'
}
$displayRepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
Push-Location $displayRepoRoot
try {
    Write-Host "[session-display] Native acquire, watchdog expiry, reacquire and cleanup in session $displaySessionId"
    cargo test --locked -p platform-windows --lib runtime::tests::session_display_worker_expires_real_assertion_while_async_host_is_blocked -- --ignored --exact --nocapture
    if ($LASTEXITCODE -ne 0) { throw "Native session display check failed ($LASTEXITCODE)." }
    Write-Host '[session-display] Passed native request lifecycle. Physical display behavior on the peer still requires two-PC testing.'
} finally {
    Pop-Location
}
