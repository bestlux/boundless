# One-way input recovery — 2026-09-09

Status: user-reported recovery through the existing receiver controls. The
original startup trigger remains unconfirmed; no application patch was made.

## Symptom and recovery

After restarting both PCs and closing Mouse Without Borders, the user could
control A from B. Moving from A toward B engaged the handoff, but B showed no
pointer movement. A was verified as private 5.2.3; B was reported as 5.2.2.

The user then selected **Home → Pause input → Resume input on B** and confirmed
that A-to-B control worked. This strongly supports a problem in B's receiver
input-session recovery state. B's requested diagnostic output was unavailable,
so the exact authorization/injection state and the event that triggered it are
not established.

## Evidence

- A's five installed executable hashes matched its package and all 22 installer
  doctor checks passed. Its daemon, broker and administrator injector were
  healthy, its trusted peer was connected, and its layout was preserved.
- A logged Left handoffs with applied input locking and Right returns to local.
  These establish local handoff behavior, without independently proving receipt
  or injection on B.
- Normal input implementation and peer protocol had no changes between the
  inspected 5.2.2 and 5.2.3 source revisions. The version difference alone did
  not explain the symptom.
- The recovery workflow in `crates/tray/src/dashboard/task_runner.rs` waits for
  pause cleanup and explicitly switches input sharing off then on. The actual
  re-enable clears the receiver's automatic-claim quarantine. A normal
  reconnect or edge crossing does not perform this recovery.
- A recorded `delivery_uncertain_reset` rejections for incoming B-to-A input.
  They show that this failure state occurred on A, but cannot establish the
  corresponding state on B. A remained healthy after the recovery report.

## Diagnostic limitation and remaining work

The 512-entry transport event ring can fill with unaggregated diagnostic events.
At capacity with no Activity event retained, `peer-transport/src/lib.rs` rejects
new Activity events, including input transmission and injection summaries.
A's snapshot contained 476 blocked-owner events plus other diagnostics. Empty
filtered input-frame telemetry therefore could not prove transmission stopped.
This source-confirmed retention defect remains unfixed.

Evidence is preserved under `artifacts/input-one-way-2026-09-09/`, including the
redacted diagnostic bundle, event snapshots and investigation notes. Future
recurrence should capture B's receiver state before recovery to establish the
trigger and determine the permanent correction. The successful recovery does
not qualify drag-staging behavior or other pending two-PC workflows.
