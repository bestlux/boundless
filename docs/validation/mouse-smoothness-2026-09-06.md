# Remote mouse feel investigation — 2026-09-06

The user reports smoother motion with Mouse Without Borders and an unusually
immediate, possibly faster feel with Boundless. This is a subjective observation;
pointer accuracy, gain and physical presentation timing have not been measured.

## Current evidence

Installed implementation `69c4fa9` and desktop candidate `867a9eb` have the same
motion capture, injection and polling mechanics. September 4–5 work measured
transport/CPU cost and fixed input recovery; it did not qualify physical mouse
smoothness.

The receiving tray sleeps 8 ms after an active exchange but 40 ms immediately
after an empty one. Its `capture_active` flag describes the local outgoing
capture target, so receiving remote input alone does not keep that flag true.
An empty poll between arrivals can therefore introduce a 40 ms receive gap.
The implementation has no recent-input grace period. At installed `69c4fa9`,
the scheduling branch is `crates/tray/src/input_broker.rs:2057` and the capture
flag is `crates/daemon/src/state/input_broker_ops.rs:750`.

Both the capture pump and receiving queue combine adjacent relative mouse
movements. Accumulated samples can become one larger injected step. Windows
documents that raw mouse input bypasses Control Panel mouse-speed processing,
while relative `MOUSEINPUT` is subject to the receiver's speed and threshold
settings. Aggregation can consequently change acceleration behavior as well
as visible cadence. The magnitude on these PCs is unknown.

Sources: [Microsoft RAWMOUSE](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-rawmouse)
and [Microsoft MOUSEINPUT](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-mouseinput).
Current official Mouse Without Borders source supports both normalized absolute
and relative motion paths, so its selected mode must be checked before treating
the two pipelines as equivalent:
[Event.cs](https://github.com/microsoft/PowerToys/blob/main/src/modules/MouseWithoutBorders/App/Core/Event.cs)
and [InputSimulation.cs](https://github.com/microsoft/PowerToys/blob/main/src/modules/MouseWithoutBorders/App/Class/InputSimulation.cs).

## Isolated processing benchmark

An optimized pure in-memory broker benchmark at clean `867a9eb` ran 10,000
iterations of 64 frames / 192 events. Exactly one opt-in test passed, with 434
filtered out. It did not start native hooks, inject input, access the clipboard,
run the installed application or measure network/display timing.

| Operation | p95 | p99 |
| --- | ---: | ---: |
| Stage and acknowledge | 6.8 µs | 9.0 µs |
| Process-loss release recovery | 6.5 µs | 12.1 µs |

These results reproduce the earlier approximately 6.6 µs processing result.
They support investigating delivery timing rather than attributing the feel to
CPU bookkeeping cost. Test executable SHA256:
`263ba69924db84ef388f31cd0e5a1c2637c7d664d36dd8524c7edb3509741108`.

## Recommended next experiment

First measure receive/inject intervals and merged movement sizes during slow
diagonals, circles and abrupt stops. Record DPI, polling rate, display refresh,
pointer speed/acceleration and MWB mode on both PCs. Existing sampled transport
events cannot establish every-frame cadence, and coalesced frames retain the
newest timestamp rather than each original sample's time.

Evaluate a short recent-input grace period or explicit receiving-session
scheduling against that baseline. Keep motion scaling separate so a cadence
change does not conceal a gain mismatch. Add smoothing only if measurement and
the physical comparison justify its added latency. No smoothing, pointer
settings or scheduling behavior was changed during this investigation.
