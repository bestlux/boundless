# Windows receiver-wake prototype

**5.2.4 is the two-PC daily-use baseline.** The maintainer installed the same private package on both Windows PCs and reported that cursor movement felt smooth and substantially faster than the previous build. The physical observation was qualitative. Comparative MWB timings, handoff and escape counts by direction, and endurance remain open.

Across two optimized local runs, waking the tray when its service queued input reduced p95 receiver delay from 44.50 to 0.44 ms after idle and from 19.31 to 0.38 ms during motion bursts. The prototype used 3.37 times as many local input RPCs over this workload. [Original investigation](input-path-comparison-2026-11-30.md) · [Broker design](../architecture/user-session-input-broker.md)

## What ran

The Windows release test hosted the production service handler and tray-side receiver components in one process on a private, current-user-accessible named pipe. Windows supplied the caller identity for the normal broker attach. The producer submitted relative motion through the daemon's incoming route. The receiver used the normal gRPC exchange, frame decoder, batch acceptance, apply dispatcher and exact acknowledgment. The callback that ordinarily invokes native input recorded the time and verified the events. The benchmark bypassed physical capture, the peer network, and the installed tray's other desktop work. Native insertion, screen presentation and emergency escape require desktop testing. [Benchmark source](../../crates/tray/src/input_broker_wake_benchmark.rs)

Each run alternated polling, wake, wake, polling on the same executable. Each block started with one quiet second, then submitted 64 bursts of 16 motion samples spaced 8 ms apart, with a numbered wheel marker at the end of every burst. Planned intervals between bursts ranged from 90 to 136 ms. Latency started at actual receiver-route entry and ended at entry to the tray apply callback on the same monotonic clock. Each contributing motion retained its own arrival time even when multiple motions merged into one frame.

| Receiver measurement | Polling p95 | Wake p95 | Polling p99 | Wake p99 |
| --- | ---: | ---: | ---: | ---: |
| First movement after idle, 256 per policy | 44.499 ms | 0.437 ms | 46.202 ms | 0.498 ms |
| Remaining movements in each burst, 3,840 per policy | 19.314 ms | 0.377 ms | 30.879 ms | 0.436 ms |
| Arrival through the exchange confirming the receipt, all 4,096 per policy | 41.755 ms | 12.515 ms | 54.090 ms | 23.235 ms |

The individual runs gave wake p95s of 0.437 and 0.435 ms for first movement and 0.369 and 0.386 ms during bursts. Both policies preserved total displacement, marker order and receipt coverage for all 4,096 motions and 256 wheel markers per policy. Wake received 4,096 advancing readiness responses with zero wait failures. The longest intervals between distinct apply callbacks inside each burst stayed below 33.34 ms under both policies. Polling could still delay the first movement by more than 40 ms. Visible cursor stalls were outside this measurement.

## Cost

| Combined across four blocks per policy | Polling | Wake |
| --- | ---: | ---: |
| Normal input exchanges | 2,674 | 4,897 |
| Readiness RPCs received by the service | 0 | 4,116 |
| Combined input RPCs per second | 42.0 | 141.5 |
| Applied frames after coalescing | 2,088 | 4,096 |
| Process CPU time over roughly 64 seconds | 1.73 s | 2.16 s |

The test process used an average of 2.72% and 3.39% of one core, respectively. This includes the synthetic producer, service, tray-side code and recording callback. Individual block CPU readings varied. Every initial quiet second had 22 ordinary exchanges. Wake added four readiness requests in each of those windows. The process CPU counter recorded zero in both arms during those short quiet windows, so they provide no useful idle CPU comparison.

## Safety and compatibility

The new RPC returns an attachment-local generation. The tray still needs an accepted ordinary exchange before it can apply input. A single pending wait survives heartbeat ticks. Admission and completion both require the fresh attached process and token. Waiting cannot renew the lease. Pause, replacement and detach close the attachment's wake channel. Native backpressure keeps the ordinary retry cadence. An unsupported capability or failed wait leaves the tray polling. The same revision-9 clients and peer protocol remain compatible. [Tray scheduler](../../crates/tray/src/input_broker_wake.rs) · [Daemon relay](../../crates/daemon/src/state/input_broker.rs)

Workspace tests passed on Windows with Rust 1.100.0 (895 passed, 10 ignored). The ignored receiver benchmark ran twice separately. Formatting, release builds of the tray and daemon, and the local two-node connectivity, reconnect and payload smoke test passed. Strict workspace Clippy passed on Rust 1.94.0, the toolchain used for the private installation's qualification. The Rust 1.100.0 quick gate stopped at pre-existing clipboard chunk-iterator warnings. A full advisory pass identified those and a pre-existing dashboard numeric-literal warning. Strict Clippy also passed on 1.100.0 with only those two lint classes exempted for that run.

## Reproduce

Run from the checkout on Windows in an interactive user session. The benchmark creates a private pipe and scratch state and never invokes native input. To retain raw observations, choose a fresh output filename for each run.

```powershell
$reportDir = New-Item -ItemType Directory -Force artifacts/performance/receiver-wake
$env:BOUNDLESS_BROKER_BENCH_REPORT = Join-Path $reportDir.FullName "run-$([guid]::NewGuid()).json"
cargo test --locked --release -p boundless-tray --bin boundlesstray receiver_wake_named_pipe_benchmark -- --ignored --nocapture
```

These runs used Windows build 26300, Rust 1.100.0 and release test executable SHA-256 `b41bca5a45261cc46f04732e4ddb62e36a5128d915166b7e4d2edc5a248213fc`. The raw reports are local artifacts under `artifacts/performance/receiver-wake-2026-11-30/`. The two-PC test should compare input-to-screen timing against Mouse Without Borders, exercise handoff and emergency escape in both directions, and measure CPU for the actual tray and service.

## Two-PC test package

The private Windows x64 package uses version **5.2.4** so it upgrades the earlier private 5.2.3 installation. Implementation commit `562f91e` and packaging commit `1deca82` differ only in changelog and version metadata. The installer ZIP is in `artifacts/local-packages/5.2.4-receiver-wake/`. Its SHA-256 is `ce9b3e8f5bf7fa9573fcb0f02f2e44183800af84cc4a0850e9ba6a01cfd1a175`. Extract the same ZIP on both PCs and run `Install.cmd` from the intended user's desktop. [Two-PC comparison card](receiver-wake-two-pc.txt)

During integration, the hosted Windows runner successfully upgraded 5.1.0 and repaired the candidate, then hit MSI error 1722 when the helper attempted to remove administrator-input consent on uninstall. The integrated installer delegates removal of that registry key to Windows Installer. The private ZIP above predates the correction. [Integration PR](https://github.com/bestlux/boundless/pull/161)
