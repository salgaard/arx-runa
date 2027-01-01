# Use Case 5: Multi-Destination & Redundant Backup

## Overview

A user wants their encrypted vault backed up to more than one cloud provider simultaneously — for redundancy, cost diversification, or to migrate from one provider to another without downtime. Arx Runa lets the user add multiple destinations, and designate one as the primary. The others are backups: complete copies of the vault. Sync pushes to all active destinations; the primary is used as the read source when pulling the vault.

## Actors

- **Primary Actor**: Individual user with an existing vault
- **Secondary Actors**: Two or more cloud storage providers (both untrusted), Arx Runa system

## Preconditions

- User has Arx Runa installed and has at least one vault configured with a primary destination
- User has credentials for a second cloud provider (e.g., Backblaze B2 account, Google Drive Service Account)
- For a new backup, choose a separate empty folder. A missing or unreadable header can hide another vault whose files the backup could delete ([issues 45 and 150](../known-issues.md)).

## Main Flow — Add a Backup

1. User opens the Destinations page
2. User clicks "Add Destination" and enters a name
3. User selects the provider type (Backblaze B2, Google Drive, local path, S3-compatible, etc.) and fills in the provider-specific fields
4. User clicks "Add Destination" — Arx Runa registers the new destination
5. User triggers sync
6. Arx Runa encrypts and uploads all pending chunks to every active destination
7. Check that the files open from the backup before relying on it. A successful sync can miss a failed upload or a truncated file (issue 151)
8. If the backup can't be reached, Arx Runa shows the backup failure and tries again at the next sync. If the primary can't be reached, the sync stops there, and the next one continues with both

## Alternate Flows

### Delete a File

**Trigger**: User deletes a file from the vault

**Steps**:
1. Arx Runa removes the file and its key from the list of files
2. At the next sync, it removes the encrypted chunks from the primary, and then from every backup
3. The file can't be opened again, also not from a backup: deleted means deleted. [What is left after you delete something](../how-it-works/cloud-sync.md#what-is-left-after-you-delete-something) says what the providers keep

### Cloud Provider Migration

**Trigger**: User wants to switch from one cloud provider to another with no data loss and minimal downtime

**Steps**:
1. User adds the new provider as a destination
2. User syncs — Arx Runa uploads all encrypted blobs to the new destination (UUID names and content unchanged; no re-encryption needed)
3. User checks the backup for failures. Keep the old storage until you have opened the files from the new copy. A damaged blob with the right name can pass the check (issue 151 in [Known Issues](../known-issues.md))
4. User clicks "Set as Primary" on the new destination — Arx Runa checks that no files are missing from it, promotes it and demotes the old primary. If files are missing, or the destination can't be checked, it says so first. The user can sync and try again, or go on anyway if the old storage is gone
5. User removes the old destination from the list once confident the migration is complete
6. No re-encryption required at any step — the same opaque blobs work across providers

### Backup Failure Recovery

**Trigger**: A destination becomes unreachable during or after a sync

**Steps**:
1. After a failed sync to a destination, Arx Runa displays a "N backup failures" badge on that destination in the list. It counts everything that the backup needs: the files, the list of files (the manifest), the vault header, and the check of the folder itself
2. User resolves the connectivity or credential issue (e.g., re-configures the Rclone backend)
3. User triggers sync — Arx Runa retries the failed destination alongside the others
4. Arx Runa also compares the backup with the vault and copies files that are missing from it
5. On success, the failure badge clears

### Delete a Destination

**Trigger**: User wants to remove a destination (e.g., after migrating to a new provider)

**Steps**:
1. User clicks "Delete" on a non-primary destination
2. Arx Runa asks for confirmation
3. User confirms. Arx Runa removes the destination from the list. The local or cloud folder keeps its encrypted files, header and list. A complete copy still opens with the credentials it had when last updated. Wait for any running sync to finish before removal, because it can still change that copy (issue 154)
4. Primary destinations cannot be deleted; user must first promote another destination to primary

## Success Criteria

- Sync pushes identical encrypted blobs to every active destination in a single operation
- A complete backup reflects the current vault state, including deletions
- Exactly one destination is marked "primary" at all times; it cannot be deleted without first promoting another
- Backup failures are surfaced per-destination and cleared automatically on the next successful sync
- No re-encryption is required when migrating between providers

## Security Considerations

### Threats Addressed

- **Single provider failure**. A complete copy on a second provider can be used if the first is lost
- **Provider lock-in**: Migration between providers never requires decrypting and re-encrypting; blobs are provider-agnostic

### Assumptions

- Both providers are untrusted; neither receives encryption keys or plaintext at any point
- The user is responsible for keeping provider credentials up to date
- Arx Runa does not verify that a deleted destination's remote storage has been cleaned up — that is the user's responsibility

### Out of Scope

- Automatic conflict resolution between destinations that have diverged
- Getting back a file that the user has deleted. A backup protects against a lost provider or drive, not against deleting a file by mistake
- Bandwidth or cost management across destinations
