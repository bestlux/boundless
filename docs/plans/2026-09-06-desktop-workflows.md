# Desktop workflow implementation — 2026-09-06

The requested outcome is a useful two-PC Windows workflow: Discord and ShareX images paste into Slack, the participating displays stay on during activity, administrator applications accept input after one setup choice, and users can copy or drag a local file between PCs. Include a visible Mouse Without Borders conflict warning.

## Starting evidence

- Source baseline: `69c4fa9`; the installed private 5.1.1 package contains that implementation.
- User verified ordinary input in both directions, elevated-terminal input A to B, text clipboard in both directions, and double-Ctrl return after closing Mouse Without Borders.
- Display blanking on B remains reported; actual system sleep was explicitly excluded from that report. A acknowledges display flags, but B's Windows request state has not been collected.
- A metadata-only clipboard sample contained PNG data of 7,581,092 bytes and DIB data of 29,568,040 bytes. The current bitmap-first reader and 8 MiB policy cannot send this image. The image was not viewed or saved.
- Explorer file-list capture and cross-PC drag/drop are not implemented. Existing explicit file transfer supplies selected-user file authority, content verification, cancellation and visible transfer records.
- Current administrator input is session-scoped and explicitly launched. The installed daemon already runs as LocalSystem.

## Implementation slices

1. **Images:** preserve a useful compressed image representation, bound both encoded bytes and decoded pixels, handle Windows bitmap/PNG formats, and present rejection/application failures. Verify real clipboard publication locally and the reported Slack workflow on both PCs when the new package is installed.
2. **Display:** execute display assertions in the interactive session with bounded ownership and release on broker loss. Keep policy in the daemon and distinguish desired policy, acknowledged native request, and physical display outcome. Retain recent-activity and battery choices.
3. **Administrator input:** persist an explicit local setup choice and make the small input helper available across ordinary restarts. Keep privilege scoped to incoming input/release, authenticate the selected user/session, and revoke/clean up on disable, sign-out or loss of ownership. Do not run the entire tray or clipboard as administrator.
4. **Files:** implement the tracked single-local-file Explorer copy/paste workflow and actual file drag across an edge to the receiving desktop. Reuse file policy, visible receipt folder/progress, content verification, cancellation and selected-user authority. Unsupported folders, multiple-file selections and network paths need a visible explanation; they are not implicitly included in this first tracked workflow.
5. **Conflict UX:** detect standalone and PowerToys Mouse Without Borders in the current interactive session, show an actionable warning, and clear it after the conflict exits. Do not terminate or reconfigure the other application.

## Coordination and compatibility

- Independent slices use separate worktrees. Root owns integration, final protocol/revision consistency, product documentation, full validation and packaging.
- Each worker reports proposed shared protobuf/DTO changes before implementing them. Allocate distinct tags and keep additions small; root resolves shared-file integration sequentially.
- Prefer complete supported behavior over compatibility shims. If clipboard or file wire semantics change, version the peer protocol and require both PCs to upgrade. Do not mislabel old-wire/new-payload compatibility.
- Keep content out of diagnostics: report format, dimensions, byte counts, phase and safe reason codes. No clipboard text/image bytes, content hashes, credentials or private paths in routine diagnostic events.

## Validation and completion

Each slice needs focused regression and failure tests, plus the smallest matching Windows check. The integrated tree must pass formatting, workspace Clippy with warnings denied, workspace tests, applicable PowerShell smoke/packaging checks and independent review of correctness, privilege/cancellation and user workflows. Render and inspect modified tray views.

Build a version-consistent MSI and offline ZIP after integration. Record source and artifact identities, automated results, installed checks actually performed and physical checks still needing both PCs. Implementation and a green build do not establish Slack paste, native Explorer drop, display behavior, or elevation after Windows sign-in on the other PC.

This request authorizes implementation and local commits/package preparation. Publishing a release is a separate action.
