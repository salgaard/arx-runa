# Known Issues

This is a list of everything known to be wrong or worth improving in Arx Runa. It was collected on 25 December 2026 from the project's own reviews, the exam preparation and a new check of the code. Nothing on it has been fixed yet unless the text says so.

Every point was checked against `master` with pull request #51 included. Line numbers are from that version, so search for the function name if they have moved.

**How to use it:** each point has a number, so "fix issue 3" is enough to start on it. When an issue is fixed, delete it here in the same pull request and leave the other numbers as they are. That is why some numbers are missing.

**Next number: 53.** A new issue gets this number, and then the number here goes up by one. It never goes down, also when issues are fixed, so no number is used twice. Put the new issue in the overview by importance, and its description below in number order.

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
| 2 | A device with the old password overwrites the vault in the cloud | Tested | Medium |
| 48 | A password change during a sync can leave the wrong files in the cloud | Read | Small |
| 49 | Backup copies keep the old password until the next sync | Read | Medium |
| 5 | "Pull & Sync" throws away local changes | Partly tested | Large |
| 4 | Shared files stop working after a new password, new key file or recovery | Tested | Medium |
| 51 | Fetching a vault from the cloud can delete files that haven't been synced | Read | Small |
| 42 | A backup can fail partly without telling you | Read | Small |
| 11 | Two devices that sync at the same moment can overwrite each other | Read | Large |

### Doesn't work as it should

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 6 | Key file vaults can't be managed from Settings after unlocking | Read | Small |
| 52 | A fetched vault doesn't use the storage you chose | Read | Medium |
| 39 | A vault can be created without choosing a folder | Tested | Small |
| 7 | Photos lose their rotation and colour profile | Tested | Small |
| 41 | Starting the app twice removes the first one's cloud login | Read | Small |
| 44 | OneDrive still depends on rclone's shared login | Read | Medium |
| 8 | Key files aren't detected on macOS | Read | Medium |
| 50 | Key files aren't detected on a new device | Read | Small |
| 46 | Three cloud steps haven't been tried on a real cloud | Not tried | Small |
| 9 | Large photos are read into memory all at once | Read | Small |

### Security and privacy

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 15 | Two points that aren't described here | Read | Small |
| 38 | Weak password settings from the cloud give no warning | Read | Small |
| 23 | An old copy in the cloud isn't noticed | Read | Medium |
| 19 | Contact fingerprints are short and can't be marked as verified | Read | Medium |
| 24 | Videos, HEIC and TIFF files keep their metadata | Read | Medium |
| 16 | Decrypted files are sent to the window as text | Read | Medium |
| 18 | `rclone.conf` is on disk while the vault is open | Read | Large |
| 17 | Some copies of keys aren't wiped from memory | Read | Small |
| 22 | The cloud can see the tier and the recovery method | Read | Medium |
| 21 | Argon2id only uses one processor core | Read | Small |

### Harmless today

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 45 | A vault header that can't be read is replaced | Read | Small |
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
- `src/ui/video_stream.rs:6` says only one chunk is in memory at a time.
- `benches/crypto_benchmarks.rs:5` says "Bilag C" and means D. Lines 71-93 also copy the data inside the timed part, so the results are slightly too slow.

**Docs:**

- `docs/research/file-sharing-cryptography.md` credits CMT-1 and CMT-4 to the wrong paper. The names are from Bellare and Hoang (2022), not Chan and Rogaway.
- `docs/guides/glossary.md` and `docs/guides/security-model.md` (three places) describe a file called `local-vault-params.json`, which the cloud's header is compared with. The app has no such file. A vault that is on the computer is protected in another way: it is unlocked with the header saved there, never with the one in the cloud.
- `docs/how-it-works/cloud-sync.md`, `docs/how-it-works/unlocking.md` and the glossary say or suggest that the vault header in the cloud holds the key file's fingerprint, but it is removed before the upload.
- `docs/how-it-works/cloud-sync.md` says that the header only shows the Argon2id settings. It also shows what issue 22 describes.
- The diagram in `docs/how-it-works/cloud-sync.md` says that a sync stops when the cloud has an older copy, but it doesn't, see issue 23.

**Leftover code:** 30 `allow(dead_code)`, unused parameters in `pull_vault`, the command `recover_from_cloud`, which the window never calls, and `VaultHeaderTrustPolicy::ExistingDevice`, which only the tests use.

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

**Why:** `sync_to_destination` (`src-tauri/src/ui/sync_commands.rs`) only writes these errors to the log. Only failed blobs are counted.

**Suggested fix:** count them as a failed backup, so they show up like failed blobs do. **How to test:** let the upload of the manifest fail in the mock cloud, and check the result.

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

## Security and privacy improvements

None of these is known to have exposed anyone's files. Some are limits of the design that can be made smaller.

### 15. Two points that aren't described here

There are two smaller points about the app and its build. The repo is public, so they are described in the security report outside the repo (finding 6) until they are fixed.

### 16. Decrypted files are sent to the window as text

When you open a file, its contents are sent to the window as base64 text in a normal `String`, which isn't wiped from memory afterwards. **Where:** `src-tauri/src/ui/file_commands.rs:468`, `src-tauri/src/ui/sharing_commands.rs:1142`, `src-tauri/src/ui/types/file_content.rs:12`.

**Fix:** send files through the `arxvault://` address that video already uses, or at least wipe the text on the Rust side. The video code also has one copy that Tauri owns and the app can't wipe (`src-tauri/src/ui/video_stream.rs:182-186`). That one is accepted.

**Test:** open a file, lock the vault, and look for known text from the file in a memory dump, with the tools in `docs/notes/zero-trace-forensic-tools.md`.

### 17. Some copies of keys aren't wiped from memory

Most keys are wiped as soon as they have been used. These copies are plain arrays that aren't: `recover_with_phrase.rs:247`, `sync_commands.rs:664, 683, 768, 813, 1076, 1332` and `manifest_backup.rs:268`. It only matters if someone can read the computer's memory.

**Fix:** put them in `Zeroizing`. **Test:** the existing tests must still pass. The change itself is checked by reading.

### 18. `rclone.conf` is on disk while the vault is open

The login for the cloud is in a file while the vault is open. It is in a randomly named temporary folder that only you can read, it is deleted when the vault is locked, and leftovers from a crash are deleted at the next start.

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
  - Fixed: B-001, C-001 to C-005, D-001, D-002, E-001, E-002, F-001, G-002 to G-004 and H-001 to H-003. D-003 is mostly fixed.
  - Partly fixed: A-001, see issue 17.
  - Accepted: G-001, see issue 16.
  - Still open, but harmless today: C-006, see issue 25.
  - No longer relevant: H-004 and H-005, because the code is gone. B-002 was only information.
