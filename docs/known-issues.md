# Known Issues

This is a list of everything known to be wrong or worth improving in Arx Runa. It was collected on 25 December 2026 from the project's own reviews, the exam preparation and a new check of the code. Nothing on it has been fixed yet unless the text says so.

Every point was checked against `master` with pull request #51 included. Line numbers are from that version, so search for the function name if they have moved.

**How to use it:** each point has a number, so "fix issue 3" is enough to start on it. When an issue is fixed, delete it here in the same pull request and leave the other numbers as they are. That is why some numbers are missing.

**How sure is it?**

- **Tested:** a temporary test showed the problem. The tests aren't in the repo, so the fix needs its own.
- **Read:** seen by reading the code, not by running it.
- **Idea:** not a problem today.
- **Not tried:** no known problem, but it still has to be tried for real.

**Size** is a rough guess. Small is a change in one or two places, medium touches several files, and large needs a design first.

## Overview

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 1 | A failed upload while the password is changed locks you out of the vault | Tested | Medium |
| 2 | A device with the old password overwrites the vault in the cloud | Tested | Medium |
| 3 | Some JPEG files are destroyed on upload | Tested | Small |
| 4 | Shared files stop working after a new password, new key file or recovery | Tested | Medium |
| 5 | "Pull & Sync" throws away local changes | Partly tested | Large |
| 6 | Key file vaults can't be managed from Settings after unlocking | Read | Small |
| 7 | Photos lose their rotation and colour profile | Tested | Small |
| 8 | Key files aren't detected on macOS | Read | Medium |
| 9 | Large photos are read into memory all at once | Read | Small |
| 10 | Clean-up after a failed photo upload isn't waited for | Read | Small |
| 11 | Two devices that sync at the same moment can overwrite each other | Read | Large |
| 12 | The database allows more than one primary destination | Read | Small |
| 13 | Wrong comments and outdated docs | Read | Small |
| 15 | Two points that aren't described here | Read | Small |
| 16 | Decrypted files are sent to the window as text | Read | Medium |
| 17 | Some copies of keys aren't wiped from memory | Read | Small |
| 18 | `rclone.conf` is on disk while the vault is open | Read | Large |
| 19 | Contact fingerprints are short and can't be marked as verified | Read | Medium |
| 20 | The commitment in share packages differs from the paper | Read | Small |
| 21 | Argon2id only uses one processor core | Read | Small |
| 22 | The cloud can see the tier and the recovery method | Read | Medium |
| 23 | An old copy in the cloud isn't noticed | Read | Medium |
| 24 | Videos, HEIC and TIFF files keep their metadata | Read | Medium |
| 25 | One error type sends its text straight to the window | Read | Small |
| 26-37 | Ideas for later | Idea | |
| 38 | Weak password settings from the cloud give no warning | Read | Small |
| 39 | A vault can be created without choosing a folder | Tested | Small |
| 41 | Starting the app twice removes the first one's cloud login | Read | Small |
| 42 | A backup can fail partly without telling you | Read | Small |
| 43 | An empty vault folder is left behind if the key file already exists | Read | Small |
| 44 | OneDrive still depends on rclone's shared login | Read | Medium |
| 45 | A vault header that can't be read is replaced | Read | Small |
| 46 | Three cloud steps haven't been tried on a real cloud | Not tried | Small |

Suggested order: 1 and 2 together, because they share a fix, then 3 and 4.

---

## Bugs

### 1. A failed upload while the password is changed locks you out of the vault

**What happens:** if a cloud is set up and the upload fails while the password is changed, the vault can't be opened again after it is locked. The old password, the new password and the recovery phrase are all rejected. Versions 0.1.7 to 0.1.10 all have the same code.

After 0.1.10, the app first checks that the storage can be reached, and changes nothing if it can't. So changing the password without internet is safe there. The problem is still there if the upload fails after that check, for example because the connection drops or the storage is full. It is also still there for an external drive that isn't plugged in, because the check can't tell that from an empty folder.

**Why:** the vault header holds the salt that turns the password into a key. The change happens in this order:

1. The database is re-encrypted with the new key.
2. The new header is uploaded. If that fails, `change_password` returns an error (`src-tauri/src/auth/ceremonies/change_password.rs:146-149`).
3. The new header is saved on the computer, but only if step 2 worked (`src-tauri/src/ui/auth_commands.rs:561-573`).

So the database needs the new salt, while the header on the computer still has the old one. A crash or power cut between steps 1 and 3 would do the same.

`rotate_key_file` has the same order (`rotate_key_file.rs:161-165`, `auth_commands.rs:645-657`). That one was only read, not tested. `recover_with_phrase` does it right: it logs a warning and continues.

**Tested:** the password was changed with a cloud where every upload fails. The saved header then opened the vault with neither the old nor the new password, and the recovery phrase gave `InvalidCredentials`.

**If it has happened to you:** don't start another password change or sync. The new header is usually still in `pending-vault-header.json` in the app's config folder (`%APPDATA%\arx-runa` on Windows). Make a backup of the vault folder, then replace the contents of the vault's `vault-header.json` with that file. In the test, that header opened the vault with the new password. For a key file vault, the fingerprint used to find the key file automatically is missing from it, so the file has to be picked by hand.

**Suggested fix:**

- Save the new header next to the old one before the database is re-encrypted, and make unlock try it if the normal header fails.
- Treat a failed upload as a warning, like recovery does, and set the flag from issue 2 so the next sync uploads the header.
- `check_pending_vault_operations` and `retry_pending_vault_operation` were meant for this, but the window never calls them, and they expect another file format than the one left behind. Remove them, or make them work.

**How to test:** change the password with a cloud that fails, lock, and unlock from the files on disk with the new password. Do the same for the key file. Stop between each step to cover a crash. The tests `test_change_password_upload_failure_keeps_new_local_keys_and_returns_vault_header_invalid` and the matching one for the key file expect today's behaviour and have to change.

### 2. A device with the old password overwrites the vault in the cloud

**What happens:** you use the same vault on two devices and change the password on device A. Device B still has the old password and an older copy of the vault. When B syncs, it replaces the vault in the cloud with its own. The password change is undone in the cloud, and new files from A disappear from the cloud's file list. When A syncs again, it overwrites B in the same way. Neither device says anything.

A new key file or a recovery should give the same result, because they also change the keys. Only the password change was tested.

**Why:** normally B is stopped with a conflict, because the cloud has a newer snapshot counter. After the password change, B can't decrypt the cloud's manifest. `push_vault` treats that as "nothing in the cloud yet" (`CloudManifestUnreadable`, `src-tauri/src/storage/cloud/sync.rs:530-536`) and uploads its own manifest and header. That rule exists so a device can repair the cloud after a recovery, but it applies to every device.

**Tested:** without a password change, B gets a conflict as it should. After the change, B's sync succeeds, the cloud's backup opens with the old password and not the new one, and A's new file is gone from the list.

**Suggested fix:**

- Only allow the overwrite when this device has a repair waiting. The flag exists (`PENDING_POST_RECOVERY_PUSH_META_KEY`), but only recovery sets it. `change_password` and `rotate_key_file` only log "next sync will repair", so they must set it too.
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

**Why:** each file key is encrypted with the vault's own key, which changes in all three cases. `rekey_vault_db` (`src-tauri/src/auth/ceremonies/helpers.rs:375`) re-encrypts the keys in `nodes`, `epoch_blobs` and `vault_identity`, but forgets two places:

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

**Why:** `pull_and_reconcile` (`src-tauri/src/ui/sync_commands.rs:735`) swaps the database, and `collect_pending_local_state` (`:239`) only picks files with blobs in `pending/`.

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

**Where:** `push_vault` (`src-tauri/src/storage/cloud/sync.rs:516-548`).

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
- `src/ui/sync_commands.rs:1167`: the "Phase 6.5 note" says missing blobs aren't fetched, but they are fetched from the primary destination.
- `src/ui/video_stream.rs:6` says only one chunk is in memory at a time.
- `benches/crypto_benchmarks.rs:5` says "Bilag C" and means D. Lines 71-93 also copy the data inside the timed part, so the results are slightly too slow.

**Docs:**

- `docs/research/file-sharing-cryptography.md` credits CMT-1 and CMT-4 to the wrong paper. The names are from Bellare and Hoang (2022), not Chan and Rogaway.

**Leftover code:** 30 `allow(dead_code)`, unused parameters in `pull_vault`, and the command `recover_from_cloud`, which the window never calls.

### 39. A vault can be created without choosing a folder

**What happens:** the form for a new vault starts with "Local Filesystem" and no folder, and it lets you continue like that. The vault opens, but nothing can be saved outside it. Sync only says "Manifest backup error", and setting up a recovery phrase in Settings only says "Vault configuration error".

**Why:** `validate_vault_creation_form` (`src/auth.rs:268`) checks the name, password and key file, but not the storage. The backend saves the empty folder too, and only writes "path is empty" to the log when it tries to use it (`src-tauri/src/ui/auth_commands.rs:253`).

**Suggested fix:** require a folder, or the matching fields for the other storage types, both in the form and in `create_vault`. The two messages should also say what is wrong.

**How to test:** a unit test for the form, and one that `create_vault` refuses an empty folder. The e2e tests create their vault without a folder today, so they need one too.

---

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

## Security and privacy improvements

None of these is known to have exposed anyone's files. Some are limits of the design that can be made smaller.

### 15. Two points that aren't described here

There are two smaller points about the app and its build. The repo is public, so they are described in the security report outside the repo (finding 6) until they are fixed.

### 16. Decrypted files are sent to the window as text

When you open a file, its contents are sent to the window as base64 text in a normal `String`, which isn't wiped from memory afterwards. **Where:** `src-tauri/src/ui/file_commands.rs:468`, `src-tauri/src/ui/sharing_commands.rs:1142`, `src-tauri/src/ui/types/file_content.rs:12`.

**Fix:** send files through the `arxvault://` address that video already uses, or at least wipe the text on the Rust side. The video code also has one copy that Tauri owns and the app can't wipe (`src-tauri/src/ui/video_stream.rs:182-186`). That one is accepted.

**Test:** open a file, lock the vault, and look for known text from the file in a memory dump, with the tools in `docs/notes/zero-trace-forensic-tools.md`.

### 17. Some copies of keys aren't wiped from memory

Most keys are wiped as soon as they have been used. These copies are plain arrays that aren't: `recover_with_phrase.rs:273`, `sync_commands.rs:666, 685, 773, 815, 991, 1297` and `manifest_backup.rs:268`. It only matters if someone can read the computer's memory.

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

A sync only stops when the counter in the cloud is higher than the local one (`src-tauri/src/storage/cloud/sync.rs:538-548`). If the cloud has an older copy than last time, for example after a restore at the provider, it is overwritten without a message.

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
- **"`pull_vault` is dead code":** wrong. It is called from `src-tauri/src/ui/sync_commands.rs:703`, but nothing in the window starts it.
- **"A backup destination can't get files that are no longer on the computer":** wrong. They are fetched from the primary destination.
- **"Folders can't be deleted" and "Files aren't private to the user on Windows":** both are in place.
- **The security reviews from May 2026** (kept outside the repo):
  - Fixed: B-001, C-001 to C-005, D-001, D-002, E-001, E-002, F-001, G-002 to G-004 and H-001 to H-003. D-003 is mostly fixed.
  - Partly fixed: A-001, see issue 17.
  - Accepted: G-001, see issue 16.
  - Still open, but harmless today: C-006, see issue 25.
  - No longer relevant: H-004 and H-005, because the code is gone. B-002 was only information.
