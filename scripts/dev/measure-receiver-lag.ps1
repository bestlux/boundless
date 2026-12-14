# Run on the receiving Windows PC with a single connected Boundless peer.
# Polls timing summaries only. The router check uses the interface carrying
# the Boundless socket, which can differ from the default route on a VPN.
param(
    [ValidateRange(1, 120)]
    [int]$Seconds = 30,
    [string]$CliPath = (Join-Path $env:ProgramFiles 'Boundless\boundlessctl.exe')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-BoundlessReceiverTiming {
    $json = & $CliPath --json transport events --kind input_broker_inject_dispatched --limit 1 2>$null
    if ($LASTEXITCODE -ne 0) { throw 'Could not read local Boundless transport events.' }
    $events = ($json | ConvertFrom-Json).events
    if ($events.Count -eq 0) { return }
    $detail = $events[0].detail
    if ($detail -match '\bsequence=(\d+)\b.*\breceive_to_dispatch_ms=(\d+)\b') {
        # The daemon coalesces each event kind. Count a given snapshot only once.
        [pscustomobject]@{
            Key = "$($events[0].timestamp)/$($Matches[1])"
            Milliseconds = [long]$Matches[2]
        }
    }
}

function Get-BoundlessLatencySummary([string]$Stage, [long[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $n = $sorted.Count
    [pscustomobject]@{
        Stage = $Stage
        Samples = $n
        MedianMs = $(if ($n) { $sorted[[math]::Ceiling($n * 0.50) - 1] })
        P95Ms = $(if ($n) { $sorted[[math]::Ceiling($n * 0.95) - 1] })
        MaxMs = $(if ($n) { $sorted[-1] })
    }
}

$service = Get-Process -Name boundless-service
$socket = @(Get-NetTCPConnection -State Established -OwningProcess $service.Id)
if ($socket.Count -ne 1) { throw 'Run with exactly one connected Boundless peer.' }
$local = [System.Net.IPAddress]::Parse($socket[0].LocalAddress)
if ($local.IsIPv4MappedToIPv6) { $local = $local.MapToIPv4() }
$index = (Get-NetIPAddress -IPAddress $local.ToString()).InterfaceIndex
$route = Get-NetRoute -InterfaceIndex $index -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue |
    Where-Object { $_.NextHop -ne '0.0.0.0' } | Sort-Object RouteMetric | Select-Object -First 1
if (!$route) { Write-Warning 'No IPv4 gateway on the Boundless interface. Sampling receiver only.' }

$last = Get-BoundlessReceiverTiming
$dispatch = [System.Collections.Generic.List[long]]::new()
$router = [System.Collections.Generic.List[long]]::new()
$misses = 0
$ping = [System.Net.NetworkInformation.Ping]::new()
Write-Host "Move in circles on this PC using the other PC's mouse for $Seconds seconds."
$clock = [System.Diagnostics.Stopwatch]::StartNew()
try {
    while ($clock.Elapsed.TotalSeconds -lt $Seconds) {
        if ($route) { $pending = $ping.SendPingAsync([string]$route.NextHop, 250) }
        $current = Get-BoundlessReceiverTiming
        if ($current -and (!$last -or $current.Key -ne $last.Key)) {
            $dispatch.Add($current.Milliseconds)
            $last = $current
        }
        if ($route) {
            try {
                $reply = $pending.GetAwaiter().GetResult()
                if ($reply.Status -eq 'Success') { $router.Add($reply.RoundtripTime) }
                else { $misses++ }
            } catch { $misses++ }
        }
        Start-Sleep -Milliseconds 100
    }
} finally {
    $ping.Dispose()
}

if ($route) {
    Write-Host "Router checks without a reply within 250 ms = $misses"
    Get-BoundlessLatencySummary 'Router round trip' $router.ToArray()
}
Get-BoundlessLatencySummary 'Receive to broker dispatch' $dispatch.ToArray()
if (!$dispatch.Count) { Write-Warning 'No new receiver dispatch samples. No latency conclusion is possible.' }
