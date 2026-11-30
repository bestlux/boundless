# Desktop workflow review ledger — 2026-09-06

Review target: `git diff 69c4fa9 867a9eb`, with source context from the clean
validation checkout. Three read-only reviewers covered workflow/data flow,
privilege/authority and concurrency/lifetime. Root owns triage and fixes.

## Round 1

| ID | Priority | Finding and evidence at reviewed revision | Disposition |
| --- | --- | --- | --- |
| R1-1 | P1 | Capture activation empties projected edge zones; `shell_drag.rs:1727` unconditionally cancels the retained source drag on the resulting zone update. Independently confirmed by two reviewers. | Fixed: retain acknowledged source handoff while hiding admission windows; independently cancel when its configured edge/peer changes. Native state and daemon projection regressions added. |
| R1-2 | P1 | `shell_clipboard.rs:131` opens with NULL HWND before emptying/publishing the received file; Windows requires a valid clipboard owner for this write sequence. | Fixed: share the valid hidden clipboard owner with file publication. The native owner-window fixture passes; actual CF_HDROP publication still requires physical qualification. |
| R1-3 | P2 | A newer shell-file intent does not retire older outgoing/inbound image cursors; a late old image can overwrite the newly published file clipboard. `network/session.rs:694` omits the image retirement performed by text/image successors. | Fixed: serialize desktop observations, reject obsolete sequence reads, clear ordinary replay on file copy, retire inbound images on file intent, and retire older file publication on newer text/image intent. Late source opens retain their original sequence; native writes compare sequence under the clipboard lock. Source/replay and authenticated wire supersession regressions pass. |
| R1-4 | P1 | `shell_drag_ops.rs:460` accepts no input owner and does not bind start/drop to the current authorization generation, permitting native drag after ordinary input has been quarantined. | Fixed: positive current input ownership is required at Start; retain its generation for Drop and lease projection. Quarantine, no owner and a replacement generation cancel the drag. Regressions pass. |
| R1-5 | P2 | Rejected shell-file starts reserve incoming clipboard receipts until their 120-second expiry; `shell_file_ops.rs:248` filters by age without consulting collected failed transfers. Thirty-two rejected starts can occupy every slot. | Fixed: release peer-bound receipt capacity immediately on incoming admission failure and reconcile terminal transfers. Sixty-four rejected starts followed by a healthy admission pass. |
| R1-6 | P2 | Synchronous native file-clipboard work at `shell_file_broker.rs:259` can block the single-thread input supervisor during delayed Windows clipboard rendering. | Fixed: one process-wide outstanding native file read or clipboard write, with capacity retained until the native call returns. Async polling continues, broker loss revokes late publication, and a two-second deadline bounds authority. A blocked fake native call permits the same-thread timer, prevents reconnect accumulation and loses write authority; regression passes. |
| R1-7 | P2 | Ordinary edge probes can be emitted before the OLE thread admits a held drag; the gate at `input_broker.rs:1932` does not close the movement/DragEnter race. | Fixed: local held-left-button gestures suppress ordinary edge probes before OLE admission. Committed remote drag motion remains forwarded. Reordering regression passes. |

Native edge-window hit testing and real OLE targeting remain physical
qualification risks, not asserted source defects. Review did not establish a
new persistent-admin or display-lease defect.

## Integration validation follow-up

The initial integrated quick gate at `867a9eb` passed 856 tests (8 intentional
opt-in skips), formatting and workspace all-target Clippy. This did not detect
the native integration findings above.

The initial extended two-node smoke failed because it expected the old
58-byte BMP fixture while the new normalization emitted a 70-byte PNG. The
failure diagnostics showed receipt of the 70-byte image. More seriously, the
existing Windows smoke harness used the real desktop clipboard: it read the
current image into the temporary loopback daemons and subsequently replaced
the clipboard with synthetic test content. The user was told; both fixture
daemons exited. The previous clipboard was not restored. Subsequent smoke
runs must isolate native clipboard access before proceeding. This is a
validation defect to correct alongside the reviewed implementation. Source
inspection also confirmed native input capture/injection in that harness.

The shared smoke harness now forces process-local memory clipboard and noop
input backends. The two-node script verifies both modes before exercising
payloads. PNG fixtures retain their exact wire size; the chunking fixture uses
deterministic noisy pixels so compression cannot reduce it below the inline
limit. These checks validate protocol/state behavior, not native desktop IO.

## Fix validation

Workspace all-target Clippy passed with warnings denied in the exclusive root
target. Focused clipboard validation passed 54 daemon, 7 tray and 2 platform
tests; one opt-in memory profile was intentionally skipped. Focused shell
validation passed 11 daemon, 2 tray and 11 platform tests before the final
layout/source-open regressions were added. The subsequent full workspace run
passed 865 tests with 8 intentional opt-in skips, including those regressions.
The isolated quick gate at `e2cc642` reproduced 865 passing tests and 8 opt-in
skips. Extended two-node smoke passed connectivity, reconnect and text/image/
file payload transfer with memory clipboard and noop input. Explicit native
display-lease and private-desktop drag-helper lifecycle tests also passed.

## Round 2

Three fresh reviewers inspected `git diff 69c4fa9 e2cc642` in the clean
validation checkout. R1-1, R1-2, R1-4, R1-5 and R1-7 were verified. R1-3 and
R1-6 had additional native-boundary cases below.

| ID | Priority | Finding and evidence at reviewed revision | Disposition |
| --- | --- | --- | --- |
| R2-1 | P2 | An older image already dispatched to the native worker can publish after newer file admission; clearing its inflight identity makes its apply report unmatched, and the new file then mistakes that older write for a newer user copy. `clipboard_ops.rs:278-286`. | Fixed: retain one superseded apply identity, report exact before/after native sequences, and hold file publication until that apply is reconciled. Recognized older writes advance file expectations; a later user copy still fails the comparison. Lost/deferred replies release the barrier without advancing it. Four ordering cases pass. |
| R2-2 | P2 | A rejected newer copy retains the prior transfer's latest-outgoing identity, so its delayed Ready result overwrites the rejection. `shell_file_ops.rs:280-283`. | Fixed: invalidate readiness on every new clipboard sequence, including rejected attempts. Regression passes. |
| R2-3 | P2 | Native result polling checks the deadline before consuming an already-completed write; a slow RPC produces a false terminal failure after successful publication. `native_clipboard_job.rs:80-83`. | Fixed: consume a completed result before applying the pending-work deadline. Delayed-poll regression passes. |
| R2-4 | P2 | EmptyClipboard can block in the old owner's synchronous callback; publication continues using authority checked only before that call. File, text and image paths share the gap. `shell_clipboard.rs:147-150`, `clipboard_backend.rs:131-153`. | Fixed: explicit clear and a repeated authority check after it returns, followed by no-clear publication. Callback-revocation regression passes. Clearing already begun cannot be rolled back. |

The second-round Rust corrections passed 869 workspace tests (8 intentional
opt-in skips), workspace all-target Clippy with warnings denied, and formatting.
The subsequent stale shell-observation guard passed all 13 shell-file tests and
the same Clippy/format checks. The final integrated gate includes it.

## Packaging blocker discovered during validation

The installed PowerShell 7 helper SelfTest and release-readiness fixtures
passed. Windows PowerShell's helper SelfTest was blocked at the child monitor
launch with Access denied. Defender Operational events 1116/1117 at 14:16 and
14:17 local identify `Trojan:Win32/Commando.A!ml` for that compressed encoded
PowerShell monitor command. This is a real packaging gate failure; Defender
was not disabled or excluded. The correction in `f400bfb`, integrated as
`4ad7d53`, replaces both compressed executable-source launchers with readable
worker scripts. The elevated bootstrap copies into an admin-only stage and
verifies a hash anchored before source publication; process identity and live
guardian lifetime are preserved. Full packaging smoke passed in PowerShell
7.6.5 and Windows PowerShell 5.1.26100.9278. Defender remained enabled with zero
new detections and zero worker-directory leftovers during final validation.
A separate fresh privilege/lifetime reviewer found no P0–P2 defects and
verified failure exit 1 and reboot-required exit 3010 in both hosts. Actual UAC
and MSI installation remain untested; forced termination may leave inert scripts.

## Round 3

Two fresh reviewers inspected `git diff 69c4fa9 c9c3ba1`, concentrating on the
second-round corrections and their callers. This reaches the three-round cap;
the corrections below receive root verification rather than another Rust round.

| ID | Priority | Finding and evidence at reviewed revision | Disposition |
| --- | --- | --- | --- |
| R3-1 | P2 | A cached source/error observation at the pre-write sequence can still clear the retired native identity because the shell and accepted-local counters differ. `clipboard_ops.rs:253-274`. This is a two-PC ordering case. | Fixed: pin the shell source baseline when receiving remote file intent and advancing native write provenance; reject source side effects and late source-open completion at or before that baseline. Native recapture is also checked after apply-report reconciliation. The delayed unsupported-selection case passes. |
| R3-2 | P2 | A received file leaves the previous ordinary replay snapshot intact; a third peer reconnecting can receive the old image after file publication. `clipboard_ops.rs:279-292`. The reported remote-image scenario requires a third peer because its source is excluded from replay. | Fixed: file intent retires ordinary replay, queued cursors and stale echo/observation bookkeeping. A reconnect regression and a deliberate later copy of identical content both pass. |
| R3-3 | P2 | An RPC timeout discards a native file write that completed during the wait, causing a retry against its old clipboard sequence. `shell_file_broker.rs:345-359`. | Fixed: revoke pending authority on RPC failure while retaining the worker handle and publication identity through actual completion. Completed success remains reportable; pending revoked work cannot publish. Both completion orders pass. |

Focused final corrections passed all 14 shell-file tests and all 3 native-job
tests. The final Rust patch passed 871 workspace tests with 8 intentional opt-in
skips, workspace all-target Clippy with warnings denied, and formatting in the
exclusive root target. All 14 findings across three rounds are fixed; there was
no fourth Rust review, so this record does not claim clean-review convergence.
The clean isolated checkout at `4ad7d53` reproduced the 871/8 result through
the quick gate, then passed extended two-node smoke with native desktop IO
disabled. The private 5.2.0 release build, MSI/bundle contract checks and final
MSI consent-cleanup metadata verification also passed; see the main
[verification record](desktop-workflows-2026-09-06.md) for exact provenance.
