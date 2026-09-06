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
The second independent review and isolated extended smoke are pending.
