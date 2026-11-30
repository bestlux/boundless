# Drag temporary storage — 2026-09-07

After confirming that private 5.2.2 correctly dropped into the selected Explorer
folder, the user reported an extra copy in Downloads/Boundless. An existing file
there also caused a numbered filename to propagate to the drop destination.
The [previous target fix](drag-target-2026-09-06.md) remains the baseline.

## Cause and correction

`ShellFileStart { drag: true }` previously reserved the same permanent receipt
path as ordinary received files. The native CF_HDROP data object therefore
offered the receipt folder's collision-adjusted filename to Explorer.

Drag transfers now reserve a unique temporary directory beneath the selected
user's LocalAppData/Boundless/drag-staging. Each staged file keeps its sanitized
original basename. Ordinary file receipt and clipboard copy/paste continue to
use their configured receive folder. Existing Downloads/Boundless files are
left alone; Explorer still owns collision handling at the actual drop target.

The daemon retains staging ownership through native completion, including
cancellation that retires the visible receipt first. The native broker reports
whether DoDragDrop actually returned and closes the helper before acknowledging
completion. Only that confirmation, or cancellation before native preparation,
allows cleanup. Forced termination or broker loss can leave a hidden temporary
file: a timeout does not prove Explorer finished copying. Cleanup is one
authorized best-effort attempt; a sharing or permission failure also retains the
private file. This change does not introduce automatic orphan deletion.

Filesystem operations use the captured user authority. Cleanup validates owned
file identity and deletes by handle; it does not recursively remove directories
or remove a substituted file. Temporary paths are excluded from permanent Files
receipt actions. The [network ownership map](../architecture/network-v1.md)
records these lifetime boundaries.

## Verification

The final `scripts/dev/test-suite.ps1 -Profile quick` passed 890 tests with nine
intentional opt-in skips, formatting, workspace all-target Clippy with warnings
denied, and functional measurement contracts. The log is
`artifacts/drag-staging/final-quick.log`.

Focused checks passed for independent original basenames, preservation of
existing receive-folder files, completed and aborted transfer cleanup, cleanup
before native exposure, confirmed completion after cancellation, and retention
after unconfirmed termination. Windows storage tests cover file replacement,
native reader sharing, original user authority and live-drag sibling config
saves. The [review record](drag-staging-review-2026-09-07.md) distinguishes the
completed lifecycle review, the corrected sibling-lock regression, and the
interrupted deeper storage probe.

The interactive marker target fixture did not receive drag events on the current
desktop from either the candidate debug helper or the unchanged, previously
qualified 5.2.2 optimized helper. Both reported Prepared/Started, then Cancelled.
A temporary fixture diagnostic found its window visible but not selected by
Windows hit-testing at the reported pointer. The candidate helper hash is
`8e3121f9841f3f16ce7ba6f3d5ac8681a0dae7b88ec7c9a77df684dce21fe40f`;
the prior helper retained its recorded 5.2.2 hash. No passing native target result
is claimed for this follow-up. Experimental fixture changes were removed.
Reports are under `artifacts/drag-staging/`, including
`native-debug-drop.json`, `native-prior-5.2.2-comparison.json`, and
`native-debug-target-bounds.json`.

Physical acceptance on a matching package remains pending: drag a small file
whose original basename already exists in Downloads/Boundless, confirm the
chosen Explorer destination receives the original name and contents, and confirm
the successful drag adds no permanent receive-folder copy. Repeat the drag into
another empty folder. A collision at the chosen destination follows Explorer's
normal behavior.

## Private 5.2.3 package

The package uses implementation revision
`de2ae9e8b0aa8eabf171270e9cdfe1fb1b199bb6` and package revision
`9ffccd79fd9531dc344a8925f71d827a4c59c8b2`. Its separate checkout differs only
in 22 version/changelog metadata files. The locked optimized build, MSI build,
release consistency checks, ZIP contents validation and read-only MSI consent
cleanup metadata checks passed. The package has not been published.

| Asset | SHA-256 |
| --- | --- |
| `Boundless-5.2.3-windows-x64.zip` | `00346578547dc60128f061d8a5b5a1d0ada54d57d6e350b879bdd5b314a4ce7f` |
| `Boundless-5.2.3-windows-x64.msi` | `8c6c28e5dbaf025a25179f4600a593c3a15ae7f71aeb572f6c09371b062b8ba4` |
| `Boundless-5.2.3-windows-x64-install.ps1` | `60115b1ba670b5a2ac2f26306568184f338e40c6bb32df904ccc55a55b6864fe` |

Assets, binary hashes and provenance are in
`artifacts/local-packages/5.2.3-drag-staging/`. On PC B, extract the ZIP and run
`Install.cmd`, then perform the physical acceptance above with both PCs on 5.2.3.

The actual optimized package tray passed `native-drag-startup-smoke.ps1`,
acknowledging Prepared and Started in 293 ms before explicit cancellation. This
check never authorized a drop or injected input. Its SHA-256 is
`d4e950a40bdd1e60eeb5dba17f6dbeb85836697ad67cd0c5358bf70231cac194`;
the report is `artifacts/drag-staging/native-release-startup-5.2.3.json`.

## Local installed upgrade

After the user accepted Windows UAC, the standard helper upgraded this PC from
5.2.2 to 5.2.3 with MSI exit code zero. It gracefully closed the prior tray,
verified and cleaned its protected installer staging copy, then restored one
responsive tray and a healthy service.

Fresh installed verification matched all five executable hashes to the package
and passed all 22 `boundlessctl --json doctor --install` checks. Machine identity,
peer identity and trust, and layout matched the pre-upgrade snapshot. The paired
PC reconnected; exactly one service and one tray were running, with no duplicate
standalone daemon. Reports and the MSI log are in
`artifacts/local-install/5.2.3-2026-09-07/`; package provenance now records the
verified local installation. PC B's upgrade and the physical filename/cleanup
acceptance remain pending.
