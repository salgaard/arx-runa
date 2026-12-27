# Decision-012: The list of files has a history

**Date**: 2026-12-27  
**Status**: Accepted

## Context

The devices of a vault share one list of files in the cloud, and no lock works with every provider. So a device has to find out two things about the list that it finds there:

- **Has another device synced?** The number of the last sync can't show that: two devices that sync at the same moment get the same number, and an interrupted sync leaves it too high.
- **Was a missing file deleted?** When a device fetches the list ("Pull & Sync"), a file of its own can be missing there because it was deleted on the other device, or because the other device never knew it. The first must stay deleted, and the second must be kept.

These were tried first, and each could lose a file or bring a deleted one back:

- **Look if the contents are still in the cloud.** A backup that keeps deleted files has them, and some providers need a moment before they show a new file.
- **Let each device note what it has sent since it last saw a list.** The notes were wrong after an interrupted sync, a restored backup or a key change.

## Decision

The list has its own history, in two tables of random IDs (schema version 11, `storage/list_history.rs`):

- `syncs`: every sync that the list includes. If the list in the cloud has a sync that this device doesn't know, another device has synced.
- `deleted_nodes`: every file and folder that was deleted. SQLite fills it with a trigger, so no code can forget it. A pull keeps every file that is missing without being in there.

A pull merges the files of both lists, and their histories too. So after that, the device knows both lists, also when it finds one of them again in an old backup.

## Consequences

- The tables are never emptied, because a device can stay away for years. A sync or a deleted file takes about 40 bytes.
- In doubt, a pull keeps the file. If the list with a deletion is replaced at the same moment, the file comes back without its contents. Dropping every file whose contents aren't in the cloud would prevent that, but it could lose a real one: the contents can also be in a backup, and only the list has the key to them. The user can delete the file again.
- Files that were deleted before a vault got this version are in no history. They can come back once if another device still has them.
- Version 0.1.10 and older can't open a vault with these tables. Nobody used the app yet, so that was better than a design that works around them.
- Whoever can open the vault can see how many files were deleted, but not which. The cloud sees nothing, because the list is encrypted.
- Deleted folders are in the history too, although a pull doesn't use that yet. Issue 5 in [Known Issues](../known-issues.md) needs it.
- The devices still share one list, so two that send theirs within the same few seconds can replace each other's. The next sync repairs that. A list for each device would prevent it, see idea 86 in [Known Issues](../known-issues.md).
