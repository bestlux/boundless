# Drag staging review — 2026-09-07

Scope: the temporary drag-storage follow-up to `e31655c`. Ordinary received files
and clipboard copy/paste keep their existing receipt-folder policy.

## First review

The frozen patch comprised native completion reporting at `938c807`, storage
ownership at `f512f33`, and the staged daemon integration. The integrated quick
gate passed 890 tests with nine intentional opt-in skips, formatting, workspace
all-target Clippy with warnings denied, and functional measurement contracts.

The independent lifecycle review found no P0–P2 defects after tracing transfer
admission and teardown, receipt retirement, broker replay, native helper
completion and reaping, and Files action projection. The current data object
does not expose asynchronous extraction; the documented [Windows synchronous
extraction sequence](https://learn.microsoft.com/en-us/windows/win32/shell/datascenarios#dragging-and-dropping-shell-objects-asynchronously)
supports its completion boundary.

The Windows storage review was interrupted by an automated safety check that
flagged the deeper filesystem probe as a possible cybersecurity risk. That probe
was stopped. No completed adversarial storage review or exploit validation is
claimed. Subsequent work is limited to ordinary filesystem regression tests and
documented API contracts.

| Finding | Evidence | Disposition |
| --- | --- | --- |
| P1: ancestor handles block ordinary sibling file replacement | A disposable fixture could atomically replace its config and rename sibling files before staging, received Windows error 32 while staging existed, and succeeded again after cleanup. Standalone Boundless saves its sibling `config.json` through atomic replacement. | Fixed in `c5f8f8a`: permit ancestor write sharing while keeping directory identity pinned. The new live-drag sibling-save/rename regression passes. |
| Sharing alone does not establish reparse rejection | The partial review contradicted the guard's broad mutation-prevention claim; its initial test covered only a narrower access mode. Application impact was not established before the review stopped. | The unsupported claim/test was removed in `c5f8f8a`. Component-by-component handle-relative opens now request no-reparse resolution and validate metadata; ordinary pre-existing-junction rejection tests pass. |

The correction uses the documented [`OBJECT_ATTRIBUTES`](https://learn.microsoft.com/en-us/windows/win32/api/ntdef/ns-ntdef-_object_attributes)
no-reparse flag and [`NtCreateFile`](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntcreatefile)
directory-relative name resolution. After integration, the final quick gate again
passed 890 tests with nine intentional skips, formatting, Clippy and functional
measurement contracts. Logs are in `artifacts/drag-staging/final-quick.log`.

Automatic approval review separately rejected deletion of the disposable worker
probe directory with “blocked by policy,” without further details. It remains
untracked in that worker checkout and is excluded from the commits and package.

## Correction review

A fresh read-only source review found no P0–P2 correctness defects. It verified
the sibling-sharing correction and the documented relative-open contract,
inspected captured-user cleanup and daemon integration beyond the commit diff,
and corroborated the native completion boundary. This review used source and
official API documentation only; it did not retry the stopped probe or establish
physical Explorer acceptance.
