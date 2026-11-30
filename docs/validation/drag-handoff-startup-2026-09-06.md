# Native drag startup verification — 2026-09-06

Implementation `a340c4a` addresses a reproduced receiver startup wait. Native startup passes locally. The user subsequently confirmed held pointer movement on B with 5.2.1, while dropping into B's open Explorer folder still failed. See the [native target follow-up](drag-target-2026-09-06.md) for that separate reproduction and correction.

## Installed 5.2.0 observations

The user installed the matching private 5.2.0 build on both PCs and reported:

- Image copy works. The exact source/destination app pair was not recorded.
- File receipt initially failed with `shell receive unavailable`. Enabling the receiving PC's trusted-peer file auto-accept setting allowed the photo to arrive in `Downloads/Boundless`. The subsequent Explorer paste result was not separately recorded.
- Copying a file and crossing to B starts transfer before paste. That is the current preparation behavior; this fix does not change its trigger.
- Dragging a file to the edge also transfers it, but the cursor remains stuck on A while the button is held. Releasing permits ordinary cursor handoff. The expected held-file cursor and selectable drop target on B were absent.
- Tapping Shift on B's own keyboard during the stall did not unblock it. That observation did not establish whether the background OLE helper received the keyboard message.
- B is now staying awake, and administrator control is enabled on both PCs. This is a positive user observation, not a timed test of display lease expiry, battery policy, sign-in restoration, or consent revocation.

A's installed CLI reported version 5.2.0, peer protocol 4.6.0, a healthy named-pipe API and active elevated input support. Its file and input events showed file completion followed by capture engagement. Those events support progress past source OLE cancellation but do not expose B's exact first callback.

## Reproduction and correction

The source deliberately withholds remote motion until B reports that its native drag has started. B previously set `started` only inside `IDropSource::QueryContinueDrag`.

A direct COM regression established that `GiveFeedback` can acknowledge startup without a subsequent button/key change. The callback-only correction preserved session, authorization, lease, cancellation, and physical-release checks. However, a cancel-only probe on the actual input desktop still failed to receive `Started` within 3.5 seconds with either the installed helper or that initial correction. Temporary diagnostics established that the helper was authorized and had entered `DoDragDrop`, but neither callback ran.

Posting `WM_MOUSEMOVE` to the helper's own established thread queue immediately before `DoDragDrop` broke this wait. The instrumented probe then reached both callbacks and reported `Started` at 106 ms from launch. This message does not enter the system input stream, move the global cursor, alter button state, or authorize a drop. The final implementation also accepts authorized `GiveFeedback` as startup acknowledgment. All temporary diagnostic prints were removed.

Relevant contracts: [PostThreadMessage](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-postthreadmessagew), [DoDragDrop](https://learn.microsoft.com/en-us/windows/win32/api/ole2/nf-ole2-dodragdrop), and [QueryContinueDrag](https://learn.microsoft.com/en-us/windows/win32/api/oleidl/nf-oleidl-idropsource-querycontinuedrag). The observed initial wait is from the local reproduction; documentation alone did not establish it.

## Validation

| Check | Result |
| --- | --- |
| Direct COM callback-order regression | Fails on the original callback implementation; passes after the acknowledgment change |
| Callback denial matrix | Unauthorized, stale, expired, cancelled, shutting-down, escaped and prematurely released sessions do not gain startup/drop authority |
| Final `scripts/dev/test-suite.ps1 -Profile quick` | Passed functional measurement contracts, workspace formatting, locked workspace tests and all-target Clippy with warnings denied |
| Private-desktop helper fixture, rebuilt after the queue wake | Passed bounded lease expiry, EOF, malformed-input exit and exact-child shutdown; it does not qualify physical targeting |
| Actual input-desktop startup, final debug helper | Passed with `Started` at 96 ms in PowerShell 7 and 136 ms in Windows PowerShell 5.1; no physical button held and no injected input/drop authorization |
| Actual input-desktop startup, packaged 5.2.1 release helper | Passed with `Started` at 260 ms; its SHA-256 matches the package provenance |
| Independent final native review | Clean; inspected queue initialization, callbacks, coordinator release authority, watchdogs and smoke teardown |
| Test-isolation correction `e6c2194` | Original recovery failures depended on the installed helper's ownership marker. Controller-local synthetic probes preserve production defaults; focused recovery/controller/dashboard tests and independent review passed |

The reproducible native command is explicit because it briefly enters an OLE drag on the signed-in desktop:

```powershell
./scripts/dev/native-drag-startup-smoke.ps1 `
  -HelperPath '<absolute path to boundlesstray.exe>' `
  -OutputPath '<absolute path to a JSON report>'
```

It uses a synthetic temporary file, never sets `released=true`, cancels the exact child after startup or timeout, and refuses to start while a mouse button is held. It does not contact the installed daemon or use the clipboard. Reported helper exit code 2 is expected from deliberately closing its private control pipe during cancellation.

Evidence is under `artifacts/desktop-workflows/`: `drag-start-native-baseline.json`, `drag-start-native-candidate.json` (callback-only), `drag-start-native-instrumented.json`, `drag-start-native-local-wake.json`, `drag-start-native-final.json`, `drag-start-native-winps51.json`, `drag-start-5.2.1-release-native.json`, `drag-start-final-quick.log`, and `drag-start-final-private-fixture.log`. The quick-gate log records commands, compiler output and completion; its `Out-Host` test output was visible in the execution result rather than captured by the outer tee.

## Physical retest

Install the matching 5.2.1 package on both PCs. With B's trusted-peer file auto-accept enabled, hold one regular file across the edge and keep the button down while moving over B's Explorer window. Verify a drag cursor appears, movement continues before release, release copies to the chosen target, and A's original remains in place. Then verify Escape and early release cancel without a drop or stuck button. A transfer receipt in Downloads alone does not establish native drag completion.

## Package

Private 5.2.1 packages implementation `a340c4aa3c0d62e7984e4b8f3e82909e2181b850`; package revision `638ef8df32995c900b226462bf981aaa9a87b74c` changes only 22 version/changelog files. Peer protocol remains 4.6.0 and IPC revision remains 9.

The locked optimized build passed for all five executables. MSI and ZIP construction, product/binary version checks, release consistency, and read-only MSI consent-cleanup metadata checks passed. The ZIP contains exactly the MSI, installer helper, `Install.cmd`, README and checksums; embedded MSI/helper hashes match the adjacent assets. Installed 5.2.0 processes remained in place, with no probe helper left running. This package has not been installed or published.

Artifacts are under `artifacts/local-packages/5.2.1-drag-startup/`:

| Asset | Bytes | SHA-256 |
| --- | ---: | --- |
| `Boundless-5.2.1-windows-x64.zip` | 19,487,631 | `a24a7c93095939abfbb508f5029a27e6f89fffa65c85f20a3bc390d2ab46b4bb` |
| `Boundless-5.2.1-windows-x64.msi` | 19,685,376 | `5eb8296885fca379eb144a270d12c24b4f7f5f9e4f8a803afe149ed7e381ac92` |
| `Boundless-5.2.1-windows-x64-install.ps1` | 462,136 | `60115b1ba670b5a2ac2f26306568184f338e40c6bb32df904ccc55a55b6864fe` |

`provenance.json`, `SHA256SUMS.txt` and `msi-metadata-validation.json` accompany the package. Build logs are `drag-start-5.2.1-release-build.log` and `drag-start-5.2.1-package.log` in the evidence directory.
