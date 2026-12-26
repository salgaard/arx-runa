# Known Issues

This is a list of everything known to be wrong or worth improving in Arx Runa. It was collected on 25 December 2026 from the project's own reviews, the exam preparation and a new check of the code. Nothing on it has been fixed yet unless the text says so.

Every point was checked against `master` with pull request #51 included. Line numbers are from that version, so search for the function name if they have moved. Issues 53-66 were added on 26 December 2026 from a review of the code structure, and checked against `master` with pull request #65.

**How to use it:** each point has a number, so "fix issue 3" is enough to start on it. When an issue is fixed, delete it here in the same pull request and leave the other numbers as they are. That is why some numbers are missing.

**Next number: 67.** A new issue gets this number, and then the number here goes up by one. It never goes down, also when issues are fixed, so no number is used twice. Put the new issue in the overview by importance, and its description below in number order.

**How sure is it?**

- **Tested:** a temporary test showed the problem. The tests aren't in the repo, so the fix needs its own.
- **Read:** seen by reading the code, not by running it.
- **Not tried:** no known problem, but it still has to be tried for real.

**Size** is a rough guess. Small is a change in one or two places, medium touches several files, and large needs a design first.

## Overview

The most important issues are first, both the groups and the issues in each group.

### Can lose files or access, or leave an old password working

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 47 | Recovery deletes the vault's database if the key file already exists | Tested | Small |
| 3 | Some JPEG files are destroyed on upload | Tested | Small |
| 53 | Files from an interrupted sync never reach the backups | Tested | Small |
| 2 | A device with the old password overwrites the vault in the cloud | Tested | Medium |
| 48 | A password change during a sync can leave the wrong files in the cloud | Read | Small |
| 49 | Backup copies keep the old password until the next sync | Read | Medium |
| 5 | "Pull & Sync" throws away local changes | Partly tested | Large |
| 4 | Shared files stop working after a new password, new key file or recovery | Tested | Medium |
| 54 | A file added during "Pull & Sync" can disappear | Read | Medium |
| 51 | Fetching a vault from the cloud can delete files that haven't been synced | Read | Small |
| 42 | A backup can fail partly without telling you | Read | Small |
| 11 | Two devices that sync at the same moment can overwrite each other | Read | Large |

### Doesn't work as it should

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 6 | Key file vaults can't be managed from Settings after unlocking | Read | Small |
| 58 | The automatic lock stops a long sync | Read | Medium |
| 56 | A vault can't be fetched from a folder or drive with the password | Partly tested | Small |
| 57 | The OneDrive login stops working after about 90 days | Read | Medium |
| 52 | A fetched vault doesn't use the storage you chose | Read | Medium |
| 39 | A vault can be created without choosing a folder | Tested | Small |
| 7 | Photos lose their rotation and colour profile | Tested | Small |
| 41 | Starting the app twice removes the first one's cloud login | Read | Small |
| 44 | OneDrive still depends on rclone's shared login | Read | Medium |
| 63 | The "click here to authorize" link does nothing | Partly tested | Small |
| 8 | Key files aren't detected on macOS | Read | Medium |
| 50 | Key files aren't detected on a new device | Read | Small |
| 46 | Three cloud steps haven't been tried on a real cloud | Not tried | Small |
| 9 | Large photos are read into memory all at once | Read | Small |

### Security and privacy

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 55 | Previewing a shared file writes it unencrypted to disk | Read | Medium |
| 64 | Revoked and expired shares can stay open | Read | Medium |
| 15 | Three points that aren't described here | Read | Medium |
| 59 | Removing the USB drive doesn't lock the vault | Read | Small |
| 66 | Sleep doesn't lock the vault, and memory can end up on disk | Read | Medium |
| 60 | Cloud logins can stay on disk after a crash | Read | Medium |
| 38 | Weak password settings from the cloud give no warning | Read | Small |
| 23 | An old copy in the cloud isn't noticed | Read | Medium |
| 65 | You can't see who a shared file is from | Read | Medium |
| 19 | Contact fingerprints are short and can't be marked as verified | Read | Medium |
| 24 | Videos, HEIC and TIFF files keep their metadata | Read | Medium |
| 16 | Decrypted files are sent to the window as text | Read | Medium |
| 18 | `rclone.conf` is on disk while the vault is open | Read | Large |
| 22 | The cloud can see the tier and the recovery method | Read | Medium |
| 21 | Argon2id only uses one processor core | Read | Small |

### Harmless today

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 45 | A vault header that can't be read is replaced | Read | Small |
| 61 | The command files hold logic that belongs in the backend | Read | Large |
| 62 | Two test runs at the same time make each other fail | Tested | Small |
| 12 | The database allows more than one primary destination | Read | Small |
| 20 | The commitment in share packages differs from the paper | Read | Small |
| 25 | One error type sends its text straight to the window | Read | Small |
| 10 | Clean-up after a failed photo upload isn't waited for | Read | Small |
| 43 | An empty vault folder is left behind if the key file already exists | Read | Small |
| 13 | Wrong comments and outdated docs | Read | Small |

Numbers 26-37 are [ideas for later](#ideas-for-later).

---

## Bugs

### 2. A device with the old password overwrites the vault in the cloud

**What happens:** you use the same vault on two devices and change the password on device A. Device B still has the old password and an older copy of the vault. When B syncs, it replaces the vault in the cloud with its own. The password change is undone in the cloud, and new files from A disappear from the cloud's file list. When A syncs again, it overwrites B in the same way. Neither device says anything.

A new key file or a recovery should give the same result, because they also change the keys. Only the password change was tested.

**Why:** normally B is stopped with a conflict, because the cloud has a newer snapshot counter. After the password change, B can't decrypt the cloud's manifest. `push_vault` treats that as "nothing in the cloud yet" (`CloudManifestUnreadable`, `src-tauri/src/storage/cloud/sync.rs:536`) and uploads its own manifest and header. That rule exists so a device can repair the cloud after a recovery, but it applies to every device.

**Tested:** without a password change, B gets a conflict as it should. After the change, B's sync succeeds, the cloud's backup opens with the old password and not the new one, and A's new file is gone from the list.

**Suggested fix:**

- Only allow the overwrite when this device has a repair waiting. The flag exists (`PENDING_POST_RECOVERY_PUSH_META_KEY`), and all three ways of changing the keys set it when the upload fails. So does unlocking, when it finishes a change that was interrupted. But the flag is saved in the database, and a sync uploads the database before it clears the flag. A device that fetches the vault then gets the flag too, so it must be cleared there.
- Otherwise compare the salt in the cloud's header with the local one. If they differ, stop and say "The password was changed on another device", and let the user enter the new one and fetch the vault.

**How to test:** two devices with one shared test cloud, for all three ways of changing the keys. B must be stopped, and the cloud must be unchanged. The test `test_push_vault_treats_stale_manifest_from_rekey_as_first_push_and_succeeds` expects today's behaviour and has to change.

### 3. Some JPEG files are destroyed on upload

**What happens:** some JPEG files are saved as 2 bytes. The upload says it worked, and the loss is only seen when the file is opened or downloaded. If the original has been deleted by then, the photo is gone.

**Why:** the app removes metadata such as location from photos before they are encrypted. `strip_jpeg_metadata` (`src-tauri/src/storage/pipeline/exif.rs:38`) stops and drops the rest of the file in two cases:

- **Fill bytes:** the JPEG format allows extra `FF` bytes before a marker. The code reads them as a block with a length, usually far too long. These files are completely valid.
- **A block that is longer than the file:** this is a damaged file, but the user should still get back what they uploaded.

`strip_png_metadata` in the same file has the second problem too: it drops the end of a PNG that is cut short.

**Tested:** a valid file with a fill byte went from 5,035 bytes to 2, and one with a block that is too long from 5,006 bytes to 2. A normal JPEG worked.

**Suggested fix:** skip fill bytes. If anything else looks wrong, keep the original bytes. Never return a JPEG without picture data. When metadata couldn't be removed, tell the user.

**How to test:** upload and download files with fill bytes, a block that is too long, and a missing end. Compare them with the originals. A fuzz target for `strip_exif` would find more cases like this.

### 4. Shared files stop working after a new password, new key file or recovery

**What happens:**

- Files that others have shared with you can't be opened any more.
- You can't add a new person to a file you already share.
- Importing the same share package again doesn't help. It fails, because the old entry is still there and can't be deleted in the app. The sender has to make a new share.

People who already have a share package from you aren't affected.

**Why:** each file key is encrypted with the vault's own key, which changes in all three cases. `rekey_vault_db` (`src-tauri/src/auth/ceremonies/helpers.rs:608`) re-encrypts the keys in `nodes`, `epoch_blobs` and `vault_identity`, but forgets two places:

- `received_shares.file_key_wrapped`, used in `src-tauri/src/ui/sharing_commands.rs:901` and `:1086`
- `file_shares.share_file_key_wrapped`, used in `src-tauri/src/sharing/cloud.rs:97`

**Tested:** for all three cases. Both things worked before. Afterwards, opening a received file gave `DecryptionFailed`, and adding a person gave `share file key unwrap failed`. Importing again gave `UNIQUE constraint failed: received_shares.share_id`.

**Suggested fix:**

- Re-encrypt both columns in the same transaction as the others.
- Vaults that already have the problem hold keys that can't be recovered. Skip those with a warning, as the code does for `epoch_blobs`, so the password change doesn't fail.
- Let a new import replace the old entry, and add a way to delete a received share.
- When the key of your own share is lost, make a new share copy of the file.

**How to test:** share and receive a file, run each of the three, then open the received file and add a person. Also run them on a vault that is already broken.

### 5. "Pull & Sync" throws away local changes

**What happens:** when another device has synced first, the app offers "Pull & Sync". It replaces the whole local database with the one from the cloud and only keeps files that are waiting to be uploaded. Everything else changed since the last sync is lost, and the dialog doesn't say so:

- New contacts, received shares, empty folders and backup destinations.
- New shares. The other person can still download the file, but the share is gone from your list, so you can't revoke it in the app.
- Deleted files come back, and revoked shares show as active again.
- With small-file packing turned on (it is off by default), small files that are waiting are lost if you use the "Pull latest" banner. The normal sync saves them first.

**Why:** `pull_and_reconcile` (`src-tauri/src/ui/sync_commands.rs:733`) swaps the database, and `collect_pending_local_state` (`:242`) only picks files with blobs in `pending/`.

Three smaller problems in the same place:

- If putting the waiting files back fails after the swap, they are lost from the list too.
- Two files can both end up as "(conflicted copy)" with the same name.
- The comment says missing blobs are downloaded, but they aren't.

**Tested:** only for small files. With one small and one large file waiting, only the large one was kept. The rest was read.

**Suggested fix:** as a first step, save small files before the pull and say in the dialog what will be lost. The full fix is to merge the other tables too, and to do the swap and the merge so that both happen or neither does.

**How to test:** make one change of each kind on device B, sync from A, then use "Pull & Sync" on B and check that each change is still there.

### 6. Key file vaults can't be managed from Settings after unlocking

**What happens:** if your vault uses a password and a key file, Settings doesn't show the key file fields or "Rotate Key File" after you unlock. You can't change the password, change the key file or set up recovery, because the app doesn't ask for the key file it needs.

**Why:** the window learns the vault type from `get_session_status`, which it only calls once at start, before the vault is open. `complete_success` (`src/state/session_context.rs:63`) runs after an unlock and doesn't set `vault_tier` or `has_recovery_slot`. `src/settings.rs:55, 178, 341, 495, 599` then hide the fields, and `:213, 230, 428, 445` use the recovery setting.

**Suggested fix:** call `get_session_status` after every unlock and use the answer, as `src/settings.rs:87` already does after a password change. `complete_success` is called from seven places in `src/auth.rs`, so put it in one shared function.

**How to test:** open the app with a key file vault, unlock and check Settings. A unit test can check that the vault type is set after an unlock.

### 7. Photos lose their rotation and colour profile

**What happens:** photos from a phone can show sideways after upload, and photos with a wide colour profile can get wrong colours. The app doesn't say at upload that the file is changed.

**Why:** removing location and camera data is intended. But `strip_jpeg_metadata` (`src-tauri/src/storage/pipeline/exif.rs:91`) removes the whole EXIF block, which also holds the rotation, and all `APP2` blocks, which hold the colour profile.

**Tested:** both were gone from the downloaded photo.

**Suggested fix:** write a new, small EXIF block with only the rotation, and keep `APP2` blocks that start with `ICC_PROFILE`. PNG files have the same rotation problem with `eXIf`. Say in the upload window that metadata is removed.

**How to test:** upload a rotated photo with location data and a colour profile. The rotation and profile must survive, and the location must be gone.

### 8. Key files aren't detected on macOS

**What happens:** on a Mac, the app doesn't notice when a USB drive is plugged in or removed. The key file has to be picked by hand.

**Why:** the code for it is empty (`src-tauri/src/auth/device_monitor/macos.rs:91-99`) and logs a warning.

**Suggested fix:** fill in the two callbacks so they send the same events as on Windows and Linux. Until then, say on the download page that it doesn't work on macOS.

**How to test:** needs a Mac and a USB drive.

### 9. Large photos are read into memory all at once

**What happens:** other files are read in small pieces, but a photo is read whole, and then copied once more without metadata. A very large image can use a lot of memory. Any file that starts with the bytes `FF D8` is treated as a JPEG.

**Where:** `strip_exif_if_image` (`src-tauri/src/storage/vault_ops/upload_file.rs:21-44`) and `src-tauri/src/storage/pipeline/encrypt_file.rs:33-37`.

**Suggested fix:** set a limit, and remove metadata in small pieces above it. Check three bytes (`FF D8 FF`) instead of two.

**How to test:** upload an image above the limit and check that it comes back intact and without location data.

### 10. Clean-up after a failed photo upload isn't waited for

**What happens:** if encryption fails halfway through a photo, the finished pieces are deleted by a task nobody waits for. If the app closes first, they stay on disk. They are encrypted, so it only wastes space.

**Where:** `encrypt_bytes` (`src-tauri/src/storage/pipeline/encrypt_file.rs:209-217`). `encrypt_file_inner` in the same file waits for its clean-up.

**Suggested fix:** do the same as `encrypt_file_inner`.

**How to test:** make the second piece fail and check that no pieces are left when the function returns.

### 11. Two devices that sync at the same moment can overwrite each other

**What happens:** the app reads the counter in the cloud and uploads afterwards. If two devices do this at the same moment, both see the old counter, and the last one wins without a conflict.

**Where:** `push_vault` (`src-tauri/src/storage/cloud/sync.rs:517-549`).

**Suggested fix:** read the cloud's manifest again after the upload and warn if it isn't the one just sent. A real lock is hard, because the cloud services work differently.

**How to test:** let a second device sync between the read and the upload in a test cloud.

### 12. The database allows more than one primary destination

**What happens:** nothing today, because the app checks it. A bug there could give two primary destinations or none.

**Where:** `destination_sessions` in `src-tauri/src/storage/schema.rs:59-75`.

**Suggested fix:** a unique index on `is_primary` where it is 1. This needs a new schema version.

**How to test:** adding a second primary destination must fail, and old vaults must still open.

### 13. Wrong comments and outdated docs

None of these change how the app works.

**Comments in the code** (under `src-tauri/`):

- `src/crypto/recovery_wrap.rs:6-7` says the AAD is empty, but it is a prefix and the vault ID.
- `src/storage/cloud/manifest_backup.rs:44` says "SQLCipher plaintext export failed", but the export is encrypted.
- `src/sharing/cloud.rs:1-7` says files are copied and never decrypted, but they are encrypted again with a new key.
- `src/storage/cloud/rclone.rs:248`: `cleanup_session_artifacts` promises to clean up and does nothing. The real clean-up is in `destination_session.rs`.
- `src/ui/sync_commands.rs:1186`: the "Phase 6.5 note" says missing blobs aren't fetched, but they are fetched from the primary destination.
- `src/ui/sync_commands.rs:728`: the comment on `pull_and_reconcile` says that it fetches missing blobs, but it only fetches the manifest.
- `src/ui/video_stream.rs:6` says only one chunk is in memory at a time.
- `benches/crypto_benchmarks.rs:5` says "Bilag C" and means D. Lines 71-93 also copy the data inside the timed part, so the results are slightly too slow.

**Docs:**

- `docs/research/file-sharing-cryptography.md` credits CMT-1 and CMT-4 to the wrong paper. The names are from Bellare and Hoang (2022), not Chan and Rogaway.
- `docs/guides/glossary.md` and `docs/guides/security-model.md` (three places) describe a file called `local-vault-params.json`, which the cloud's header is compared with. The app has no such file. A vault that is on the computer is protected in another way: it is unlocked with the header saved there, never with the one in the cloud.
- `docs/how-it-works/cloud-sync.md`, `docs/how-it-works/unlocking.md` and the glossary say or suggest that the vault header in the cloud holds the key file's fingerprint, but it is removed before the upload.
- `docs/how-it-works/cloud-sync.md` says that the header only shows the Argon2id settings. It also shows what issue 22 describes.
- The diagram in `docs/how-it-works/cloud-sync.md` says that a sync stops when the cloud has an older copy, but it doesn't, see issue 23.

**Added after the review on 26 December 2026:**

- The numbers of commands in the comments in `src/lib.rs` and `src/ui/mod.rs` are wrong.

**Leftover code:** 30 `allow(dead_code)`, unused parameters in `pull_vault`, the command `recover_from_cloud`, which the window never calls, and `VaultHeaderTrustPolicy::ExistingDevice` and `AuthUserStore`, which only the tests use.

### 39. A vault can be created without choosing a folder

**What happens:** the form for a new vault starts with "Local Filesystem" and no folder, and it lets you continue like that. The vault opens, but nothing can be saved outside it. Sync only says "Manifest backup error", and setting up a recovery phrase in Settings only says "Vault configuration error".

**Why:** `validate_vault_creation_form` (`src/auth.rs:268`) checks the name, password and key file, but not the storage. The backend saves the empty folder too, and only writes "path is empty" to the log when it tries to use it (`src-tauri/src/ui/auth_commands.rs:267`).

**Suggested fix:** require a folder, or the matching fields for the other storage types, both in the form and in `create_vault`. The two messages should also say what is wrong.

**How to test:** a unit test for the form, and one that `create_vault` refuses an empty folder. The e2e tests create their vault without a folder today, so they need one too.

### 41. Starting the app twice removes the first one's cloud login

**What happens:** if Arx Runa is started while it is already open, the new one deletes the temporary folder with the first one's `rclone.conf`. The first one can then no longer reach the cloud until the vault is locked and opened again.

**Why:** the clean-up at the start (`src-tauri/src/lib.rs`) removes every folder named `arx-runa-` plus 16 characters, without checking that it is left over from a crash. Nothing stops the app from being started twice.

**Suggested fix:** let a second start show the window that is already open, for example with Tauri's single-instance plugin.

**How to test:** start the app twice with a cloud vault open in the first, and sync.

### 42. A backup can fail partly without telling you

**What happens:** if the manifest or the vault header can't be uploaded to a backup, or the backup folder can't be checked, the backup still counts as successful. The files are there, but a recovery from that backup gives an older version of the vault, or none if it was the first backup.

**Why:** `sync_to_destination` (`src-tauri/src/ui/sync_commands.rs`) only writes these errors to the log. Only blobs that fail during the upload to the backup are counted. A blob that can't be fetched from the primary storage first isn't. If it is missing there, it is also removed from the queue, so the backup never gets it and nobody is told that the primary storage has lost a file.

**Suggested fix:** count all of them as a failed backup, so they show up like failed blobs do. **How to test:** let the upload of the manifest fail in the mock cloud, and check the result.

### 43. An empty vault folder is left behind if the key file already exists

`create_vault` (`src-tauri/src/ui/auth_commands.rs`) makes the vault's folder before it checks whether there is already a key file at the chosen place. If there is, it stops and leaves the empty folder. It does no harm.

**Fix:** check for the key file first. **Test:** no new folder after the error.

### 44. OneDrive still depends on rclone's shared login

Google Drive uses a client ID that each user makes, so nobody else can cut off their access. OneDrive still uses the one that rclone shares between all its users (`create_oauth_remote` in `src-tauri/src/storage/cloud/wizard.rs`). It works today, but if it is shut down, like rclone's shared Google ID, users can't reach their files through Arx Runa until they sign in another way.

**Suggested fix:** let users enter their own Microsoft client ID, as for Google Drive. **How to test:** the same tests as for Google Drive.

### 45. A vault header that can't be read is replaced

Before writing to a storage folder, the app checks which vault is in it (`refuse_another_vaults_folder` in `src-tauri/src/storage/cloud/sync.rs`). If the header there can't be read, the app takes it for a damaged one and replaces it, because that repairs the vault. But it could also belong to another vault, made by a newer version of the app.

There is no newer header format today, so this can't happen yet. **Fix it before the format changes:** stop if the header has an unknown `schema_version`, and only replace it if it isn't valid JSON. **Test:** a header with a higher version must still be there afterwards.

### 46. Three cloud steps haven't been tried on a real cloud

They have automatic tests with a simulated cloud, but nobody has tried them on a real one:

- Changing the Google login of a vault that is in use.
- Creating or syncing a second vault in a folder that already has one. It must be refused.
- Moving a vault to another storage.

**How to test:** use a test vault without important files, and check afterwards that it can be recovered on another device.

### 47. Recovery deletes the vault's database if the key file already exists

**What happens:** you recover a vault with a key file on a computer that has the vault, and choose a folder that already has an `arx-runa.key`. The recovery fails, and the vault's database on the computer is deleted. Files that haven't been synced are lost, and a vault that was never synced is lost completely.

**Why:** `recover_with_phrase` (`src-tauri/src/auth/ceremonies/recover_with_phrase.rs`) never replaces a key file, so it stops when there is one. It then removes the database, to clean up after a download. But it also does that when the database was there before the recovery.

**Tested:** the recovery returned an error, and `vault.db` was gone.

**Until it's fixed:** choose a folder without a key file.

**Suggested fix:** only remove the database if this recovery downloaded it (`db_exists` is false). Also check for the key file before anything else, and tell the user that it is already there.

**How to test:** recover a vault that is on the computer, with a key file that already exists. The database must still be there and open with the old password and key file.

### 48. A password change during a sync can leave the wrong files in the cloud

**What happens:** you change the password or key file while a sync is running. The sync started with the old keys, and can finish by putting the old vault header back in the cloud. The old password then works there again, or the header no longer fits the list of files (the manifest backup). In that case the vault can't be fetched on another device at all. The app thinks that the cloud is up to date. The next sync repairs it, but if the computer is lost before that, so is the vault.

**Why:** `sync_to_cloud` and `sync_backup` hold `sync_mutex`, so only one of them runs at a time. `change_password` and `rotate_key_file` (`src-tauri/src/ui/auth_commands.rs`) don't take it.

The header and the manifest backup are also two files. If the connection drops after the first one, they don't fit each other until the next sync.

**Suggested fix:** hold `sync_mutex` during both commands, and say that a sync is running if it is taken. For the two files: keep the old pair in the cloud until both new ones are there.

**How to test:** start a sync against a slow simulated cloud, change the password, and let both finish. The copy in the cloud must open with the new password.

### 49. Backup copies keep the old password until the next sync

**What happens:** a new password or key file is only sent to the primary storage. Backup destinations still open with the old password until you click Sync, and the app doesn't say so. If you change the password because someone knows it, they can still open a backup copy that they have access to.

**Why:** `upload_changed_keys` (`src-tauri/src/auth/ceremonies/helpers.rs`) only gets the primary storage. Backup destinations are only updated by `sync_backup`.

**Suggested fix:** update the backup destinations after a key change too, or say which ones need a sync.

**How to test:** use a vault with a backup destination and change the password. The copy there must open with the new password, or the app must say that it doesn't yet.

### 50. Key files aren't detected on a new device

**What happens:** you fetch a vault with a key file on a new device, using the password and key file. From then on, that device doesn't fill in the key file when the USB drive is plugged in. It has to be picked by hand at every unlock.

**Why:** the app finds the key file by its fingerprint (`key_file_blake3`), which is removed from the header before it is sent to the cloud. `recover_vault_from_cloud` (`src-tauri/src/ui/auth_commands.rs`) saves the cloud's header on the new device without adding it again. Recovery with the phrase does add it.

**Suggested fix:** calculate the fingerprint from the key file that was used, and save it in the local header when the recovery has worked.

**How to test:** fetch a key file vault on a new device. The saved header must have the fingerprint, and the one in the cloud must not.

### 51. Fetching a vault from the cloud can delete files that haven't been synced

**What happens:** if a vault's folder on the computer has lost its `vault-header.json`, the vault isn't shown in the app. The natural next step is "Recover vault from cloud", but that deletes the whole folder first, with the database and the files that wait to be uploaded. It happens before the password is checked, so a wrong password or a lost connection leaves nothing on the computer. It is rare, because something must have removed the header first.

If the header is there but can't be read, the vault isn't shown either, and the recovery stops with "already exists on this device". Then the vault can't be opened or fetched.

**Why:** `recover_vault_from_cloud` and `recover_vault_from_cloud_with_phrase` (`src-tauri/src/ui/auth_commands.rs`) take a folder without both files for a leftover, and remove it with `remove_dir_all`.

**Until it's fixed:** copy the vault's folder to another place before you fetch the vault.

**Suggested fix:** never delete a folder that has a `vault.db`. Rename it instead and tell the user, and do the same when the header can't be read. The header in the cloud may also fit the database that is there, so that could be tried first.

**How to test:** remove the header from a vault with a file that waits to be uploaded, and fetch the vault, both with the right and a wrong password. The database and the waiting file must still be there.

### 52. A fetched vault doesn't use the storage you chose

**What happens:** you choose a storage when you fetch a vault on a new device. It is only used for the recovery itself. Afterwards the app uses the primary storage that is saved in the vault. If that one is gone, the app says that the recovery worked, but files can't be opened or synced. This happens when you:

- fetch from a backup destination because the primary storage is lost
- have moved the vault's folder, or the drive has another letter or path on the new computer
- sign in again because the old login no longer works

**Why:** `post_recovery_setup` (`src-tauri/src/ui/auth_commands.rs`) only saves the chosen storage if the fetched database has no primary destination, and it normally has one.

**Until it's fixed:** add the storage under destinations and make it the primary one.

**Suggested fix:** compare the chosen storage with the saved one. If they differ, ask which one to use from now on.

**How to test:** fetch a vault from a backup destination while the primary one is unreachable. Files must open, and the next sync must go to the storage that was chosen.

### 53. Files from an interrupted sync never reach the backups

**What happens:** a sync stops halfway, for example because the connection drops. The files that were already uploaded are in the primary storage, but they are never copied to the backup destinations, also not by later syncs. The backup shows no failures and nothing waiting. If you recover from that backup, the files are in the list but can't be opened.

It is worst when you change provider as `docs/use-cases/use-case-5-multi-destination-backup.md` describes: add the new one as a backup, sync, make it the primary and delete the old one. The missing files are lost if the old storage is emptied.

**Why:** `push_active_vault` (`src-tauri/src/ui/sync_commands.rs:58`) adds the uploaded files to the backup queue after `push_vault` has succeeded. If `push_vault` fails, it returns before that. The files are no longer waiting in `pending/`, so the next sync doesn't upload them again and doesn't add them either. `sync_to_destination` lists what is in a mirror, but only to delete from it. `set_primary_destination` doesn't check that the new primary has all files.

**Tested:** two files and one backup, where the upload of one file failed once. After the next sync both files were in the primary storage, but only one was in the queue. Making a backup the primary was only read.

**Until it's fixed:** after a sync that failed, remove the backup destination and add it again. That puts all files in the queue. Do it before you make a backup the primary.

**Suggested fix:** add the waiting files to the queue before the upload starts. Also compare the list of files in the backup with the vault and add what is missing, so backups that already have the problem are repaired. Don't let a destination become the primary while files are waiting for it.

**How to test:** let one of two uploads fail in the mock cloud, and sync again. Both files must be in the queue for the backup.

### 54. A file added during "Pull & Sync" can disappear

**What happens:** you add a file while "Pull & Sync" or "Pull latest" is running. The upload says it worked, but the file isn't in the vault afterwards. The encrypted copy on the computer is deleted the next time the vault is opened. New folders and other changes made in the same seconds are lost too.

**Why:** `pull_and_reconcile` (`src-tauri/src/ui/sync_commands.rs:733`) first notes which files wait to be uploaded, then downloads the cloud's database and replaces the local one. Nothing stops `upload_file` from writing to the old database in between. `pull_and_reconcile` and `migrate_vault` don't take `sync_mutex` either, although `sync_to_cloud` and `sync_backup` do.

**Suggested fix:** hold `sync_mutex` in both commands, and make everything that changes the vault wait until the database has been replaced.

**How to test:** pull from a slow simulated cloud, upload a file while it downloads, and check that the file is there afterwards. The work must be moved out of the command first (issue 61), because a command can't run in a scenario test.

### 55. Previewing a shared file writes it unencrypted to disk

**What happens:** when you click a file that someone has shared with you to preview it, the decrypted file is written to the computer's temporary folder, read back and deleted. It isn't overwritten, so it may be possible to restore it, and it stays there if the app stops at that moment. This breaks invariant 7, the first rule in `CLAUDE.md` and what `docs/how-it-works/file-encryption.md` promises. Your own files aren't affected: they are decrypted in memory only.

**Why:** `get_received_share_content` (`src-tauri/src/ui/sharing_commands.rs:1030`) uses `decrypt_received_share_blobs`, which can only write to a file. It is a second version of the decryption in `storage::pipeline`, and it has two more problems:

- It compares each blob's checksum with one it has just calculated from the same blob, so the check always passes. The encryption still finds changed data.
- When you save a shared file as `photo.jpg`, it first writes to `photo.tmp` in the same folder. If you already have a file with that name, it is lost. Downloads of your own files use a random name.

**Suggested fix:** move the decryption to `sharing`, and give it one version for memory and one for a file, as `decrypt_file_to_memory` and `decrypt_file` do. Use a random name for the temporary file.

**How to test:** preview a shared file, and check that no file is created in the temporary folder. Save one next to an existing `.tmp` file, which must still be there. `security_audit.rs` should cover previews of shared files too.

### 56. A vault can't be fetched from a folder or drive with the password

**What happens:** "Recover Vault from Cloud" lets you choose "Local Filesystem" and "External Drive". With the password, both stop with "Invalid rclone config". So a backup on an external drive can only be used with the recovery phrase, and a vault without a phrase can't be fetched from it in the app.

**Why:** `recover_vault_from_cloud` (`src-tauri/src/ui/auth_commands.rs:1134`) always expects a cloud login, and a folder has none. `recover_vault_from_cloud_with_phrase` handles both. The two are almost the same code, and only one of them got the fix.

**Tested:** only the check that stops it, with the empty login that a folder has. The rest was read.

**Suggested fix:** share the code that connects to the storage and prepares the vault's folder, so there is only one version. Issues 50, 51 and 52 are in the same two functions, so fix them together.

**How to test:** make a backup in a folder, and fetch the vault from it on a new device, both with the password and with the phrase.

### 57. The OneDrive login stops working after about 90 days

**What happens:** about 90 days after you signed in to OneDrive, the app can't reach your files, also if you use it every day. There is no button to sign in again, as there is for Google Drive. The files are still in OneDrive.

**Why:** a [OneDrive login lasts 90 days](https://learn.microsoft.com/en-us/entra/identity-platform/refresh-tokens), and Microsoft gives rclone a new one each time it is used. rclone saves it in `rclone.conf`, but the app deletes that file when the vault is locked and never copies the new login to the vault. Every session starts with the one from the first day. This follows from the code and Microsoft's documentation. Nobody has waited 90 days to see it.

**Suggested fix:** read the login from `rclone.conf` before it is deleted, both with the lock button and the automatic lock, and save it if it has changed. Also let OneDrive users sign in again, by making `replace_google_drive_login` work for both.

**How to test:** change the login in `rclone.conf` during a session, lock and unlock. The new one must be used.

### 58. The automatic lock stops a long sync

**What happens:** the vault locks after 15 minutes without a click, also while it is syncing. The rest of the upload fails, because the cloud login is deleted. A first sync of many files easily takes longer than that. The files aren't lost, and the next sync continues where it stopped, but see issue 53. A video that plays for more than 15 minutes is stopped in the same way.

**Why:** `SessionManager::begin_operation` exists to hold the lock back, and `.claude/rules/auth.md` says that long operations must use it. Only the password, key file and recovery phrase changes do. Sync, backup, upload and download only restart the 15 minutes when they begin, and `video_stream.rs` never does.

**Suggested fix:**

- Call `begin_operation` in all long commands, so the automatic lock waits for them. Restart the 15 minutes when they end, and when a video asks for more data.
- The lock button must still work within seconds. With `begin_operation` alone, it would wait for the whole sync. So let `lock` send a stop signal: key changes are finished first, but sync, backup, upload and download stop between two blobs. A running rclone must be stopped too. Today `run_rclone` only does that when its time is up.
- Fix issue 53 first, because locking during a sync is the same as an interrupted sync.

**How to test:** use a session with a short time limit and a slow simulated cloud. The sync must finish, and the vault must lock afterwards. Then lock during a sync: the vault must lock within a few seconds, and the next sync must upload the rest.

### 59. Removing the USB drive doesn't lock the vault

**What happens:** `docs/how-it-works/unlocking.md` (the text and the diagram) says that a vault with a key file locks at once when the USB drive is removed. It doesn't. The vault stays open until you lock it or 15 minutes have passed.

**Why:** the app sends a `device-event` when a drive is removed, but the only code that listens (`src/auth.rs:98`) is on the login page and ignores it.

**Suggested fix:** decide which one is right. Either lock the vault in the backend when the drive with the key file is removed, or correct the page. Locking is safer, but it would also stop a sync, and it can't work on macOS before issue 8 is fixed. Correct the page until then.

**How to test:** unlock with a key file from a simulated drive and remove it. The vault must lock, and it must stay open when another drive is removed.

### 60. Cloud logins can stay on disk after a crash

**What happens:** besides `rclone.conf`, the app makes files with cloud logins in the vault's `staging` folder: during a backup, a move to another storage, a new Google login and for shared files. If the app stops in the middle, the file stays there until the same step runs again, or for good. The clean-up at the start only looks in the temporary folder.

**Why:** they are deleted by hand after use, in `sync_commands.rs:1073` and `:1575`, `destination_commands.rs:561`, `sharing_commands.rs:1196` and `sharing/cloud.rs:452`. Some errors also skip the clean-up, for example when `build_destination_transport` fails after it has written the file. In `sync_backup`, that error also stops the backups that come after it. The file in `sharing/cloud.rs` is written without limiting it to the user.

**Suggested fix:** use `TemporaryRcloneConfig` in all five places. It deletes the file on errors too, and its folder is found by the clean-up at the start. Delete old `.conf` files in `staging` when the vault is opened.

**How to test:** leave a `.conf` file in `staging` and open the vault: it must be gone. Let each step fail halfway and check that no file is left.

### 61. The command files hold logic that belongs in the backend

**What happens:** nothing today, but it makes mistakes easier to make and harder to test. `.claude/rules/tauri.md` says that commands only check input, call the backend and translate errors. Several do much more:

- `sync_commands.rs`, `sharing_commands.rs` and `auth_commands.rs` have 1,500 to 1,700 lines each without tests. Twelve commands in them are longer than 100 lines, and `check_share_receipts` is 283.
- `sharing_commands.rs` has its own SQL in eight places, and its own decryption (issue 55).
- The code that builds a cloud connection is repeated six times, and the two ways to fetch a vault are nearly the same (issue 56).
- Commands need a running app, so the scenario tests can't reach what is inside them. Issues 5 and 51-56 are all in such code.

Smaller points about the structure:

- `auth/session/manager.rs` uses `ui::vault_paths`, so the backend depends on the window's code.
- `storage` and `sharing` depend on each other, because `storage/cloud/rclone.rs` makes the logins for shares.
- `auth` and `storage` depend on each other, but only because of `AuthUserStore`, which only the tests use (issue 13). Without it, `storage` doesn't need `auth`.
- Three functions write files that only the user can read, and they differ on Windows. The one in `auth/staging.rs` protects the file before anything is written, and wipes its copy of the content from memory. The one in `storage/staging.rs` protects the file after writing and doesn't wipe, although it writes `rclone.conf`. The one in `storage/cloud/vault_header_io.rs` doesn't protect the file on Windows, but it only writes the vault header, which isn't secret.
- Two files are called `staging.rs`, and the one in `auth` is mostly about writing files.

**Suggested fix:** don't do it all at once. Move the logic when an issue in it is fixed, with a scenario test. A good order is:

1. `vault_paths` to `platform`, and one function there that writes private files, made from the one in `auth/staging.rs`. Remove `AuthUserStore`.
2. One function that builds a cloud connection, and one that fetches a vault.
3. Pull and backup to `storage::cloud`.
4. Receipts, SQL and decryption to `sharing`.
5. Split `storage/sqlcipher.rs` (2,200 lines without tests) by subject. `storage/sharing.rs` already shows how.

**How to test:** the existing tests must still pass, and the moved code gets scenario tests.

### 62. Two test runs at the same time make each other fail

**What happens:** if the backend tests run twice at the same time, for example from two Claude sessions, a few of them fail at random. It looks like a bug in the code, but nothing is wrong with the app.

**Why:** all test runs share the folder `arx_runa_unit_tests` in the temporary folder (`application_directory` in `src-tauri/src/platform/application_directories.rs`), and some files in it have fixed names. `ceremony_lock` only keeps tests in the same run apart.

**Tested:** two runs at the same time gave 2 and 5 failures out of 976. With a temporary folder for each run, both passed.

**Until it's fixed:** set `TMP` and `TEMP` (`TMPDIR` on macOS and Linux) to a different folder for each run.

**Suggested fix:** put the process ID in the folder's name, and delete the folder when the tests are done. Update `docs/guides/development.md`, which names the folder.

**How to test:** run the backend tests twice at the same time. Both must pass.

### 63. The "click here to authorize" link does nothing

**What happens:** when you connect Google Drive or OneDrive, the app opens your browser. If that fails, it shows the link "click here to authorize", but nothing happens when you click it. You can't sign in then.

**Why:** the link in `src/components/destination_selector.rs:780` is an ordinary link. `tauri-plugin-opener` catches the click and tries to open the page itself, but the window doesn't have permission for that. Other links use the app's own `open_url` command, which works.

**Tested:** the call that the link ends in was refused in the running app. The link itself wasn't clicked.

**Suggested fix:** make it a button that calls `open_url`, like "How to get them" in the same file. Don't give the window the permission.

**How to test:** start a sign-in, click the link and check that the browser opens.

### 64. Revoked and expired shares can stay open

**What happens:** there are three ways a share can stay open longer than you think:

- **Expired shares** are only cleaned up at the end of "Pull & Sync" or "Pull latest", not by a normal sync as `docs/how-it-works/file-sharing.md` says. If you only use one device, that may never happen. On Backblaze B2 the login in the share expires by itself, but on Google Drive it doesn't. The other person's app refuses to open the share, but the login still works outside the app.
- **When someone else still has the same file shared**, the files must stay in the cloud, so only the login keeps the first person out. When a share expires, the login isn't removed. When you revoke it and removing the login fails, the app still says that it worked, and the share can't be revoked again.
- **If revoking fails completely**, the window doesn't show an error.

**Why:** `sweep_expired_shares` (`src-tauri/src/ui/sharing_commands.rs:149`) is only called by `pull_and_reconcile`, and only calls `sharing::revoke_share`, which doesn't know about logins. The command `revoke_share` (`:623`) removes the login after the share has been marked as revoked, and `cleanup_gdrive_share_permission` and `cleanup_b2_share_key` don't return errors. `src/shares.rs:285` ignores the error.

**Suggested fix:** put all of it in one function in `sharing`: delete the files, remove the login, and mark the share as revoked last. If a step fails, the share stays active, so it can be tried again. Use the function for expired shares too, call it after every sync, and show errors in the window.

**How to test:** share a file with two contacts, let the removal of the login fail in the mock cloud and revoke one. The share must still be active, and an error must be returned. Let a share expire and run a normal sync: its login must be removed.

### 65. You can't see who a shared file is from

**What happens:** the window has a line that says "From:" and the name of the contact, but it is never shown. The package doesn't prove who made it either. Anyone who has your public key can make a package for you and put another person's public key in it as the sender.

**Why:** `import_share_package` (`src-tauri/src/sharing/packages.rs:146`) always saves the sender as `None`. The packages use the Base mode of HPKE, which hides the contents but doesn't say who sent them. `docs/research/file-sharing-cryptography.md` left this open under "HPKE sender authentication".

**Suggested fix:** do both parts together. Use the Auth mode of HPKE, where the sender's private key is part of the encryption, and then find the contact by that key. If only the name is added, anyone can pretend to be one of your contacts. This changes the format of the packages, so it fits well with issue 20. Correct `docs/guides/security-model.md` too: it says that only people you gave your public key to can make packages for you, but the key can be passed on.

**How to test:** a package from a contact must show the contact's name. A package with a contact's public key, but made without their private key, must be refused.

### 66. Sleep doesn't lock the vault, and memory can end up on disk

**What happens:** the vault stays open when the computer goes to sleep. If the computer hibernates, everything in memory is saved to disk, also the keys. Decrypted files can be saved to disk without that, because the system may move memory to the disk when it runs low. The app doesn't write any of this itself.

**Why:** nothing in the app listens for sleep. Only the keys are locked in memory (`src-tauri/src/memory/secure_buffer.rs`), and that lock doesn't cover hibernation. Large files can't be locked the same way, because systems limit how much memory a program may lock.

**Suggested fix:** lock the vault when the system says it is going to sleep, on all three systems, and explain in `docs/guides/security-model.md` what the app can't control. Encrypting the whole disk protects against the rest.

**How to test:** send the "going to sleep" event in a test and check that the vault is locked. By hand: put the computer to sleep with an open vault and wake it.

## Security and privacy improvements

None of these is known to have exposed anyone's files. Some are limits of the design that can be made smaller.

### 15. Three points that aren't described here

There are two smaller points about the app and its build. The repo is public, so they are described in the security report outside the repo (finding 6) until they are fixed.

A third point is described in `.claude/reviews/`, which git ignores, so it is only on the maintainer's computer.

### 16. Decrypted files are sent to the window as text

When you open a file, its contents are sent to the window as base64 text in a normal `String`, which isn't wiped from memory afterwards. **Where:** `src-tauri/src/ui/file_commands.rs:468`, `src-tauri/src/ui/sharing_commands.rs:1142`, `src-tauri/src/ui/types/file_content.rs:12`.

**Fix:** send files through the `arxvault://` address that video already uses, or at least wipe the text on the Rust side. The video code also has one copy that Tauri owns and the app can't wipe (`src-tauri/src/ui/video_stream.rs:182-186`). That one is accepted.

**Test:** open a file, lock the vault, and look for known text from the file in a memory dump, with the tools in `docs/notes/zero-trace-forensic-tools.md`.

### 18. `rclone.conf` is on disk while the vault is open

The login for the cloud is in a file while the vault is open. It is in a randomly named temporary folder that only you can read, it is deleted when the vault is locked, and leftovers from a crash are deleted at the next start. Backups and shared files use other files, see issue 60.

**Fix:** run rclone in the background and give it the login in memory. See `docs/notes/rclone-in-memory-daemon.md`. **Test:** no `rclone.conf` on disk during upload, download and sharing.

### 19. Contact fingerprints are short and can't be marked as verified

The fingerprint you compare with a contact is the first 8 bytes of a SHA-256 hash (`src-tauri/src/sharing/identity.rs:19`). The app doesn't remember whether you compared it.

**Fix:** show at least 16 bytes, let the user mark a contact as verified, and warn if a contact's key changes. **Test:** a changed key must remove the mark.

### 20. The commitment in share packages differs from the paper

Share packages use a construction based on CTX by Chan and Rogaway. In the paper, the hash covers the key, nonce, additional data and the normal tag. The code hashes the key, nonce and the whole ciphertext, and leaves out the additional data (`src-tauri/src/sharing/ctx_aead.rs:33-60`). That is fine as long as the additional data is always empty, as it is now.

**Fix:** add the additional data to the hash, or make the function refuse anything but empty data. `blake3::keyed_hash` would also be cleaner. A new hash changes the format, so old packages need a version number. **Test:** the same package with other additional data must be rejected, and old packages must still open.

### 21. Argon2id only uses one processor core

The setting `p=4` is part of the calculation, but the `argon2` 0.5.3 package runs all four parts on one core. Unlocking takes longer than it needs to, while someone guessing passwords can use all their cores.

**Fix:** version 0.6.0 has a `parallel` feature. The result is the same, so old vaults still open. The time saved could be used for stronger settings. **Test:** the same password must give the same key before and after.

### 22. The cloud can see the tier and the recovery method

`vault-header.json` has to be readable before the vault is open. It shows whether the vault uses a key file (`tier`) and whether it has a recovery phrase (`method: "bip39"`). It doesn't show any keys.

**Fix:** always have the same number of recovery slots, filled with random data when unused, and without a method name. The tier can't be hidden as easily, because the app needs it to know what to ask for. **Test:** headers with and without a phrase must look alike.

### 23. An old copy in the cloud isn't noticed

A sync only stops when the counter in the cloud is higher than the local one (`src-tauri/src/storage/cloud/sync.rs:548`). If the cloud has an older copy than last time, for example after a restore at the provider, it is overwritten without a message.

**Fix:** save the last counter seen in the cloud and tell the user if it has gone down. **Test:** put an old manifest back in a test cloud and sync.

### 24. Videos, HEIC and TIFF files keep their metadata

Location and camera data is only removed from JPEG and PNG. iPhone photos are often HEIC. The files are encrypted, so the cloud can't see it, but the people you share with can.

**Fix:** say so when sharing, and add HEIC and MP4 first. **Test:** upload a file with location data and check that it is gone.

### 25. One error type sends its text straight to the window

`SharingError::NotSupported` sends its text on unchanged (`src-tauri/src/ui/error.rs:125, 210`). Today the text is always written in the code, so nothing leaks. Later code could put something private in it.

**Fix:** use fixed reasons instead of free text. **Test:** each reason gives the expected message.

### 38. Weak password settings from the cloud give no warning

On a new device, the Argon2id settings come from `vault-header.json` in the cloud, because there is no local copy to compare with. Settings below OWASP's minimum are rejected (`src-tauri/src/storage/cloud/vault_header.rs:224`), but settings between the minimum and the app's own defaults are accepted without a word. The app only creates vaults with its defaults, so weaker settings mean that someone changed the file.

**Fix:** tell the user before they type the password. **Test:** a header with weaker settings gives the warning, and one with the defaults doesn't.

---

## Ideas for later

| No. | Idea | Note |
|-----|------|------|
| 26 | Hardware keys such as YubiKey | FIDO2 with `hmac-secret` can give the same secret every time, so it could replace the key file. The report says it can't, but that is only true for the signature. |
| 27 | Sharing with a group | One encrypted file and one key package per person. See `docs/notes/future-multi-user-manifest-design.md`. |
| 28 | Padmé padding | Less wasted space than today. Should be a choice, because it shows more about file sizes. |
| 29 | New key for a single file | The design allows it, but nothing in the app does it. |
| 30 | Hide upload times | The cloud can see when files are uploaded. Uploading at fixed times would hide some of it. |
| 31 | Several vaults open at the same time | |
| 32 | Windows for commands that already exist | Moving to another cloud and recovering from the cloud. |
| 33 | Merge single files in a conflict | Instead of only making a "(conflicted copy)". Builds on issue 5. |
| 34 | Shares that update | Today a share is a copy from the moment it was made. |
| 35 | Sharing from OneDrive | Not possible today without an account for the receiver. See `docs/notes/gdrive-onedrive-sharing-feasibility.md`. |
| 36 | A written manual test | Creating a key file vault, recovery and picking files can't be tested automatically, and no scan replaces trying the app. |
| 37 | A security test by someone else | Nobody outside the project has tested the app. |

**Limits that are chosen, not bugs:**

- If you lose both the key file and the recovery phrase, nobody can open the vault.
- Revoking a share can't remove a file that has already been downloaded.
- If a contact's private key is stolen, old share packages to that contact can be opened (no forward secrecy).

---

## Checked and not a problem

So nobody has to check these again:

- **"The backup writes an unencrypted database to disk":** wrong. The file has no SQLite header and no readable table names, and it only opens with the vault's key. Tested.
- **"`pull_vault` is dead code":** wrong. It is called from `src-tauri/src/ui/sync_commands.rs:701`, but nothing in the window starts it.
- **"A backup destination can't get files that are no longer on the computer":** wrong. They are fetched from the primary destination.
- **"Folders can't be deleted" and "Files aren't private to the user on Windows":** both are in place.
- **The security reviews from May 2026** (kept outside the repo):
  - Fixed: A-001, B-001, C-001 to C-005, D-001, D-002, E-001, E-002, F-001, G-002 to G-004 and H-001 to H-003. D-003 is mostly fixed.
  - Accepted: G-001, see issue 16.
  - Still open, but harmless today: C-006, see issue 25.
  - No longer relevant: H-004 and H-005, because the code is gone. B-002 was only information.
