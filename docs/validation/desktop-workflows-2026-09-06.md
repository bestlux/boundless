# Desktop workflow verification — 2026-09-06

This record covers the [desktop workflow implementation](../plans/2026-09-06-desktop-workflows.md) through `4ad7d53`. Implementation and private packaging are complete; rows below distinguish automated evidence from installed or physical outcomes.

## Starting runtime evidence

- The installed private 5.1.1 package contains implementation `69c4fa9`. The desktop workflow branch started from that code; package-only version metadata was isolated from the development branch.
- The user verified ordinary input in both directions, administrator-terminal input from A to B, text clipboard in both directions, and double-Ctrl return after closing Mouse Without Borders.
- B's display blanking remains unresolved in that installed build. The user distinguished blanking from system sleep. A's daemon acknowledgment did not establish a native interactive-session display assertion on B.
- A clipboard metadata sample held 7,581,092 bytes of PNG and 29,568,040 bytes of DIB. The old bitmap-first 8 MiB path could not send that sample. Clipboard contents were not viewed or saved.

These observations qualify that installed build only. They are not acceptance results for this branch.

## Automated evidence

| Surface | Check | Result |
| --- | --- | --- |
| Conflict warning | Offscreen dashboard render at 800×600, dark/light themes; persists on Sharing and clears after a process-exit status update; no recorded application commands | Passed on `76d4876`; inspected generated PNGs |
| Conflict warning | `cargo clippy --locked -p boundless-tray --all-targets -- -D warnings` | Passed on `76d4876` |
| Protocol migration | Known local protocol migration, including 4.5.0 → 4.6.0; old-peer rejection, canonical acceptance and service-mode migration | Six tests passed in the fresh validation checkout at `908766c` |
| Images | Bounded encoding/decoding, format selection, publication and failure reporting | Integrated as `4c95090`; isolated worker checks passed (16 core, 4 IPC, 51 daemon, 6 tray tests, GDI channel/alpha fixture and memory profiles); actual clipboard publication remains unverified |
| Display | Interactive-session request, broker identity, lease expiry and cleanup | Integrated as `ce42868`; four daemon receipt/auth/status tests passed again in the fresh checkout; native acquire/expiry/reacquire/cleanup smoke passed in session 1 in the isolated display worktree |
| Administrator input | Protected consent, authenticated resume, selected-session launch and revocation | Integrated as `1da5c08`; ten focused tests passed again in the fresh checkout; read-only installed-service identity and disposable MSI cleanup-table checks passed in the isolated worker |
| Shell files | File authority, receipt policy, clipboard supersession, native drag lifecycle and cancellation | Integrated as `756fec6` with native prerequisite `3658a6d`; isolated worker passed 8 daemon, 1 tray, 10 platform tests and explicit private-desktop helper cancellation checks |
| Integrated Windows build | Final `scripts/dev/test-suite.ps1 -Profile quick` at `4ad7d53` in the clean isolated validation checkout | Passed: 871 tests, 8 intentional opt-in skips, formatting, workspace all-target Clippy with warnings denied, and functional measurement contracts |
| Combined transport | Final extended two-node smoke with memory clipboard and noop input | Passed connectivity, peer restart/reconnect, text, PNG/chunked image and file transfer; native desktop IO is excluded |
| Native lifetime | Interactive-session display request and private-desktop OLE helper fixtures after first-round integration | Passed acquire/expiry/reacquire/cleanup and helper lease/EOF/crash/shutdown; these modules were unchanged by later corrections |
| Packaging scripts | Full helper and release-readiness fixtures in PowerShell 7.6.5 and Windows PowerShell 5.1.26100.9278 | Passed at `f400bfb`, integrated unchanged as `4ad7d53`. Defender initially blocked the old compressed encoded monitor launch; readable hash-verified workers corrected the gate. Protection remained enabled with no new detections during final validation |
| Integration diagnostics and UX | Native helper classification; saved admin choice in both themes with explicit revocation during restore/failure | Native classification and six UI cases passed in the fresh combined checkout; representative dark/light renders inspected; platform/tray all-target Clippy passed |

The conflict fixture images are generated under `artifacts/desktop-workflows/ui/` when `BOUNDLESS_UI_ARTIFACT_DIR` is set. Its test also passed again in the fresh validation checkout. Fixture rendering does not open or mutate the installed application.

The first worktree checks shared a Cargo target directory. That produced demonstrably mixed dependency artifacts across worktrees, so shared-cache compilation results are provisional. Each worker switched to an exclusive target, and integrated validation uses a fresh checkout with its own default target directory. Only those isolated results count toward the final gate.

The [review ledger](desktop-workflows-review-2026-09-06.md) records 14 fixed
findings across three Rust review rounds and the smoke-harness isolation correction.
The third-round fixes received root regression and full-gate verification; no
fourth Rust review was run, so clean-review convergence is not claimed. The
separate installer-launch patch received a clean privilege/lifetime review.
The first extended smoke
accessed the real clipboard and input; it failed on an obsolete image-size
expectation. Subsequent harness runs enforce memory clipboard and noop input
backends and therefore qualify protocol/state behavior only.

## Physical acceptance on the matching package

The subsequent installed 5.2.0 reports and drag-startup correction are recorded in [native drag startup verification](drag-handoff-startup-2026-09-06.md). Image copy and file receipt were reported working, B was reported staying awake, and administrator control was enabled on both PCs. On 5.2.1, held pointer movement on B was confirmed, while dropping into an open Explorer folder still failed. The [native target follow-up](drag-target-2026-09-06.md) records its correction and private 5.2.2 qualification.

Both PCs must run protocol 4.6 and matching tray/daemon components. For each row, record the tested package and source identity, direction, settings and observed outcome. Automated results cannot fill these rows.

| Workflow | Required observation | State |
| --- | --- | --- |
| Discord/ShareX → Slack | Copy an image in the named app, cross to the other PC and paste into Slack; verify dimensions, visible content and transparency where present; repeat both directions and with a large screenshot | General image copy reported working on 5.2.0; named app/content matrix not recorded |
| Clipboard fallback and supersession | Paste into Paint; copy newer content during image/file arrival and confirm the newer local clipboard survives | Not yet run |
| Display | With both display timeouts exceeded, active use keeps the intended displays on; after configured inactivity or broker exit the request clears and normal timeout returns; record battery policy | B reported staying awake on 5.2.0; timed lifecycle matrix pending |
| Administrator app control | Enable once through the explicit local setup choice, control a same-user administrator application, restart tray and Windows sign-in, then verify automatic availability and explicit disable | Enabled on both PCs on 5.2.0; restart/sign-in/revocation matrix pending |
| Explorer copy/paste | Copy one local file, hand off to the selected peer, wait for receipt and paste in Explorer; check content, collision handling and source preservation | Photo receipt reported working after B enabled auto-accept; separate paste/collision checks pending |
| Cross-PC drag | Drag one file from Explorer across the configured edge, hold through preparation, then release over the receiving Explorer/desktop/application; check a single copied result | User confirmed the Explorer drop was working on 2026-09-07 after the 5.2.2 handoff; other targets, reverse direction and collision handling remain unqualified |
| Drag cancellation | Release before readiness, press Escape, disconnect, pause input or restart the broker; verify no unexpected drop or held button and a usable next handoff | Not yet run |
| Unsupported selections | Folder, multiple-file selection and network path produce a visible explanation without an unintended transfer | Not yet run |
| Input conflicts | Running standalone/PowerToys Mouse Without Borders shows the warning; stopping its interactive process clears it | Rendered fixture only |

File receipt remains subject to the receiving user's explicit trusted-peer auto-accept choice, receive folder and limits. Received files are not executed automatically. Administrator control remains scoped to the selected user's ordinary elevated applications; secure desktops and other-user sessions are outside this workflow.

## Package provenance

Private version **5.2.0** contains implementation
`4ad7d530614b2e77ee38c1b8e6af3af9c1127ee1`. Its separate package checkout at
`de334608a76b4f14fe7a8d610434148efd41525c` differs only in 22 version/changelog
metadata files. The locked release build passed for all five executables.
Tray/injector PE resources and daemon/service/CLI version commands all report
5.2.0; the latter three do not embed PE version resources.

Artifacts are under `artifacts/local-packages/5.2.0-desktop-workflows/`:

| Asset | Bytes | SHA256 |
| --- | ---: | --- |
| `Boundless-5.2.0-windows-x64.msi` | 19,664,896 | `bd16ee5e37e292c93a69832fd86312f0534c2748469d9244137803cadd344510` |
| `Boundless-5.2.0-windows-x64-install.ps1` | 462,136 | `60115b1ba670b5a2ac2f26306568184f338e40c6bb32df904ccc55a55b6864fe` |
| `Boundless-5.2.0-windows-x64.zip` | 19,466,750 | `ce23d9dbc120ff047baf8b01d1d106359bb56fc1580b038fde131ae4266cd586` |

Release consistency, MSI ProductVersion and ZIP entry/content hashes passed.
Read-only final MSI table verification confirmed cleanup action type 3090,
the uninstall-only condition that excludes upgrades, and ordering after
StopServices and before RemoveFiles. `provenance.json`, `SHA256SUMS.txt` and
`msi-metadata-validation.json` retain the package evidence. Extract the full ZIP
on both PCs and run its `Install.cmd` normally when performing qualification;
both PCs require the matching protocol 4.6 build. At package creation it had
not been installed or published; subsequent installed reports and acceptance
results are recorded in the rows above and linked follow-ups.

Final logs are under `artifacts/desktop-workflows/`: `final-4ad7d53-quick.log`,
`final-4ad7d53-extended.log`, `final-4ad7d53-release-build.log`, and
`final-5.2.0-package.log`. The [mouse smoothness investigation](mouse-smoothness-2026-09-06.md)
records the isolated benchmark and delivery-timing hypothesis; it did not change
mouse scheduling, smoothing or pointer settings.
