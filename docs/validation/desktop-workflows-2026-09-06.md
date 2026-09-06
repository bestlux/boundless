# Desktop workflow verification — 2026-09-06

This record covers the [desktop workflow implementation](../plans/2026-09-06-desktop-workflows.md). Work is in progress; rows below distinguish source tests from installed or physical outcomes.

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
| Integrated Windows build | Workspace format, tests, Clippy; applicable PowerShell smoke; package contracts | First combined quick gate passed 856 tests; review fixes pass workspace Clippy and 865 tests with 8 intentional opt-in skips. Final isolated quick/smoke and package checks are pending |
| Combined tray | Existing input safety, clipboard status, display acknowledgment, admin recovery and shell/native worker tests | 150 passed, 1 opt-in benchmark ignored with review fixes in the exclusive root target |
| Packaging scripts | Both Windows PowerShell and installed PowerShell 7 fixture hosts, including native drag helper process-count cases | Passed; the initial Codex-bundled PowerShell host failed to launch a hidden fixture child with access denied, so validation used installed PowerShell 7 and Windows PowerShell |
| Integration diagnostics and UX | Native helper classification; saved admin choice in both themes with explicit revocation during restore/failure | Native classification and six UI cases passed in the fresh combined checkout; representative dark/light renders inspected; platform/tray all-target Clippy passed |

The conflict fixture images are generated under `artifacts/desktop-workflows/ui/` when `BOUNDLESS_UI_ARTIFACT_DIR` is set. Its test also passed again in the fresh validation checkout. Fixture rendering does not open or mutate the installed application.

The first worktree checks shared a Cargo target directory. That produced demonstrably mixed dependency artifacts across worktrees, so shared-cache compilation results are provisional. Each worker switched to an exclusive target, and integrated validation uses a fresh checkout with its own default target directory. Only those isolated results count toward the final gate.

The [review ledger](desktop-workflows-review-2026-09-06.md) records seven fixed
findings and the smoke-harness isolation correction. The first extended smoke
accessed the real clipboard and input; it failed on an obsolete image-size
expectation. Subsequent harness runs enforce memory clipboard and noop input
backends and therefore qualify protocol/state behavior only.

## Physical acceptance on the matching package

Both PCs must run protocol 4.6 and matching tray/daemon components. For each row, record the tested package and source identity, direction, settings and observed outcome. Automated results cannot fill these rows.

| Workflow | Required observation | State |
| --- | --- | --- |
| Discord/ShareX → Slack | Copy an image in the named app, cross to the other PC and paste into Slack; verify dimensions, visible content and transparency where present; repeat both directions and with a large screenshot | Not yet run |
| Clipboard fallback and supersession | Paste into Paint; copy newer content during image/file arrival and confirm the newer local clipboard survives | Not yet run |
| Display | With both display timeouts exceeded, active use keeps the intended displays on; after configured inactivity or broker exit the request clears and normal timeout returns; record battery policy | Not yet run |
| Administrator app control | Enable once through the explicit local setup choice, control a same-user administrator application, restart tray and Windows sign-in, then verify automatic availability and explicit disable | Not yet run |
| Explorer copy/paste | Copy one local file, hand off to the selected peer, wait for receipt and paste in Explorer; check content, collision handling and source preservation | Not yet run |
| Cross-PC drag | Drag one file from Explorer across the configured edge, hold through preparation, then release over the receiving Explorer/desktop/application; check a single copied result | Not yet run |
| Drag cancellation | Release before readiness, press Escape, disconnect, pause input or restart the broker; verify no unexpected drop or held button and a usable next handoff | Not yet run |
| Unsupported selections | Folder, multiple-file selection and network path produce a visible explanation without an unintended transfer | Not yet run |
| Input conflicts | Running standalone/PowerToys Mouse Without Borders shows the warning; stopping its interactive process clears it | Rendered fixture only |

File receipt remains subject to the receiving user's explicit trusted-peer auto-accept choice, receive folder and limits. Received files are not executed automatically. Administrator control remains scoped to the selected user's ordinary elevated applications; secure desktops and other-user sessions are outside this workflow.

## Package provenance

The final MSI and offline ZIP will be recorded here after the integrated gate, with source identity, package version and checksums. No new installation, publication or physical qualification has occurred during this implementation.
