# Clipboard and file workflows

Use **Sharing** to choose what crosses between paired PCs. Clipboard sharing and file transfer have separate controls.

## Clipboard

Clipboard sharing sends text and supported image pixels between paired PCs. Both PCs need clipboard sharing enabled, a live authenticated connection and the same protocol-4.6 build. A received update is suppressed from the return path so it does not loop between peers.

Turning off **Share clipboard** stops new automatic clipboard reads and clears pending clipboard sends, including copies waiting for a peer to reconnect. It leaves the current contents of the Windows clipboard in place. After turning sharing back on, make a fresh copy to share it.

For images copied from applications such as Discord or ShareX, the Windows reader prefers PNG and also accepts supported Windows bitmap formats. The receiver publishes PNG and Windows bitmap representations for destination applications. Copy an image, move to the other PC, and paste in the destination application. The matching-build Discord/ShareX → Slack acceptance test is still recorded as pending in the [verification record](../validation/desktop-workflows-2026-09-06.md).

Encoded images are limited to 16 MiB, with a separate decoded limit of 33,554,432 pixels / 128 MiB RGBA and a maximum width or height of 16,384 pixels. A compressed file's size does not establish its decoded size. Sharing reports rejected or failed image operations; a transport receipt alone does not prove an application can paste the image.

## Copy one Explorer file

Enable both clipboard sharing and file transfer to copy one local regular file through Explorer. Copy the file, move control to the destination PC, wait for its receipt to finish, and paste in Explorer. The receiver uses the configured receive folder. **Files → Send file…** and edge dragging use the file-transfer setting independently of clipboard sharing.

The file is offered to the selected control target, rather than every paired PC. A newer clipboard choice on the receiving PC supersedes a pending file publication. The source file remains in place. Cut/move, folders, multiple-file selections and network paths have a visible unsupported outcome; use **Files → Send file…** for an explicit supported send. Pasting before receipt completes can still use the previous clipboard, so wait for Files to report completion.

## Drag one file across an edge

Drag a local file from Explorer to an edge configured for the destination PC. Keep holding the mouse button while Boundless prepares the file; then move onto the receiving desktop, Explorer window or accepting application and release to copy it there.

The receiver must finish receipt before the drag can continue. Releasing during preparation cancels the drag; it does not manufacture a later drop. Escape, lost input ownership, disconnect and broker loss also cancel. A completed ordinary receipt may remain in the configured receive folder after a canceled drag, with the outcome shown in Files. Native Explorer/application interoperability and two-PC cancellation remain physical acceptance checks for the candidate.

## Send and receive files

In **Files**, choose the destination PC and file, then follow its transfer status. The CLI fallback is:

```powershell
$BoundlessCtl = "$env:ProgramFiles\Boundless\boundlessctl.exe"
& $BoundlessCtl transport send-file <peer_id> <path>
& $BoundlessCtl transport events --limit 100
```

The receiving PC must have file transfer enabled, a permitted receive folder, sufficient space, and **trusted-peer auto-accept** explicitly enabled in Sharing. Auto-accept is currently global across trusted peers. There is no per-transfer approval inbox or per-peer auto-accept policy yet. Pairing alone does not permit receipt, and received files are never opened automatically.

Save a changed receive folder explicitly. Toggling another sharing setting must not silently save an unfinished folder edit. Organize-by-peer and maximum-file-size settings further constrain receipt.

## Windows authority

In service mode, user-selected file paths are accessed under the selected desktop user's unelevated authority. The LocalSystem service is not permission to read or write a protected folder. A missing or changed interactive session can stop an operation until the selected user is available again. Choose a folder that user can access normally; running the tray as administrator is not a workaround.

## A failed transfer

Inspect the transfer's reported reason before retrying. Check the peer's connection, file sharing and receipt settings, source-file availability, destination permissions, file size, and free space. Retry is an explicit operation and must recheck current policy and user authority.

Unsafe paths, oversized offers, hash mismatches, cancellation, interrupted writes, duplicate names, and abandoned temporary files are functional-test scenarios. Source tests cover portions of this behavior; the [readiness matrix](../parity/mouse-without-borders.md) records what still needs physical Windows evidence.
