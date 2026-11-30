# Native drag target verification — 2026-09-06

Implementation `0a752bc`, including the target pump in `2728a8a`, addresses receiving-side target tracking after the [startup correction](drag-handoff-startup-2026-09-06.md). The native target regression fails with the old movement pump and passes with the correction. On 2026-09-07, the user confirmed the cross-PC Explorer drop was working after the 5.2.2 handoff.

## Installed 5.2.1 observations

The user reports that holding a file across A's edge now permits continued pointer movement on B. Releasing a small `provenance.json` over an open Explorer folder on B still leaves only the received file in `Downloads/Boundless`. The held cursor looked like a horizontal resize symbol. That appearance is a user observation; B's native callback log was unavailable.

A's installed CLI was verified as 5.2.1 with peer protocol 4.6.0 and a healthy local API during diagnosis. Its tray hash matched the private 5.2.1 package. Two matching file-transfer events completed and were followed by capture engagement. This establishes receipt and input progress, not native target selection or a completed Explorer drop.

## Reproduction and correction

The background receiver entered its native OLE drag and accepted the authenticated release, but the actual window under the pointer received no `DragEnter` or `DragOver`. Updating only the initial startup message's position did not resolve it; diagnostics also exposed coordinate mapping differences on this scaled desktop.

The existing 25 ms timer now samples the current pointer while an authorized remote drag continues. It converts that point to the helper's own OLE capture window coordinates and posts `WM_MOUSEMOVE` there with the source's held-left-button state and current Shift/Ctrl modifiers. An authenticated physical release selects `WM_LBUTTONUP`; cancellation and lease checks retain precedence. These private window messages do not move the system cursor, inject input, change global button state, or authorize a release.

The production receiver still constructs its normal file data object. A test-only factory supplies an isolated marker data object to that same receiver loop. Its sole format is named with a per-run UUID and contains 16 fixed bytes; it offers no files, images, text or clipboard contents. The ignored helper requires explicit opt-in before native work. The PowerShell harness temporarily places its own non-activating drop target under the current pointer, moves that window away and back, then requests either drop or cancellation. It never contacts the installed daemon.

## Mixed-monitor qualification follow-up

The first optimized package exposed an additional failure on the right-hand monitor. Both the optimized helper and the previously passing debug helper produced zero target events at a stationary pointer position of `(4421, 908)`. The harness and helper agreed on the target HWND under that pointer, and helper diagnostics agreed on current, physical, client and round-trip coordinates. This ruled out a release-only build failure and movement outside the test window.

The primary display uses 125% scaling; both side displays use 100%. The receiver helper exits through an early tray entry point, before normal UI/DPI initialization. A temporary experiment setting its thread to per-monitor V2 awareness before creating any receiver window produced two enters, over events, one leave and one marker drop at the same right-hand-monitor position.

The final correction scopes per-monitor V2 awareness to the receiver thread, before its role window and OLE initialization. It restores the previous context after those objects are destroyed. Failure to select the required awareness aborts receiver startup. This follows Microsoft's [thread DPI context contract](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setthreaddpiawarenesscontext) and [window creation/context behavior](https://learn.microsoft.com/en-us/windows/win32/hidpi/high-dpi-improvements-for-desktop-applications). Native drop and cancellation passed again with the final guard; the user had moved the pointer back to the primary display during those checks.

The harness now records physical pointer positions, initial target bounds, monitor bounds and the target window's DPI to make later environmental differences visible. The initial package in `artifacts/local-packages/5.2.2-drag-target/` is marked superseded in its provenance and was not delivered or installed. Only the final package identified below is the retest candidate.

## Validation

| Check | Result |
| --- | --- |
| Native target fixture with the old timer condition | Prepared and started, but zero enter/over/leave/drop events; expected regression failure |
| Corrected debug receiver, drop | Two enters, over events, one leave, exactly one drop containing the marker, `Finished: Dropped`, child exit 0 |
| Corrected debug receiver, cancellation | Two enters and leaves, over events, zero drops, no received marker, `Finished: Cancelled`, child exit 0 |
| Full quick gate, repeated after the DPI correction | 874 tests passed; 9 intentional opt-in skips; functional contracts, formatting and locked workspace all-target Clippy with warnings denied passed |
| Rebuilt private-desktop lifecycle fixture, repeated after the DPI correction | Passed bounded stall/lease expiry, EOF, malformed input and exact-child shutdown |
| Final packaged tray, cancel-only startup | Started at 266 ms; tray SHA-256 matches final package provenance |
| Final optimized marker helper | Drop: two enters, 30 overs, one leave, one valid marker drop; cancellation: two enters, 30 overs, two leaves, zero drops; child exit 0 in both cases |

The native regression was established by temporarily restoring only the old timer condition, building the marker helper, recording its expected failure, then restoring the final production code and rebuilding. No temporary diagnostic logging or forced-cancel production patches remain.

Read-only review found one P2 in the harness: movement and release times were measured from process launch, allowing slow native startup to collapse separate target phases. The correction measures those phases from the first `Started` response while retaining a separate overall timeout. Both native drop and cancellation passed again after that correction. The full gate was repeated after the subsequent DPI change.

A fresh second reviewer verified that correction and found no P0–P2 defects. The two-round target was `git diff 1ae2dc5 2728a8a` for the receiver, marker data object and native smoke script. Review inspected callers, private-pipe release authority, cancellation precedence, leases, COM ownership and helper cleanup.

The runtime-discovered DPI correction received a fresh final review of `git diff 2728a8a 0a752bc` for the platform manifest, receiver and smoke script. It found no P0–P2 defects and verified thread affinity, restoration/teardown order, early bootstrap placement and read-only fixture diagnostics. Per-monitor V2 requires Windows 10 version 1703 or later; qualification here used Windows 11.

Build the opt-in fixture and run the native check explicitly in the signed-in Windows desktop session:

```powershell
cargo test --locked -p platform-windows --lib --no-run
./scripts/dev/native-drag-target-smoke.ps1 `
  -HelperPath '<absolute path to the emitted platform_windows-HASH.exe>' `
  -OutputPath '<absolute path to a JSON report>'
```

Repeat with `-Cancel` to verify the cancellation path. Do not hold a mouse button or move the pointer out of the temporary target during this check.

Evidence in `artifacts/desktop-workflows/` includes `drag-drop-native-marker-baseline.json`, `drag-drop-native-regression.log`, `drag-drop-native-marker-reviewfix-drop.json`, `drag-drop-native-marker-reviewfix-cancel.json`, and `drag-drop-final-quick.log`. The quick log uses an absolute-path transcript and includes the complete test output. Debug marker helper SHA-256: `b3cbacb764c4e4c17b1c3dd6159399b52fb62676964714d90664a89d30cfd005`.

DPI follow-up evidence: `drag-target-5.2.2-release-drop.json`, `drag-target-5.2.2-debug-comparison.json`, `drag-target-5.2.2-position-probe.json`, `drag-target-helper-coordinates.json`, `drag-target-monitor-scales.json`, `drag-target-dpi-final-drop.json`, `drag-target-dpi-final-cancel.json`, `drag-target-dpi-final-quick.log`, and `drag-target-dpi-private-fixture.log`. Final debug marker helper SHA-256: `b5eae03de5a8696deaad5fe24097a5f97cfdce9524c1131c97101346c1175df0`. Temporary diagnostics and the raw experimental DPI call were removed before the final build.

Final optimized reports are `drag-target-5.2.2-final-release-startup.json`, `drag-target-5.2.2-final-release-drop.json` and `drag-target-5.2.2-final-release-cancel.json`. Optimized marker helper SHA-256: `bdf6160093777fefb4280b998e2676cb9d022de4801f4be30246e8a9212df8f5`. The marker helper uses the final source in the package checkout, while the startup probe uses the exact tray executable included in the installer.

## Physical verification

On 2026-09-07, in response to the request to install the matching package on B and retry dragging into its open Explorer folder, the user reported that it was working correctly. This closes the reported chosen-folder drop failure. The result is user-reported; B's binary identity, reverse-direction drag, collision handling and physical cancellation were not independently verified.

The requested verification procedure was to install the matching private 5.2.2 package on both PCs, keep B's trusted-peer file auto-accept enabled, drag one small regular file across the edge while holding the button, then move within B's open Explorer folder and release. Source preservation and Escape cancellation remain separate checks unless specifically reported.

In 5.2.2, `Downloads/Boundless` is still the receipt cache; its copy can remain after a successful native drop. The user subsequently reported this duplicate and its filename-collision side effect; the [temporary staging follow-up](drag-staging-2026-09-07.md) tracks their correction. Success for this target fix requires a copy at the chosen destination. The marker fixture qualifies native target tracking, drop and cancellation locally; it does not establish Explorer file-copy behavior on the second PC, every mixed-DPI layout, elevated target compatibility or slow-copy completion.

## Final private package

The retest package contains implementation `0a752bc86f7fff314630885e4509fcad57345cd5`. Package revision `7aeb220cd0e94828d3766ef4a82b03dd94540b55` differs from that source only in 22 version/changelog files. Peer protocol remains 4.6.0 and IPC revision remains 9. The package was initially delivered without installation; the subsequent local upgrade is recorded below. No push or publication was performed.

The locked optimized build passed for all five executables. MSI construction, MSI/binary versions, release consistency, exact ZIP entry/checksum validation and read-only MSI administrator-consent cleanup checks passed. The final ZIP contains the matching MSI and helper, `Install.cmd`, README and checksums; installation requires no package download.

Use `artifacts/local-packages/5.2.2-drag-target-final/`:

| Asset | Bytes | SHA-256 |
| --- | ---: | --- |
| `Boundless-5.2.2-windows-x64.zip` | 19,481,066 | `68f68499f5cc2db5045afa55a637d5ee5af4a65395a4e19e0a4964e408bf5065` |
| `Boundless-5.2.2-windows-x64.msi` | 19,677,184 | `7b2d1413fd392fd2aa719a65f8b7218d720ea23a380ed2db5777178c45af425a` |
| `Boundless-5.2.2-windows-x64-install.ps1` | 462,136 | `60115b1ba670b5a2ac2f26306568184f338e40c6bb32df904ccc55a55b6864fe` |

`provenance.json`, `SHA256SUMS.txt` and `msi-metadata-validation.json` accompany those assets. Final build logs are `drag-target-5.2.2-final-release-build.log` and `drag-target-5.2.2-final-package.log` under `artifacts/desktop-workflows/`.

## Local installed upgrade — 2026-09-07

On the user's instruction to continue, A was found still running 5.2.1. The matching 5.2.2 helper and MSI were rehashed against package provenance, then the helper was launched from the normal desktop user session. It completed its elevation/MSI flow with exit 0, stopped the old tray without force-killing it, and verified the service and replacement tray.

Fresh checks found one running service and one responsive installed tray, a healthy named-pipe API reporting daemon 5.2.2, and all five installed executable hashes matching the final package. `boundlessctl --json doctor --install` passed all 22 checks. The same trusted peer reconnected with unchanged identity, fingerprint and trust timestamp. Display keep-awake remained enabled and active; input was unlocked. The current layout places B to A's left. A pre-install JSON layout query was unsupported, so a before/after layout equality check was not established.

Evidence is under `artifacts/local-install/5.2.2-2026-09-07/`: `before.json`, `after.json` and `msi-upgrade.log`. Only A was upgraded by the agent in this continuation. The user subsequently confirmed the Explorer drop was working; B's exact installed binary identity was not independently checked.
