# Clipboard sharing on Windows

Waking the clipboard brokers cut median copy-to-apply latency from **203 to 16 ms for text** and **235 to 18 ms for a 128 KiB PNG** on the final build. All 128 copies arrived once at the intended receiver with the original bytes.

| Final build, 32 copies per format per mode | Polling median | Wake median | Polling p95 | Wake p95 |
| --- | ---: | ---: | ---: | ---: |
| 151-byte text | 203.45 ms | 16.24 ms | 375.00 ms | 16.93 ms |
| 131,288-byte PNG | 235.12 ms | 18.08 ms | 362.38 ms | 33.19 ms |

The source picked up a copy within 0.36 ms at p95 with wake enabled. With polling, source pickup p95 was 171.64 ms for text and 205.33 ms for PNG. The two brokers together made 21.12 clipboard RPCs/s with polling and 29.03 with wake over the offered workload. These counts include preflight, delivery and readiness calls.

Most remaining delay is after the source read. The peer transport schedules ordinary bulk flushes on a 16 ms interval, making enqueue-to-wire time a candidate for separate measurement. This benchmark measures the combined delivery path. [Transport tuning](../../crates/peer-transport/src/lib.rs) · [Session scheduling](../../crates/daemon/src/network/session.rs)

## Measurement

The Windows release benchmark times a synthetic local copy until the same bytes are available at the receiving clipboard callback. Each endpoint runs the production tray clipboard worker, a verified local named pipe and the daemon's control-plane handler. Two daemon instances exchange the copy over authenticated loopback TLS. The synthetic clipboard supplies the source sequence, local notification and guarded destination write. Physical network delay, Windows clipboard rendering, and the destination application's Ctrl+V handling are outside this measurement. [Benchmark source](../../crates/tray/src/clipboard_broker_benchmark.rs)

Each trial runs polling, wake, wake, polling on the same executable. Both modes enforce the new sharing checks and retain the 200 ms recovery poll. Wake also responds to the source's copy notification and the receiver daemon's queued-work notification. Each block uses 32 scheduled copies, alternating direction and rotating text and a chunked, 256 × 128 PNG through both directions. The two phase offsets between broker starts are 43 and 131 ms. Every sample checks destination, byte equality and ordering. A final quiet window checks for duplicate writes.

Two earlier trials exercised the same text and image workloads before a change to how the writer commits a mixed clipboard-and-file batch. Across those trials (64 copies per format per mode), median text latency fell from 201.88 to 16.32 ms and median PNG latency fell from 190.50 to 18.11 ms. The individual wake p95s were 31.64 and 16.73 ms for text, and 32.40 and 33.61 ms for PNG. All 256 samples reached the correct destination.

The final release test executable had SHA-256 `e5ad4ed4a70212ef11282e96de50198d848bf1ff6459218198be69d5ef7fb9fe`. Raw final and earlier samples are local artifacts in `artifacts/performance/clipboard-wake-2026-12-02/` under `broker-ab-final.json`, `broker-ab-1.json` and `broker-ab-2.json`.

## Toggle behavior

A separate Windows test changes **Share clipboard** through the local control API with both paired brokers running. It copies a distinct value while disabled and watches for reads and remote writes across three polling intervals. Re-enabling establishes a sequence baseline, and a fresh copy is then eligible for delivery. Copies already on a Windows clipboard stay there when sharing is disabled. [Integration test](../../crates/tray/src/clipboard_broker_benchmark.rs)

An already-authorized Windows read may finish for its approved sequence. The tray checks that sequence while it has the clipboard open. The daemon rejects observations from a prior sharing generation, even if sharing was switched off and back on before submission. The outbound writer drops revoked queued sends and retries while preserving independent explicit file transfers. [Broker architecture](../architecture/user-session-input-broker.md) · [Transport ownership](../architecture/network-v1.md)

Windows workspace validation passed on Rust 1.100.0 with 912 tests passing and 12 ignored by default. The release-mode named-pipe toggle test passed separately. The Windows listener test registered a real listener and delivered a posted change message. This account could not create a private window station for an isolated application copy. The extended two-node smoke passed, including image chunks, explicit file transfer and recovery after reconnect. Formatting and strict workspace Clippy passed.

## Reproduce

Run from the checkout in an interactive Windows session. The fixture uses private named pipes, temporary identities and synthetic clipboards. Run each latency trial while other builds and tests are idle.

```powershell
cargo test --locked --release -p boundless-tray --bin boundlesstray clipboard_toggle_named_pipe_privacy -- --ignored --nocapture
$reports = New-Item -ItemType Directory -Force artifacts/performance/clipboard-wake
$env:BOUNDLESS_CLIPBOARD_BENCH_REPORT = Join-Path $reports.FullName ("run-{0}.json" -f [guid]::NewGuid())
cargo test --locked --release -p boundless-tray --bin boundlesstray clipboard_wake_named_pipe_benchmark -- --ignored --nocapture
```
