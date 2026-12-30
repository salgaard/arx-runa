# Known Issues

This is a list of everything known to be wrong or worth improving in Arx Runa. It was collected on 25 December 2026 from the project's own reviews, the exam preparation and a new check of the code. Nothing on it has been fixed yet unless the text says so.

Every point was checked against `master` with pull request #51 included. Line numbers are from that version, so search for the function name if they have moved. Issues 53-66 were added on 26 December 2026 from a review of the code structure, and checked against `master` with pull request #65.

**How to use it:** each issue has a number, so `/fix-issue 3` starts on issue 3. Without a number, `/fix-issue` takes the first step of the [plan](#next-in-this-order).

**How sure is it?**

- **Tested:** a temporary test showed the problem. The tests aren't in the repo, so the fix needs its own.
- **Read:** seen by reading the code, not by running it.
- **Not tried:** no known problem, but it still has to be tried for real.

An issue that has no line of its own in the overview was only read in the code, unless its text says something else.

**Size** is a rough guess. Small is a change in one or two places, medium touches several files, and large needs a design first.

## Rules for this list

This list is also the plan, and there is no other one. So it must be right after every change.

**Each issue has one place in the overview:**

- **A step** under "Next, in this order", if it is planned. A step can start when all steps above it are gone, so the order also says what waits for what.
- **The third column of a step**, if that step solves it or decides how it is solved. It isn't started on its own.
- **"Everything else"**, with the most important first, both the groups and the issues in each group. Two things count: how bad it is, and how many people would meet it. It doesn't matter if it is a bug or a security problem.

**The order of the steps:** first what a later step needs, and what can still change a later step, such as a trial or a design review. So nothing is built twice. After that, the most important first.

**A new issue** gets the next number, which is **146**. Then the number here goes up by one. It never goes down, so no number is used twice. Give the issue its place in the overview, and describe it below in number order. The repo is public, so a security hole isn't described here: write it down in `.claude/reviews/`, and add it to issue 15.

**When an issue is fixed**, delete its text and its place in the overview in the same pull request. Leave the other numbers as they are. If something is left, change the text to describe that. When a step is done, do the same for the issues in its third column: the ones that aren't solved get a place of their own.

**After each fix and each review, look at the steps that are left.** Is one of them unnecessary, smaller or more urgent now? Must something new come before it? Correct the order and the texts, and tell the user what you moved and why. Leave the order alone if you learned nothing new about it, and never change it while you choose what to start.

## Overview

### Next, in this order

| Start with | What | Also solves or decides | Size |
|------------|------|------------------------|------|
| `/fix-issue 139` | One rclone for each storage, with the login only in memory | 18, 60, 108 | Large |
| `/fix-issue 140` | Delete many files at once, and say when a cloud wants the app to wait | 88, 128, 132 | Medium |
| `/fix-issue 134` | One open vault, and one way to lock it | 58, 144 | Large |
| `/fix-issue 141` | The backend signs in to a cloud, and saves renewed logins | 57, 63 | Medium |
| `/fix-issue 135` | The window starts over after a lock | 70, 71, 125 | Small |
| `/fix-issue 41` | Starting the app twice | | Small |
| `/fix-issue 66` | Lock when the computer sleeps or the USB drive is removed | 59 | Medium |
| `/fix-issue 111` | Copies of the keys aren't protected | | Medium |
| `/fix-issue 94` | A vault key of its own, in keyrings that are never overwritten | 4, 22, 38, 45, 49, 67, 72, 80, 105, 107, 112, 118, 123, 145 | Large |
| `/design-review 121` | Sharing, and if Backblaze B2 stays | 19, 20, 64, 65, 98, 109, 114, part of 15 | Review |
| `/fix-issue 95` | Lists of files that are never overwritten, and one way to merge them. In three parts | 2, 5, 23, 52, 54, 84, 85, 87, 130 | Large |

### Before a release

- **Before version 1.0:** the steps above, the first two groups below and all of issue 15 are done. Then try the whole app by hand on two real devices, one of them a Mac or a Linux computer.
- **Before an earlier release:** do the part of issue 15 that `.claude/reviews/issue-15-state.md` names for it.

### Everything else: can lose files or access, or let the wrong person in

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 131 | The same storage can be in a vault twice, and a sync can then delete new files of another device | Read | Small |
| 122 | A password change refuses a second recovery phrase | Tested | Small |
| 101 | A vault with a damaged database can't be fetched again | Read | Small |
| 136 | Small files that are packed together can be lost in a power cut | Read | Small |
| 142 | Of two files that are added to an empty vault at the same moment, one can disappear | Tested | Small |
| 15 | Some points that aren't described here | Read | Large |

### Everything else: breaks something that people rely on, or weakens the protection

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 78 | A new backup says "In sync" before anything was copied to it | Partly tested | Small |
| 74 | HDR photos lose their HDR effect | Read | Medium |
| 24 | Videos, HEIC and TIFF files keep their metadata | Read | Medium |
| 44 | OneDrive still depends on rclone's shared login | Read | Medium |
| 103 | Deleting a vault says that it worked, also when files stay behind | Read | Small |
| 102 | Unlocking says "Invalid credentials" while another program uses the vault | Read | Small |
| 79 | Errors on the Settings page can appear out of sight | Tested | Small |
| 46 | Three cloud steps haven't been tried on a real cloud | Not tried | Small |
| 76 | Inside a folder, the path shows an ID instead of the folder's name | Tested | Small |

### Everything else: small or rare

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 116 | The first folder of an older vault isn't backed up after another storage becomes the primary | Read | Small |
| 115 | The code of the window isn't optimized, also in the releases | Partly tested | Small |
| 110 | A crash while a file is saved leaves a part of it in the folder | Read | Small |
| 143 | The progress of dropped files disappears when a sync ends | Tested | Small |
| 8 | Key files aren't detected on macOS | Read | Medium |
| 50 | Key files aren't detected on a new device | Read | Small |
| 124 | A new recovery phrase is never shown if you leave Settings too early | Read | Small |
| 113 | A crash dump can have the keys and decrypted files | Read | Small |
| 126 | Passwords and the recovery phrase aren't always wiped from memory | Read | Small |
| 69 | Data after the picture in a photo is kept | Read | Small |
| 75 | Some damaged JPEG files keep their metadata without a warning | Read | Small |
| 16 | Decrypted files are sent to the window as text | Read | Medium |
| 137 | A dropped folder with a named pipe stops the upload without an error | Read | Small |
| 21 | Argon2id only uses one processor core | Read | Small |
| 82 | Very large vaults may not be backed up | Not tried | Small |
| 9 | Large photos are read into memory all at once | Read | Small |

### Everything else: harmless today

| No. | Issue | How sure | Size |
|-----|-------|----------|------|
| 61 | The command files hold logic that belongs in the backend | Read | Large |
| 90 | A library used on Linux has a known security problem | Read | Small |
| 12 | The database allows more than one primary destination | Read | Small |
| 25 | One error type sends its text straight to the window | Read | Small |
| 129 | The tests on the real clouds leave empty folders behind | Tested | Small |
| 10 | Clean-up after a failed photo upload isn't waited for | Read | Small |
| 13 | Wrong comments and outdated docs | Read | Small |

Numbers 26-37, 86, 96, 97, 100 and 117 are [ideas for later](#ideas-for-later).

---

## Design reviews

Each one is done with `/design-review` and its number. It changes nothing before the user has chosen a design. Then new issues take its place in the plan.

### 121. Sharing, and if Backblaze B2 stays

**Why:** issues 19, 20, 64, 65, 98, 109 and 114 and a part of issue 15 are all about packages, contacts and the logins in them. Several change the format of a package, and that should happen only once. It comes after issue 94, because that changes the keys that shares use.

**It also decides if the app keeps Backblaze B2.** `.claude/reviews/issue-15-state.md` says what speaks for and against it, and has a design for the login in a package. The new way to sync works on B2 too: it passed the same trial as the other two, and was the fastest (see the result in [Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)).

**Where:** `src-tauri/src/sharing`, `src-tauri/src/storage/sharing.rs`, `src-tauri/src/ui/sharing_commands.rs`, `src/shares.rs` and `src/contacts.rs`.

**What the review of the cloud connections decided** ([Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)): the cloud of somebody who shared a file gets its own rclone, and a login has one form in the whole app. The login in a package should use that too, but with only the fields that it needs. Keeping B2 or not makes no difference for the connections. Only `b2_versions.rs` and the code for B2's keys would go.

**Hard cases:** a new password or a recovery after sharing, revoking, an expired share, a fake or damaged package, "Pull & Sync" after a new share.

## Bugs

### 2. After a password change, other devices must fetch the vault again

**Don't fix this on its own:** issues 94 and 95 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). The app then asks for the new password, and the next sync brings the files of both devices together. So the two buttons below aren't needed.

**What happens:** you use the same vault on two devices and change the password or key file on device A, or recover the vault there. Device B still has the old keys. When B syncs, it is stopped, and the cloud isn't changed. But you can't enter the new password on B, or choose in the app which copy to keep. You have to save the files that you added there lately, delete the vault from B, and fetch it again. If you forget to save them, they are lost. If B has the newest vault instead, for example after a change with version 0.1.10 or older, you have to delete `vault-header.json` in the storage folder by hand. The same goes for A, if B synced new files with the old keys before the change reached the cloud: A is stopped too, and you have to choose.

**Why:** `check_folder_before_writing` (`src-tauri/src/storage/cloud/folder_check.rs`) finds keys that the vault never had, or a copy with old keys that it hasn't seen, and stops. But nothing can take that copy over. "Recover Vault from Cloud" refuses a vault that is already on the computer.

**Suggested fix:** a window with two buttons instead of the long messages (`KEYS_CHANGED_ELSEWHERE` and `OLD_KEYS_SYNCED_ELSEWHERE` in `src-tauri/src/ui/error.rs`). The app does the rest, and no files get lost with either button:

- **"Keep the one on this computer":** the sync replaces the copy in the cloud, as it does now when `vault-header.json` has been deleted by hand.
- **"Use the one in the cloud":** the app asks for the password or key file of that copy, because it can't open it without. It fetches the copy and puts it in place of the vault here. The files that only this computer has must come along: their keys are encrypted again with the new key. "Pull & Sync" does something similar for files that wait to be uploaded, but it loses other changes (issue 5). The new header and database must be put in place so that the vault opens wherever it stops, as `change_vault_keys` does.

If the other device hasn't sent everything yet (`KEY_CHANGE_UNFINISHED_ELSEWHERE`), the copy in the cloud usually opens with the new password, but files that wait on that device are missing from it. The window should say so. A copy that version 0.1.10 or older left halfway can't be opened, so then it can't offer the second button.

**How to test:** two devices with one shared test cloud, as in `scenarios_two_devices.rs`. After a change on A, use the copy in the cloud on B: B must open with the new password, a file that only B has must be there, and the next sync must work. With a wrong password, nothing may change on B. Then the same with "Keep the one on this computer": the cloud must have B's copy, and A must get the window.

### 4. Shared files stop working after a new password, new key file or recovery

**Don't fix this on its own:** issue 94 will solve the first two points ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)), because a password change then no longer encrypts the file keys again. Importing a package again and deleting a received share is left after that.

**What happens:**

- Files that others have shared with you can't be opened any more.
- You can't add a new person to a file you already share.
- Importing the same share package again doesn't help. It fails, because the old entry is still there and can't be deleted in the app. The sender has to make a new share.

People who already have a share package from you aren't affected.

**Why:** each file key is encrypted with the vault's own key, which changes in all three cases. `rekey_vault_db` (`src-tauri/src/auth/ceremonies/helpers.rs:608`) re-encrypts the keys in `nodes`, `epoch_blobs` and `vault_identity`, but forgets two places:

- `received_shares.file_key_wrapped`, used in `src-tauri/src/sharing/received_file.rs` (`file_key`)
- `file_shares.share_file_key_wrapped`, used in `src-tauri/src/sharing/cloud.rs:97`

**Tested:** for all three cases. Both things worked before. Afterwards, opening a received file gave `DecryptionFailed`, and adding a person gave `share file key unwrap failed`. Importing again gave `UNIQUE constraint failed: received_shares.share_id`.

**Suggested fix:**

- Re-encrypt both columns in the same transaction as the others.
- Vaults that already have the problem hold keys that can't be recovered. Skip those with a warning, as the code does for `epoch_blobs`, so the password change doesn't fail.
- Let a new import replace the old entry, and add a way to delete a received share.
- When the key of your own share is lost, make a new share copy of the file.

**How to test:** share and receive a file, run each of the three, then open the received file and add a person. Also run them on a vault that is already broken.

### 5. "Pull & Sync" throws away local changes

**Don't fix this on its own:** issue 95 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). Until then, sync before you change something on another device.

**What happens:** when another device has synced first, the app offers "Pull & Sync". It replaces the whole local database with the one from the cloud and only adds the files that this device has and the cloud's list doesn't. Everything else changed since the last sync is lost, and the dialog doesn't say so:

- New contacts, received shares, empty folders and backup destinations.
- New shares. The other person can still download the file, but the share is gone from your list, so you can't revoke it in the app.
- Deleted files come back, and revoked shares show as active again. If the deletion had already reached the cloud when another device replaced the list at the same moment, the file is on the list again but can't be opened. Deleting it again helps. (Tested.) Until then, backups show a failure. (Read.)
- Empty files (0 bytes) that haven't been synced. They have no blobs, and the pull only looks at files with blobs. (Read.)

**Why:** `pull_and_reconcile` (`src-tauri/src/ui/sync_commands.rs`) swaps the database, and `complete_pulled_database` (`src-tauri/src/storage/cloud/pull.rs`) only adds files with blobs to the new one.

**Suggested fix:** as a first step, say in the dialog what will be lost. The full fix is to let `complete_pulled_database` merge the other tables too. It works on the downloaded database before the swap, so a failure changes nothing. The list has the IDs of all deleted files and folders (`src-tauri/src/storage/list_history.rs`), so the pull can add empty files and folders, and delete here what was deleted there.

**How to test:** make one change of each kind on device B, sync from A, then use "Pull & Sync" on B and check that each change is still there.

### 8. Key files aren't detected on macOS

**What happens:** on a Mac, the app doesn't notice when a USB drive is plugged in or removed. The key file has to be picked by hand.

**Why:** the code for it is empty (`src-tauri/src/auth/device_monitor/macos.rs:91-99`) and logs a warning.

**Suggested fix:** fill in the two callbacks so they send the same events as on Windows and Linux. Until then, say on the download page that it doesn't work on macOS.

**How to test:** needs a Mac and a USB drive.

### 9. Large photos are read into memory all at once

**What happens:** other files are read in small pieces, but a photo is read whole, and then copied once more without metadata. A very large image can use a lot of memory. If there is enough for the photo but not for the copy, the app crashes. That was read, not tried.

**Where:** `strip_exif_if_image` (`src-tauri/src/storage/vault_ops/upload_file.rs`) reads the photo, and `strip_exif` (`src-tauri/src/storage/pipeline/exif.rs`) makes the copy with `Vec::with_capacity`, which ends the app if there isn't enough memory. `empty_buffer` in `source_file.rs` next to it gives an error instead.

**Suggested fix:** set a limit, and remove metadata in small pieces above it.

**How to test:** upload an image above the limit and check that it comes back intact and without location data.

### 10. Clean-up after a failed photo upload isn't waited for

**What happens:** if encryption fails halfway through a photo, the finished pieces are deleted by a task nobody waits for. If the app closes first, they stay on disk. They are encrypted, so it only wastes space.

**Where:** `encrypt_bytes` (`src-tauri/src/storage/pipeline/encrypt_file.rs:209-217`). `encrypt_file_inner` in the same file waits for its clean-up.

**Suggested fix:** do the same as `encrypt_file_inner`.

**How to test:** make the second piece fail and check that no pieces are left when the function returns.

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
- `src/ui/video_stream.rs:6` says only one chunk is in memory at a time.
- `benches/crypto_benchmarks.rs:5` says "Bilag C" and means D. Lines 71-93 also copy the data inside the timed part, so the results are slightly too slow.

**Docs:**

- `docs/research/file-sharing-cryptography.md` credits CMT-1 and CMT-4 to the wrong paper. The names are from Bellare and Hoang (2022), not Chan and Rogaway.
- `docs/guides/glossary.md` and `docs/guides/security-model.md` (three places) describe a file called `local-vault-params.json`, which the cloud's header is compared with. The app has no such file. A vault that is on the computer is protected in another way: it is unlocked with the header saved there, never with the one in the cloud.
- `docs/how-it-works/cloud-sync.md`, `docs/how-it-works/unlocking.md` and the glossary say or suggest that the vault header in the cloud holds the key file's fingerprint, but it is removed before the upload.
- `docs/how-it-works/cloud-sync.md` says that the header only shows the Argon2id settings. It also shows what issue 22 describes.
- The diagram in `docs/how-it-works/cloud-sync.md` says that a sync stops when the cloud has an older copy, but it doesn't, see issue 23.

**Leftover code:** 27 `allow(dead_code)`, and `VaultHeaderTrustPolicy::ExistingDevice`, `AuthUserStore` and `delete_vault_from_cloud`, which only the tests use.

### 41. Starting the app twice removes the first one's cloud login

**After issue 134:** the lock file belongs to the open vault ([Decision-014](architecture-decisions/014-one-open-vault.md)). Issue 139 already solves the first part below, because then no login is on the disk. What is left is that two apps can have the same vault open, and that can lose a file.

**What happens:** if Arx Runa is started while it is already open, the new one deletes the temporary folder with the first one's `rclone.conf`. The first one can then no longer reach the cloud until the vault is locked and opened again. If it is downloading a file that somebody shared with you, that download fails too.

**Why:** the clean-up at the start (`src-tauri/src/lib.rs`) removes every folder named `arx-runa-` plus 16 characters, without checking that it is left over from a crash. The login of a shared file is in such a folder too (`TemporaryRcloneConfig`). Nothing stops the app from being started twice.

**It can also lose a file** (only simulated): if both have the same vault open, the second one takes the parts of a file that the first one is adding for leftovers, and deletes them. And two syncs from one device can run at the same time.

**Suggested fix:**

- The open vault holds a lock file in the vault's folder (`File::try_lock` in Rust's standard library). The system releases it when the app ends, also after a crash. Who can't get it says that the vault is open in another window.
- A second start shows the window that is already open, with Tauri's single-instance plugin. The plugin alone isn't enough: without D-Bus on Linux, the app starts a second time anyway.
- Deleting or fetching a vault must let go of the lock file before the folder is moved.

**How to test:** open a vault, and try to open it from a second session: it must be refused. After the first one is dropped, it must work. Then start the app twice with a cloud vault open in the first, and sync.

### 44. OneDrive still depends on rclone's shared login

Google Drive uses a client ID that each user makes, so nobody else can cut off their access. OneDrive still uses the one that rclone shares between all its users (`create_oauth_remote` in `src-tauri/src/storage/cloud/wizard.rs`). It works today, but if it is shut down, like rclone's shared Google ID, users can't reach their files through Arx Runa until they sign in another way.

**After issue 141**, which builds the sign-in again and already has a place for a client ID.

**Suggested fix:** let users enter their own Microsoft client ID, as for Google Drive. **How to test:** the same tests as for Google Drive.

### 45. A vault header that can't be read is replaced

**Don't fix this on its own:** issue 94 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). Nothing is replaced any more, and a device stops when it finds a newer format (rule L10).

Before writing to a storage folder, the app checks which vault is in it (`read_folder_contents` in `src-tauri/src/storage/cloud/folder_check.rs`). If the header there can't be read, the app takes it for a damaged one and replaces it, because that repairs the vault. But it could also belong to another vault, made by a newer version of the app.

On Backblaze B2, the old versions of the header and the list used to be a way back. Now they are removed right after the new ones are sent, as on S3 and in folders.

There is no newer header format today, so this can't happen yet. **Fix it before the format changes:** stop if the header has an unknown `schema_version`, and only replace it if it isn't valid JSON. **Test:** a header with a higher version must still be there afterwards.

### 46. Three cloud steps haven't been tried on a real cloud

They have automatic tests with a simulated cloud, but nobody has tried them on a real one:

- Changing the Google login of a vault that is in use.
- Creating or syncing a second vault in a folder that already has one. It must be refused.
- Moving a vault to another storage.

Try the first one after issue 141, because that changes it.

**How to test:** use a test vault without important files, and check afterwards that it can be recovered on another device.

### 49. Backup copies keep the old password until the next sync

**Don't fix this on its own:** issue 94 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)).

**What happens:** a new password or key file is only sent to the primary storage. Backup destinations still open with the old password until you click Sync, and the app doesn't say so. If you change the password because someone knows it, they can still open a backup copy that they have access to.

**Why:** `upload_changed_keys` (`src-tauri/src/auth/ceremonies/helpers.rs`) only gets the primary storage. Backup destinations are only updated by `sync_backup`.

**Suggested fix:** update the backup destinations after a key change too, or say which ones need a sync.

**How to test:** use a vault with a backup destination and change the password. The copy there must open with the new password, or the app must say that it doesn't yet.

### 50. Key files aren't detected on a new device

**What happens:** you fetch a vault with a key file on a new device, using the password and key file. From then on, that device doesn't fill in the key file when the USB drive is plugged in. It has to be picked by hand at every unlock.

**Why:** the app finds the key file by its fingerprint (`key_file_blake3`), which is removed from the header before it is sent to the cloud. `recover_vault` (`src-tauri/src/auth/ceremonies/recover_vault.rs`) saves the cloud's header on the new device without adding it again. Recovery with the phrase does add it.

**Suggested fix:** calculate the fingerprint from the key file that was used, and save it in the local header when the recovery has worked.

**How to test:** fetch a key file vault on a new device. The saved header must have the fingerprint, and the one in the cloud must not.

### 52. A fetched vault doesn't use the storage you chose

**Don't fix this on its own:** issue 95 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). The storage is then no longer part of the list, so a fetched vault can only use the one that was chosen.

**What happens:** you choose a storage when you fetch a vault on a new device. It is only used for the recovery itself. Afterwards the app uses the primary storage that is saved in the vault. If that one is gone, the app says that the recovery worked, but files can't be opened or synced. This happens when you:

- fetch from a backup destination because the primary storage is lost
- have moved the vault's folder, or the drive has another letter or path on the new computer
- sign in again because the old login no longer works

**Why:** `post_recovery_setup` (`src-tauri/src/ui/auth_commands.rs`) only saves the chosen storage if the fetched database has no primary destination, and it normally has one.

**Until it's fixed:** if the storage is already under destinations, make that one the primary. Otherwise add it first. Never add one that is already there: see issue 131.

**Suggested fix:** compare the chosen storage with the saved one. If they differ, ask which one to use from now on.

**How to test:** fetch a vault from a backup destination while the primary one is unreachable. Files must open, and the next sync must go to the storage that was chosen.

### 54. A file added during "Pull & Sync" can disappear

**Don't fix this on its own:** issue 95 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). The database is then never replaced, only changed row by row.

**What happens:** you add a file while "Pull & Sync" or "Pull latest" is running. The upload says it worked, but the file isn't in the vault afterwards. The encrypted copy on the computer is deleted the next time the vault is opened. New folders and other changes made in the same seconds are lost too.

**Why:** `pull_and_reconcile` (`src-tauri/src/ui/sync_commands.rs`) downloads the cloud's database, adds the files that only this device has, and replaces the local one. Nothing stops `upload_file` from writing to the old database in between. A sync can't run at the same time.

**Suggested fix:** make everything that changes the vault wait until the database has been replaced.

**How to test:** pull from a slow simulated cloud, upload a file while it downloads, and check that the file is there afterwards. A test can call the command, as `test_pull_and_change_of_primary_wait_for_a_running_sync` does.

### 57. The OneDrive login stops working after about 90 days

**Don't fix this on its own:** issue 141 will solve it ([Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)).

**What happens:** about 90 days after you signed in to OneDrive, the app can't reach your files, also if you use it every day. There is no button to sign in again, as there is for Google Drive. The files are still in OneDrive.

**Why:** a [OneDrive login lasts 90 days](https://learn.microsoft.com/en-us/entra/identity-platform/refresh-tokens), and Microsoft gives rclone a new one each time it is used. rclone saves it in `rclone.conf`, but the app deletes that file when the vault is locked and never copies the new login to the vault. Every session starts with the one from the first day. This follows from the code and Microsoft's documentation. Nobody has waited 90 days to see it.

**An expired login isn't recognised either**, also for Google Drive (tested with an imitation of the sign-in server). rclone says `couldn't fetch token: invalid_grant`. `is_authentication_failure` (`src-tauri/src/storage/cloud/rclone_subprocess.rs`) doesn't look for that, and `sanitise_stderr` then hides the whole line, because it has the word "token" in it. So the user only gets a general error, and doesn't learn that signing in again helps.

### 58. The automatic lock stops a long sync

**Don't fix this on its own:** issue 134 will solve it ([Decision-014](architecture-decisions/014-one-open-vault.md)).

**What happens:** the vault locks after 15 minutes without a click, also while it is syncing. The rest of the upload fails, because the cloud login is deleted. A first sync of many files easily takes longer than that. The files aren't lost, and the next sync continues where it stopped. A video that plays for more than 15 minutes is stopped in the same way.

**Why:** sync, backup and download only restart the 15 minutes when they begin, and `video_stream.rs` never does.

**Suggested fix:**

- Let the progress of all long commands count as activity, as `add_file` in `src-tauri/src/auth/session/vault_files.rs` does. With `begin_operation`, the vault would stay open forever if a command stands still. Restart the 15 minutes when they end, and when a video asks for more data.
- The lock button must still work within seconds. So let `lock` send a stop signal: key changes are finished first, but sync, backup and download stop between two blobs. `run_until_locked` in the session manager already does this for the check in "Set as Primary" and for files that are added, but it stops at once and not between two blobs. rclone stops when its caller does. "Pull & Sync" needs it too: until its download is done, the database and two keys stay in memory, also after a lock. A backup must not go on with the next storage either: after a lock, `sync_backup` still writes the login for that one to disk, and copies to it.

**How to test:** use a session with a short time limit and a slow simulated cloud. The sync must finish, and the vault must lock afterwards. Then lock during a sync: the vault must lock within a few seconds, and the next sync must upload the rest.

### 59. Removing the USB drive doesn't lock the vault

**Fix it with issue 66** ([Decision-014](architecture-decisions/014-one-open-vault.md)). Both only have to call the one way to lock.

**What happens:** `docs/how-it-works/unlocking.md` (the text and the diagram) says that a vault with a key file locks at once when the USB drive is removed. It doesn't. The vault stays open until you lock it or 15 minutes have passed.

**Why:** the app sends a `device-event` when a drive is removed, but the only code that listens (`src/auth.rs:98`) is on the login page and ignores it.

**Decided on 29 December 2026:** the vault locks, as the page says. It also stops a sync, and the next one goes on. So a user can't put the drive away while they work.

**Suggested fix:** when the vault is opened with a key file, remember the drive that it is on. If that one is removed, lock. If the key file isn't on a removable drive, nothing changes. It can't work on macOS before issue 8 is fixed, so say that on the page until then.

**How to test:** unlock with a key file from a simulated drive and remove it. The vault must lock, and it must stay open when another drive is removed.

### 60. Cloud logins can stay on disk after a crash

**Don't fix this on its own:** issue 139 will solve it ([Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)).

**What happens:** besides `rclone.conf`, the app makes files with cloud logins in the vault's `staging` folder: during a backup, a new Google login and for the receipts of shared files. If the app stops in the middle, the file stays there until the same step runs again, or for good. The clean-up at the start only looks in the temporary folder.

**Why:** they are deleted by hand after use, in `sync_backup`, `replace_google_drive_login` and for the receipts in `sharing_commands.rs`. Some errors also skip the clean-up, for example when `build_destination_transport` fails after it has written the file. If you lock the vault while a new Google login is checked, its file stays until rclone answers, which can take five minutes.

### 61. The command files hold logic that belongs in the backend

**What happens:** nothing today, but it makes mistakes easier to make and harder to test. `.claude/rules/tauri.md` says that commands only check input, call the backend and translate errors. Several do much more:

- `sharing_commands.rs` and `auth_commands.rs` have 1,000 to 1,400 lines each without tests, and `sync_commands.rs` has 700. Eight commands in them are longer than 100 lines, and `check_share_receipts` is 235.
- `sharing_commands.rs` has its own SQL in eight places.
- The code that builds a cloud connection is in many places. Issue 139 makes it one. The two ways to fetch a vault are nearly the same, and issue 52 is in the code that they share.
- Commands are hard to test. `tauri::test::mock_app()` lets a scenario test call them, but not the ones that start rclone or need the real window. Issues 5, 52 and 54 are all in such code.

Smaller points about the structure:

- `auth/session/manager.rs` uses `ui::vault_paths`, so the backend depends on the window's code.
- `storage` and `sharing` depend on each other, because `storage/cloud/rclone.rs` makes the logins for shares.
- `auth` and `storage` depend on each other, but only because of `AuthUserStore`, which only the tests use (issue 13). Without it, `storage` doesn't need `auth`.
- Three functions write files that only the user can read, and they differ on Windows. The one in `auth/staging.rs` protects the file before anything is written, and wipes its copy of the content from memory. The one in `storage/staging.rs` protects the file after writing and doesn't wipe, although it writes `rclone.conf`. The one in `storage/cloud/vault_header_io.rs` doesn't protect the file on Windows, but it only writes the vault header, which isn't secret.
- Two files are called `staging.rs`, and the one in `auth` is mostly about writing files.

**Suggested fix:** don't do it all at once. Move the logic when an issue in it is fixed, with a scenario test. A good order is:

1. `vault_paths` to `platform`, and one function there that writes private files, made from the one in `auth/staging.rs`. Remove `AuthUserStore`.
2. The two commands that fetch a vault. After issue 139, they only differ in what the user types: the fetching itself is already in `auth/ceremonies`.
3. The rest of pull and backup to `storage::cloud`. `storage/cloud/pull.rs` already adds the local files to a pulled database.
4. Receipts and SQL to `sharing`.
5. Split `storage/sqlcipher.rs` (2,200 lines without tests) by subject. `storage/sharing.rs` already shows how.

**How to test:** the existing tests must still pass, and the moved code gets scenario tests.

### 63. The "click here to authorize" link does nothing

**Don't fix this on its own:** issue 141 builds the sign-in again, and this with it.

**What happens:** when you connect Google Drive or OneDrive, the app opens your browser. If that fails, it shows the link "click here to authorize", but nothing happens when you click it. You can't sign in then.

**Why:** the link in `src/components/destination_selector.rs:780` is an ordinary link. `tauri-plugin-opener` catches the click and tries to open the page itself, but the window doesn't have permission for that. Other links use the app's own `open_url` command, which works.

**Tested:** the call that the link ends in was refused in the running app. The link itself wasn't clicked.

**Suggested fix:** make it a button that calls `open_url`, like "How to get them" in the same file. Don't give the window the permission.

**How to test:** start a sign-in, click the link and check that the browser opens.

### 64. Revoked and expired shares can stay open

**Don't fix this on its own:** the review of sharing (issue 121) decides how.

**What happens:** there are four ways a share can stay open longer than you think:

- **Expired shares** are only cleaned up at the end of "Pull & Sync" or "Pull latest", not by a normal sync as `docs/how-it-works/file-sharing.md` says. If you only use one device, that may never happen. On Backblaze B2 the login in the share expires by itself, but on Google Drive it doesn't. The other person's app refuses to open the share, but the login still works outside the app.
- **When someone else still has the same file shared**, the files must stay in the cloud, so only the login keeps the first person out. When a share expires, the login isn't removed. When you revoke it and removing the login fails, the app still says that it worked, and the share can't be revoked again.
- **On Backblaze B2, revoking never removes the login.** `cleanup_b2_share_key` looks for the bucket in the rclone login (`parse_b2_credentials_from_conf`), but the app doesn't write it there, so it stops without a message. The login works until it expires, at most a week later. The files are only hidden, and B2 keeps them for 30 days. So whoever noted their IDs while downloading can still get them with that login. Deleting the copies under `shared/` for good (`delete_for_good`) solves that part, because the vault still has the file. `parse_b2_api_keys_for_remote` doesn't need the bucket.
- **If revoking fails completely**, the window doesn't show an error.

**Why:** `sweep_expired_shares` (`src-tauri/src/ui/sharing_commands.rs:149`) is only called by `pull_and_reconcile`, and only calls `sharing::revoke_share`, which doesn't know about logins. The command `revoke_share` (`:623`) removes the login after the share has been marked as revoked, and `cleanup_gdrive_share_permission` and `cleanup_b2_share_key` don't return errors. `src/shares.rs:285` ignores the error.

**Suggested fix:** put all of it in one function in `sharing`: delete the files, remove the login, and mark the share as revoked last. If a step fails, the share stays active, so it can be tried again. Use the function for expired shares too, call it after every sync, and show errors in the window.

**How to test:** share a file with two contacts, let the removal of the login fail in the mock cloud and revoke one. The share must still be active, and an error must be returned. Let a share expire and run a normal sync: its login must be removed.

### 65. You can't see who a shared file is from

**Don't fix this on its own:** the review of sharing (issue 121) decides how.

**What happens:** the window has a line that says "From:" and the name of the contact, but it is never shown. The package doesn't prove who made it either. Anyone who has your public key can make a package for you and put another person's public key in it as the sender.

**Why:** `import_share_package` (`src-tauri/src/sharing/packages.rs:146`) always saves the sender as `None`. The packages use the Base mode of HPKE, which hides the contents but doesn't say who sent them. `docs/research/file-sharing-cryptography.md` left this open under "HPKE sender authentication".

**Suggested fix:** do both parts together. Use the Auth mode of HPKE, where the sender's private key is part of the encryption, and then find the contact by that key. If only the name is added, anyone can pretend to be one of your contacts. This changes the format of the packages, so it fits well with issue 20. Correct `docs/guides/security-model.md` too: it says that only people you gave your public key to can make packages for you, but the key can be passed on.

**How to test:** a package from a contact must show the contact's name. A package with a contact's public key, but made without their private key, must be refused.

### 66. Sleep doesn't lock the vault, and memory can end up on disk

**After issue 134:** all that is needed then is to call the one way to lock ([Decision-014](architecture-decisions/014-one-open-vault.md)).

**What happens:** the vault stays open when the computer goes to sleep. If the computer hibernates, everything in memory is saved to disk, also the keys. Decrypted files can be saved to disk without that, because the system may move memory to the disk when it runs low. The app doesn't write any of this itself.

**Why:** nothing in the app listens for sleep. Only the keys are locked in memory (`src-tauri/src/memory/secure_buffer.rs`), and that lock doesn't cover hibernation. Large files can't be locked the same way, because systems limit how much memory a program may lock.

**On macOS and Linux, the 15 minutes don't count while the computer sleeps** (read): the timer uses a clock that stands still then. So after a night with the lid closed, the vault is still open.

**Suggested fix:** two ways, because the first one isn't always there.

1. **Lock when the system says that it is going to sleep:** `PowerRegisterSuspendResumeNotification` on Windows, `PrepareForSleep` from logind over D-Bus on Linux (with a delay lock, so that the system waits), and `IORegisterForSystemPower` on macOS. Windows gives the app [about two seconds](https://learn.microsoft.com/en-us/windows/win32/power/pbt-apmsuspend).
2. **The timer also looks at the computer's clock.** If that has moved on much further than the timer, the computer was asleep, and the vault locks.

Explain in `docs/guides/security-model.md` what the app can't control. Encrypting the whole disk protects against the rest.

**Try first:** a small program that only writes down these messages, on Windows, macOS and Linux. The user must put each computer to sleep and wake it, because nobody else can. Newer laptops with "Modern Standby" [may not say it at all](https://learn.microsoft.com/en-us/answers/questions/882272/event-that-gets-triggered-on-modern-standby). If a system doesn't say it in time, only the second way is built for that one, and the security model says so.

**How to test:** send the "going to sleep" event in a test and check that the vault is locked. By hand: put the computer to sleep with an open vault and wake it.

### 67. A key file that couldn't be written completely is left behind

**Fix it with issue 94**, which changes how new keys are made and saved.

If the drive is full or is removed while a new key file is written, the unfinished file stays there. Nothing else has changed then, and the app doesn't accept a key file of the wrong size. But the next try in the same folder stops, because there already is a key file.

**Why:** `write_owner_only_new` (`src-tauri/src/auth/staging.rs`) creates the file before it writes to it, and doesn't remove it when the writing fails. **Fix:** remove the file if it was created here. **Test:** needs a write that fails after the file is created, so the writing must be split from the creating first.

### 70. Dropped files can end up in another vault

**Don't fix this on its own:** issue 135 will solve it ([Decision-014](architecture-decisions/014-one-open-vault.md)). The window starts over after a lock, so it can't send the rest of the files.

**What happens:** you drop several files on the window, and the vault is locked while they are being uploaded. If you then open another vault, the files that are left are saved there instead. It only happens to files that go to the top level.

**Why:** `upload_dropped_paths` (`src/vault.rs`) uploads one file at a time and doesn't check that the same vault is still open. The `upload_file` command saves to the vault that is open at that moment.

**Suggested fix:** send the vault's ID with each upload, and let the backend refuse it if another vault is open. **How to test:** start an upload with the ID of one vault while another is open. It must be refused, and nothing may be saved.

### 72. A backup to a drive that isn't mounted lands on the computer's own disk

**Don't fix this on its own:** issue 94 will solve it with rule F3 ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)).

**What happens:** on Linux and macOS, a drive or network share is a folder. If it isn't connected, that folder can still be there, but empty and on the computer's own disk. If you can write to it, the next sync puts the backup there: the whole encrypted vault. The app shows the backup as up to date, although it is on the same disk as the vault. When the drive is mounted again, the copy is hidden and still takes up space.

Most drives aren't affected. Their folder disappears or can't be written to, and on Windows the drive letter is gone. It happens with folders that you made and mount something in yourself.

**Why:** `sync_to_destination` (`src-tauri/src/storage/cloud/backup.rs`) takes an empty folder for a new or emptied backup if it can write the vault header there. rclone creates folders that are missing. Before issue 53 was fixed, only the list of files, the header and new files ended up there.

**Tested:** rclone creates a missing folder, and fails if the drive letter is missing. The case with a mounted folder was only read.

**Suggested fix:** remember that a backup has been filled once. If a folder or drive that was filled has no header any more, show a failure ("The backup is empty. Is the drive connected?") and let the user choose to fill it again.

**How to test:** fill a backup, empty the folder and sync. Nothing may be written there before the user has said so. `test_backup_that_was_emptied_is_filled_but_a_missing_drive_is_not` expects the opposite today.

### 74. HDR photos lose their HDR effect

**What happens:** many newer phones save photos with a brighter version for HDR screens. After an upload, such a JPEG probably looks like a normal photo. The normal picture isn't damaged. The app doesn't say that anything is lost.

**Why:** the brightness data is a second picture after the first one, and stays in the file. But the blocks that tell a viewer where it is and how to use it are in the XMP data (`APP1`) and in `APP2`, and `strip_jpeg_metadata` (`src-tauri/src/storage/pipeline/exif.rs`) removes both.

**Suggested fix:** write new blocks with only what the HDR effect needs, as is done for the rotation. Do it together with issue 69, because the second picture can have location data of its own.

**How to test:** upload an HDR photo from a phone that has location data, and look at the downloaded file on an HDR screen. The effect must be there and the location must be gone, also in the second picture.

### 76. Inside a folder, the path shows an ID instead of the folder's name

**What happens:** when you open a folder, the path above the files shows a long ID, such as `c182051b-17e1-45b9-90a1-6e042f0374de`, instead of the name. In a folder inside another folder, only the innermost one is shown, so you can only go back to the top, not one level up.

**Why:** the window uses the folder's ID as its path, and `split_path_segments` (`src/vault.rs`) shows that path as it is.

**Tested:** seen in the app, in a folder two levels down.

**Suggested fix:** keep a list of the opened folders with both ID and name in the vault state, and show the names. The list must be cleared when the vault is locked. **How to test:** a unit test for the list, and open a folder in a folder with `run-app`.

### 78. A new backup says "In sync" before anything was copied to it

**What happens:** you add a backup on the Destinations page. It says "In sync" right away, although nothing has been copied to it. If you don't sync after that, you may think that you have a backup while the folder is empty.

**Why:** `get_backup_health` (`src-tauri/src/ui/sync_commands.rs`) only returns backups with failed or waiting files. Files from before the backup was added are only found missing at the next sync. The page (`src/destinations.rs`) shows "In sync" for every backup that isn't in that list.

**Partly tested:** seen in the app with an empty vault. That it's the same for a vault with files comes from reading the code.

**Suggested fix:** save when a backup last finished without failures. Until then, show "Not synced yet".

**How to test:** sync a file, add a backup, and check that its health says that it has never been synced. After a sync it must say "In sync".

### 79. Errors on the Settings page can appear out of sight

**What happens:** you enter a new password and press "Change Password". If it fails, for example because the current password is wrong, the fields become empty and nothing else seems to happen. The error is above the fields, and in a window of the normal size you have scrolled past it when you press the button.

**Why:** the four cards in `src/settings.rs` show their error under the title, and nothing scrolls to it.

**Tested:** seen in the app at 800 by 600, the size it opens with.

**Suggested fix:** show the error next to the button, where the user is looking.

**How to test:** enter a wrong current password in a window of the normal size. The error must be visible without scrolling.

### 80. A recovery says that it worked, also if the cloud refused the vault

**Don't fix this on its own:** issue 94 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). The cloud can't refuse a recovery any more.

**What happens:** you change the password on device A, and then recover the vault with the phrase on device B. The vault on B opens, and the app says "Vault recovered successfully". But the cloud keeps the copy from A, and nothing says so until you sync. Until then, you may think that the files you added on B are in the cloud.

**Why:** `recover_vault_with_phrase` (`src-tauri/src/ui/auth_commands.rs`) only writes the error of the sync after the recovery to the log, because the next sync would normally repair it. But `KeysChangedElsewhere`, `KeyChangeUnfinishedElsewhere` and `OldKeysSyncedElsewhere` stay until the user has chosen a copy.

**Suggested fix:** return the refusal together with the result, and show it in the window. It belongs with the two buttons from issue 2.

**How to test:** change the password on one device, and recover the vault with the phrase on another one. The app must say that the cloud wasn't changed.

### 82. Very large vaults may not be backed up

**What happens:** every backup first lists all blobs in its folder. If that takes more than five minutes, it is stopped, and after three tries the backup shows a failure. It would fail at every sync. That could happen with hundreds of thousands of blobs, which is a vault of 1 TB or more, or a smaller one with small chunks.

**Why:** `list_blobs` (`src-tauri/src/storage/cloud/rclone.rs`) has the same time limit as every other rclone call, `operation_timeout_seconds`.

**Suggested fix:** give the listing a limit of its own, or stop it only when nothing arrives any more.

**How to test:** list a folder with 500,000 small files on a real cloud, and measure the time.

### 84. A full disk during "Pull & Sync" can damage the vault's database

**Don't fix this on its own:** issue 95 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). The database is then never replaced.

**What happens:** "Pull & Sync" renames the downloaded database to the name of the vault's own one. If Windows refuses that, for example because a virus scanner has the file open, the app copies it over the old one instead. If the copy stops halfway, because the disk is full or the app is closed, the vault can't be opened any more on this computer. A complete copy is then in the vault's `staging` folder as `probe-reconcile.db`, but the app doesn't use it.

**Why:** `replace_database` (`src-tauri/src/storage/cloud/pull.rs`) calls `tokio::fs::copy` with the path of the vault's database.

**Suggested fix:** never write into the old file. Try the rename again for this error too, as for a file that is in use. If a copy is really needed, make it next to the old file under another name and rename that.

**How to test:** make the rename fail, and let the copy stop halfway. The vault must still open.

### 85. Old lists of files can stay on disk after a crash

**Don't fix this on its own:** issue 95 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). A list is then made in memory, and never saved on disk.

**What happens:** a sync puts copies of the list of files in the vault's `staging` folder for a moment: `manifest-backup-conflict-probe.db` and `manifest-export.db`. If the app is stopped then, they stay there until the next sync. They are encrypted, but a password change doesn't reach them, so until then the old password still opens them and shows the names of all files. The same goes for the downloaded `manifest-backup-download.blob`, and after a key change for all three in the app's config folder. What a stopped upload leaves is removed already (`discard_stopped_uploads`).

**Why:** `prepare_opened_vault` (`src-tauri/src/ui/commands_common.rs`) only removes the list of a stopped "Pull & Sync" when a vault is opened.

**Suggested fix:** remove these there as well, with the files that SQLite leaves next to them, and remove the export when a step after it fails.

**How to test:** leave these files in both folders and open the vault: they must be gone.

### 87. Encrypted leftovers can stay in the cloud

**Don't fix this on its own:** issue 95 will solve the two ways below ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). What is left: a device uploads a blob and is lost before it sends its list. Then nobody knows the blob. Make this issue smaller when 95 is done.

**What happens:** in rare cases, the cloud keeps blobs that no list of files has any more. They take up space, and nothing removes them. The cloud can't read them. Two ways this can happen:

- You delete a file on one device while another device still uploads it. That is possible after a key change, because the list is then sent before the files.
- With small-file packing turned on, two devices pack the same small file into different blobs. After a "Pull & Sync", only one of them is on the list.

**Why:** each device only deletes the blobs of files that were deleted on it (`replace_queued_deletions` in `src-tauri/src/storage/cloud/pull.rs`). That is on purpose: another device's list can still need a blob that isn't on this one, and deleting it would lose a file.

**Suggested fix:** one clean-up that compares the blobs in the cloud with the list, and only removes those that have been on no list for a long time. It must not remove the files of a device that hasn't sent its list yet.

**How to test:** make a leftover in both ways, and run the clean-up while another device has uploaded files but not its list. Only the leftovers may go.

### 88. Deleting many files makes the next sync very slow

**Don't fix this on its own:** issue 140 will solve it ([Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)).

**What happens:** after you delete files, the next sync removes their blobs from the cloud one at a time. A folder of 40 GB has about 10,000 blobs, so that can take hours. No other sync can start meanwhile, and the automatic lock can stop it (issue 58). Nothing is lost: the next sync goes on with the rest.

**Why:** `drain_pending_deletions` (`src-tauri/src/storage/cloud/sync.rs`) starts rclone once for every blob.

**Suggested fix:** delete each batch with one call. rclone can take a list of files (`rclone delete` with `--files-from`). Give it the options of `move_to_trash`, so that the blobs still go to the trash. Check first what it reports if only some of them can't be deleted, because those must stay in the queue.

**How to test:** delete a few thousand blobs on a real cloud and measure the time. Also let one of them fail: it must be tried again.

### 90. A library used on Linux has a known security problem

**What happens:** another program on the same Linux computer can send a strange message that breaks the app's connection to D-Bus, the system that programs on Linux use to talk to each other. At worst, a click to show a file in the file manager gives an error. Files, keys and syncing don't use it.

**Why:** the app gets `zbus` 5.19.0 through `tauri-plugin-opener`. The problem (RUSTSEC-2026-0724) is fixed in `zbus` 6.9.0, but version 2.7.3 of the plugin still needs version 5. `.cargo/audit.toml` ignores the warning, because `cargo audit` would otherwise fail for every pull request.

**Suggested fix:** wait for a version of `tauri-plugin-opener` that uses `zbus` 6.9.0 or newer ([issue 3716](https://github.com/tauri-apps/plugins-workspace/issues/3716) at Tauri). Update it, and remove the warning from `.cargo/audit.toml`.

**How to test:** `cargo audit` passes without the line in `.cargo/audit.toml`, and showing a file in the file manager still works on Linux.

### 94. A vault key of its own, in keyrings that are never overwritten

**What happens today:** the password makes the keys that encrypt everything. So a new password encrypts all file keys and the list again. Other devices are locked out (issue 2), shares stop working (issue 4), backups keep the old password (issue 49), and a recovery can be refused without a message (issue 80).

**An old password also still works on old versions.** The header and the list are replaced after a password change, and some clouds keep what was there before: Google Drive for 30 days or 100 versions, and OneDrive the last 25 versions (private accounts). Somebody who knows the old password and can read the cloud folder can open those, see all file names, and open every file from before the change that is still in the cloud. A keyring is never replaced, and an old one is deleted for good, so then nothing is left. On Backblaze B2, the app already removes the old versions itself.

**Until it's fixed:** if somebody knows your password and your vault is on Google Drive or OneDrive, make a new vault, move your files to it, and delete the folder of the old one, also from the trash. The same goes for an S3 bucket that keeps versions, but there it will always be needed.

**What to build:** the part "Keys" of [Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md), with rules K1 to K13, and F1 to F3 for the keyrings in backups. Issue 134 must be done first, because the open vault holds the keys. What the trial found is in the decision, under "Result of the trial". It works without issue 95: the one list that there is now is then encrypted with the newest vault key.

- A random vault key, and a new one for each password change. File keys are no longer encrypted with something that a password change touches.
- A keyring with all keys so far, locked with the password (and the key file on the USB drive), and a second time with the recovery phrase. It replaces `vault-header.json`. The decision has a table of what goes in and where the rest goes.
- A password change asks for the 24 words, as it does now. Without them the old phrase stops working. The window says so clearly, and offers a new phrase right away. After two password changes at the same moment, it always does (K13).
- Remove old keyrings with `CloudTransport::delete_for_good`, and add their names to `old_versions_of` (`src-tauri/src/storage/cloud/b2_versions.rs`). Otherwise the app takes hidden ones on B2 for files of the user. Issue 95 needs the same for lists. When nothing is replaced any more, `remove_old_lists` can go.
- Keep the vault keys where the open vault has its keys, in locked memory and without copies (issue 111).
- The rule for keyrings: read all, write one that has everything, remove the others. Issue 95 needs the same one for lists. So build it once, in `storage`, and let `auth` only say what a keyring has. The waiting (K1 and K8) belongs to keyrings alone.
- A window that asks for the new password when it was changed on another device, and for both if two were changed at the same moment.
- Whether a keyring is there may only be judged by a listing or a lookup, never by an upload that worked. Those always look without rclone's memory (C5 in [Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)).
- When a device waits before it syncs, the window says why: the password was changed on another device and must be typed here (K1), or the keyring isn't in the cloud, and another device may have changed it (K8).
- Fetching a vault first tries the copy that is still on the computer (`find_fitting_header` in `src-tauri/src/auth/ceremonies/fetched_vault.rs`). It then has to try all keys in the keyring instead of the saved headers. If the local database is locked with one of them, a copy from before a password change opens, and is no longer put aside.
- A password change sends the keyring to the vault's storage and all backups of this device, and starts a sync there. The window names the backups that still open with the old password, also those that another device updates.
- Fix issues 67, 107 and 112 with it. They are small and in the same code.
- An empty or incomplete keyring counts as damaged (K7), and not as an error of the cloud: OneDrive shows every file as empty while it is uploaded, and an interrupted upload can leave it like that. rclone then says "corrupted on transfer".
- If a listed keyring is gone before it is downloaded, the sync starts again. That is normal when two devices sync. A new device that finds a list that it can't open also starts again, with the keyrings, because the password may have been changed in that moment.
- After a password change, the window also says that someone who knows the old password must lose their access to the cloud folder. Otherwise they can still put faked files in it (see the consequences in the decision).

**Decide first** with `/interactive-design`:

- **How long a device waits in K8.** In the trial, all 912 new files were in the first listing, at most about 2 seconds after the upload. But that was from one place. The trial suggests 10 minutes. Until this is decided, it is one hour.
- **The exact format of the keyring:** how the password and the phrase lock it, and how each vault key proves it (K12). Try to use only what the app already uses today. Issues 22 and 38 are about what can be read without the password.
- **What the window offers if a keyring stops the sync and nobody knows its password.** It can be a fake by someone with an old password, or the user has forgotten it. If it is a fake and somebody types the old password, the attacker can read everything new. Refusing every password that was replaced isn't enough as a rule: adding a phrase also makes a new vault key, but keeps the password (K13).
- How the local database is locked. A password change shouldn't change its key: then nothing has to be replaced while the vault is open ([Decision-014](architecture-decisions/014-one-open-vault.md)). Today, a file that is added during a password change isn't saved, and the error says "Vault database key mismatch" (tested). Solve issue 105 with it, so the format of the database only changes once.

Then check it as the decision describes under "How the keyring is checked": the list of attacks before it is built, a test for each of them, and at the end a new session that tries to break it.

**How to test:** the mock cloud must also do what the trial found: a new file is empty at first, and a listed file is gone before the download. Then a scenario test for each of the rules K1 to K11, with the same steps as the situation in the simulation, and the check that fails there when the rule is broken. For K12, put faked keyrings in the cloud: one with a vault key of its own that says that it replaces all others, a real one in which one byte was changed, and one with the readable part of one keyring and the locked part of another. A device that has the vault must ignore them without asking for a password, and a new device must refuse them, with the password and with the phrase. Also one that was made with an old password, and says that it has all keys but can only prove the old ones: a device with the newest key must ignore it. A device that was off during the password change asks for the new password once, opens the real keyring with it, and ignores the fake after that. For K4: copy a computer, and change the password on both at the same moment. Files from both must still open. For K11: a device that has seen a keyring in the folder must not ask before the waiting time is over. For K13: after a password change with the 24 words, the phrase opens the vault. After one without them, it doesn't, and the window says so. A phrase that was added on one device works after the other ones have synced. After two password changes at the same moment, no phrase works, and the window offers a new one. For F1 to F3: a backup gets the new keyring without waiting, also if its drive was connected days later, and nothing is written to a backup that was filled and is now empty.

Also: a file that was shared before the change opens afterwards, and the phrase opens files from before two password changes. Update the invariants 9, 14, 18 and 19, `docs/how-it-works`, the glossary and `.claude/rules`.

**By hand, before the next step:** the user changes the password on two real devices, with a key file and a backup.

### 95. Lists of files that are never overwritten, and one way to merge them

**What happens today:** all devices share one list, and each sync replaces it. So "Pull & Sync" has to exchange the whole database, and loses what it doesn't know about (issues 5, 23, 52, 54, 71, 84, 85 and 87).

**What to build:** the parts "Lists and blobs" and "Merging" of [Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md), with rules L1 to L12 and M1 to M9, and F1 to F3 for the lists in backups. Issue 94 must be done first. Build it in this order, with `/fix-issue 95` for each part. Each part works on its own:

1. **Versions and merging in the database:** a version for each field, marks for deleted files and revoked shares, and one function that merges rows into any table. "Pull & Sync" uses it instead of exchanging the database.
2. **Lists with new names:** the sync reads all, merges, writes one and removes the others, with the part that issue 94 built for keyrings. Don't build it a second time. A list then never has files that still wait for upload (L2), so a fetch no longer needs `add_waiting_blobs` (`fetched_vault.rs`) and `take_over_newer_files` (`recover_with_phrase.rs`). "Pull & Sync", the checks for conflicts and the history from Decision-012 go away.

   What the trial showed for this part (see "Result of the trial" in the decision):

   - Remember the names of the lists that were opened, with a checksum of what was in them, and don't download those again. Otherwise a sync of 100,000 files takes almost a minute at 20 Mbit/s. But compare the size in the listing, and download the list again from time to time, for example once a week. Otherwise nobody notices if the provider has damaged it. Test both.
   - Keep the list small: file keys without a second encryption, and folders as numbers. A list of 100,000 files then has 26 MB.
   - Merge the folders before the files. SQLite otherwise looks through all files for each folder, because `parent_id` has no index.
   - An empty or incomplete list counts as damaged (L4), and one that is gone before the download is left out. Both are normal, and not an error.
3. **Backups** (L11 and F1 to F3): their logins and folders stay on the device. The list gets the name of each backup, which device updates it, and which vault key it got last. For that, each device needs a name that the user recognises. A new device then says which backups must be added again. If such a backup already has a list, merge it before anything is deleted there (issue 130).

**Rule L12 is there already in part** (issue 139): the copies are only removed when the sync is done, and all blobs were seen in the storage. What is left is the waiting time of K8, after which it is sent again. The same goes for lists: whether one is there may only be judged by a listing or a lookup, because a running rclone can remember a folder that is in the trash (C5 in [Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)). Today each sync downloads its own list again after the upload, because it replaces one that often has the same size. That can be 100 MB for 100,000 files. Once a list has a name of its own, looking at its size is enough (`confirm` in `src-tauri/src/storage/cloud/confirmed_upload.rs`).

**How to test:** a scenario test for each of the rules L1 to L12 and M1 to M9, with the same steps as the situation in the simulation. L9 only saves work, so there it is enough that no blob is uploaded twice. For L11, look for logins and folders in a list, and fetch a vault with two backups on a new device: both must be named. For L12, let a blob never show up in the mock cloud: its copy must stay on the device, and it must be sent again. For M5, pack two files together and delete one on each device. After the first deletion the other file must still open, and after both devices have synced, the key must be gone. For F1, sync a file to the vault's storage and let its upload to the backup fail: the list in the backup must not have the file. Then turn the random part of the simulation into a test of the real code with a mock cloud, with the same bad luck and the same checks after every step, and remove the Python version. The mock cloud must also do what the trial found: a new file is empty at first, and a listed file is gone before the download. Update the invariants 10 and 20 and `.claude/rules`.

**By hand, after the last part:** the user changes things on two real devices while both are offline, and then syncs both.

### 101. A vault with a damaged database can't be fetched again

**What happens:** if a vault's database is damaged but its `vault-header.json` isn't, the app still shows the vault, but it can't be opened. The same goes for a header that can be read but has a wrong salt. "Recover vault from cloud" stops with "This vault is already on this computer", although the copy in the cloud is fine. It is rare, because something must have damaged the file, for example a full disk (issue 84).

**Why:** `refuse_vault_on_this_computer` (`src-tauri/src/auth/ceremonies/fetched_vault.rs`) only looks if there is a database and a header that can be read. It doesn't try to open the vault.

**Until it's fixed:** remove `vault-header.json` from the vault's folder, and fetch the vault. The damaged copy is then kept in the folder `replaced-vaults`.

**Suggested fix:** the rest of the fetch already handles a damaged database. So let `find_fitting_header` also try the header that is there, and only refuse the vault if that one fits. Someone who types the new password from another device then needs a message of its own, because the old header is fine and the vault may not be put aside.

**How to test:** damage the database of a vault that has its header, and fetch the vault. It must open, and the damaged copy must be in `replaced-vaults`.

### 102. Unlocking says "Invalid credentials" while another program uses the vault

**What happens:** if a virus scanner or backup program has the vault's database open for more than a few seconds, unlocking fails with "Invalid credentials", although the password is right. It also counts as a wrong try, so the next one takes longer.

**Why:** `authenticate` in `src-tauri/src/auth/session/manager.rs` turns every error of `SqlCipherMetadataStore::open` into `InvalidCredentials`. `StorageError::Io` says that the file can't be used now, and nothing about the password.

**Suggested fix:** return `VaultFilesInUse` for `StorageError::Io`, as `finalize_session_install` does, and don't count it as a wrong try. `swap_active_session` has the same line.

**How to test:** on Windows, open `vault.db` without sharing it (`hold_open` in `src-tauri/src/auth/ceremonies/test_support.rs`), and unlock. The error must be `VaultFilesInUse`, and the next try must not have to wait.

### 103. Deleting a vault says that it worked, also when files stay behind

**What happens:** if another program has a file in the vault's folder open, "Delete Vault" can't delete the whole folder on Windows. The app still says nothing. What is left stays on the computer, encrypted, and the vault may still be in the list.

The same happens if the user has moved the vault's folder to another drive and put a link in its place: only the link is deleted. That also goes for a linked copy in `replaced-vaults`.

**Why:** `delete_vault` in `src-tauri/src/ui/auth_commands.rs` only logs an error from `remove_dir_all`. It can't show one in the form either: the vault is locked by then, so the window has already left the page.

**Suggested fix:** first rename the vault's folder, after the lock. A rename either works for the whole folder or changes nothing, so an error can then say that the vault is still there. Show it on the page with the list of vaults, in the same way as the reason for a lock (issue 135). `rename_when_closed` in `src-tauri/src/platform/files_in_use.rs` waits a few seconds for other programs. Don't delete the files behind a link: it can lead to a whole drive. Tell the user where they are instead.

**How to test:** on Windows, open `vault.db` without sharing it (`hold_open` in `src-tauri/src/auth/ceremonies/test_support.rs`) and delete the vault. There must be an error, and the vault must still open afterwards.

### 105. Opening the database hashes a key that is already strong

**Fix it with issue 94**, which decides how the local database is locked. Both change the format of the database, and this way it only changes once.

**What happens:** each time the app opens the vault's database, it spends far more time on the key than needed. Nothing is wrong or unsafe, but it is wasted work.

**Why:** `apply_sqlcipher_key` (`src-tauri/src/storage/sqlcipher.rs`) and `open_sqlcipher` (`src-tauri/src/auth/ceremonies/helpers.rs`) give SQLCipher the 32 bytes as if they were a password. SQLCipher then hashes them 256,000 times (PBKDF2) to make them harder to guess. They can't be guessed anyway, because they come from Argon2id and HKDF.

**Tested:** opening a small database took 74 ms in a test build, and 6 ms with one round.

**Suggested fix:** give the key as `x'…'` with 64 hexadecimal digits, which SQLCipher uses as it is. The text is as secret as the key, so wipe it afterwards. This changes the format: databases from before the change don't open any more, also not the copies in the cloud. Then `use_fast_key_derivation`, which the tests use now, can go.

**How to test:** the existing tests must pass without `use_fast_key_derivation`, and just as fast.

### 107. Nothing says that a login can't delete old lists

**Fix it with issue 94**, which needs the same for keyrings.

**What happens:** after a password change, the old header and the old list of files must be deleted for good, because the old password still opens them. Some logins may not do that: an application key for Backblaze B2 without the right `deleteFiles`, a bucket with Object Lock, or a content manager on a shared drive of Google. The app then moves what it can to the trash and tries the rest again later. But only the log says so. The user believes that the old password no longer opens anything.

**Why:** `remove_old_lists` (`src-tauri/src/storage/cloud/old_versions.rs`) and `remove_manifests` (`src-tauri/src/storage/cloud/key_upload.rs`) only log an error.

**Suggested fix:** say it in the window, next to the storage, until it works: which storage it is, and which right the login needs.

**How to test:** let the removal fail in the mock cloud and sync: the storage must show it. After a sync where it works, it must be gone.

### 108. Old lists go to the trash of other providers, such as Mega

**Don't fix this on its own:** issue 139 changes how these options are given, and adds the others.

**What happens:** with "Custom (Rclone)" you can use every provider that rclone knows. Some of them have a trash. An old list of files that must be deleted for good goes there, and the app believes that it is gone. The old password still opens it until the trash is emptied.

**Why:** `DELETE_FOR_GOOD` (`src-tauri/src/storage/cloud/rclone.rs`) only has rclone's options for Google Drive and OneDrive.

**Suggested fix:** add the options for the others: `--mega-hard-delete`, `--jottacloud-hard-delete`, `--yandex-hard-delete` and `--pikpak-use-trash=false`, and the opposite ones to `MOVE_TO_TRASH`. After issue 139, each type of storage only gets its own options, so an unknown one can't stop the others. Name the providers without such an option in `docs/how-it-works/cloud-sync.md`.

**How to test:** the rclone of the releases must know each option (`config/providers` lists them). The rest needs an account at the provider.

### 109. An empty shared file arrives as a file full of zeros

**Don't fix this on its own:** the review of sharing (issue 121) decides how.

**What happens** (tested): if you share an empty file from a vault that packs small files together, the other person gets a file of one whole chunk (normally 4 MiB) with only zeros. In other vaults, an empty file can't be shared at all: the error is "Sharing storage error".

**Why:** `import_share_package` (`src-tauri/src/sharing/packages.rs`) only saves the size if it is larger than zero. Without it, `ReceivedShare::file_size` returns the size of all chunks, and the package of an empty file has one. In other vaults an empty file has no chunks, and `build_new_file_share` (`src-tauri/src/sharing/cloud.rs`) refuses that.

**Suggested fix:** always save the size, and refuse a package that has none. Allow an empty file without chunks in `build_new_file_share`. `EncryptedFile::new` expects no chunks for an empty file, so the package should have none. Check that Google Drive then still has the folder of the share, because it is made by the first upload.

**How to test:** share an empty file from both kinds of vault, and open and save it in another vault: it must be empty.

### 110. A crash while a file is saved leaves a part of it in the folder

**What happens:** if the app stops while you save a file from the vault, or one that somebody shared with you, a file such as `.arx-runa-decrypt-….tmp` stays in the folder that you chose. It has the part that was already decrypted. You did want the file there unencrypted, but not this copy, and nothing tells you about it. On macOS and Linux it is hidden, because its name starts with a dot.

**Why:** `DestinationFile` (`src-tauri/src/storage/pipeline/destination_file.rs`) removes the file if something fails, but it can't do that after a crash. The app doesn't remember which folders it saved to.

**Suggested fix:** save the path in the vault's database before the file is made, and remove it when it is done. When the vault is opened, delete the files that are still in that list. The path must not be saved unencrypted, because it can have the name of the user's folders.

**How to test:** put such a file and its path in place, and open the vault: the file must be gone, and other files in the folder must still be there.

## Security and privacy improvements

None of these is known to have exposed anyone's files. Some are limits of the design that can be made smaller.

### 15. Some points that aren't described here

The repo is public, so a few security points are only described on the maintainer's computer until they are fixed. They are in the files from December 2026 in `.claude/reviews/`, which git ignores.

**It is fixed in parts.** `.claude/reviews/issue-15-state.md` says which parts are done, and which one comes next. Read it first, do one part, and update it. The commits have the line `Part of known issue 15.`

### 16. Decrypted files are sent to the window as text

When you open a file, its contents are sent to the window as base64 text in a normal `String`, which isn't wiped from memory afterwards. **Where:** `src-tauri/src/ui/file_commands.rs:468`, `src-tauri/src/ui/sharing_commands.rs:968`, `src-tauri/src/ui/types/file_content.rs:12`.

**Fix:** send files through the `arxvault://` address that video already uses, or at least wipe the text on the Rust side. The video code also has one copy that Tauri owns and the app can't wipe (`src-tauri/src/ui/video_stream.rs:182-186`). That one is accepted.

**Test:** open a file, lock the vault, and look for known text from the file in a memory dump, with the tools in `docs/notes/zero-trace-forensic-tools.md`.

### 18. `rclone.conf` is on disk while the vault is open

**Don't fix this on its own:** issue 139 will solve it ([Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)).

The login for the cloud is in a file while the vault is open. It is in a randomly named temporary folder that only you can read, it is deleted when the vault is locked, and leftovers from a crash are deleted at the next start. Backups and shared files use other files, see issue 60.

**Test:** no `rclone.conf` on disk during upload, download and sharing.

### 19. Contact fingerprints are short and can't be marked as verified

**Don't fix this on its own:** the review of sharing (issue 121) decides how.

The fingerprint you compare with a contact is the first 8 bytes of a SHA-256 hash (`src-tauri/src/sharing/identity.rs:19`). The app doesn't remember whether you compared it.

**Fix:** show at least 16 bytes, let the user mark a contact as verified, and warn if a contact's key changes. **Test:** a changed key must remove the mark.

### 20. The commitment in share packages differs from the paper

**Don't fix this on its own:** the review of sharing (issue 121) decides how.

Share packages use a construction based on CTX by Chan and Rogaway. In the paper, the hash covers the key, nonce, additional data and the normal tag. The code hashes the key, nonce and the whole ciphertext, and leaves out the additional data (`src-tauri/src/sharing/ctx_aead.rs:33-60`). That is fine as long as the additional data is always empty, as it is now.

**Fix:** add the additional data to the hash, or make the function refuse anything but empty data. `blake3::keyed_hash` would also be cleaner. A new hash changes the format, so old packages need a version number. **Test:** the same package with other additional data must be rejected, and old packages must still open.

### 21. Argon2id only uses one processor core

The setting `p=4` is part of the calculation, but the `argon2` 0.5.3 package runs all four parts on one core. Unlocking takes longer than it needs to, while someone guessing passwords can use all their cores.

**Fix:** version 0.6.0 has a `parallel` feature. The result is the same, so old vaults still open. The time saved could be used for stronger settings. **Test:** the same password must give the same key before and after.

### 22. The cloud can see the tier and the recovery method

**Don't fix this on its own:** issue 94 replaces `vault-header.json`, and its new format decides this.

`vault-header.json` has to be readable before the vault is open. It shows whether the vault uses a key file (`tier`) and whether it has a recovery phrase (`method: "bip39"`). It doesn't show any keys.

**Fix:** always have the same number of recovery slots, filled with random data when unused, and without a method name. The tier can't be hidden as easily, because the app needs it to know what to ask for. **Test:** headers with and without a phrase must look alike.

### 23. An old copy in the cloud isn't noticed

**Don't fix this on its own:** issue 95 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). An older list is then merged like any other, so it can't replace anything. The app won't tell the user, because nothing is lost.

A sync only stops when the list in the cloud has a sync that this device doesn't know (`read_manifest_contents` in `src-tauri/src/storage/cloud/folder_check.rs`). If the cloud has an older copy than last time, for example after a restore at the provider, it is overwritten without a message.

**Fix:** save the counter of the last list that this device saw there, and tell the user if the cloud has a lower one. Forget the counter when another storage is chosen (`forget_seen_manifest` in `folder_check.rs`), because that can be an older backup. **Test:** put an old manifest back in a test cloud and sync.

### 24. Videos, HEIC and TIFF files keep their metadata

Location and camera data is only removed from JPEG and PNG. iPhone photos are often HEIC. The files are encrypted, so the cloud can't see it, but the people you share with can.

**Fix:** say so when sharing, and add HEIC and MP4 first. **Test:** upload a file with location data and check that it is gone.

### 25. One error type sends its text straight to the window

`SharingError::NotSupported` sends its text on unchanged (`src-tauri/src/ui/error.rs:125, 210`). Today the text is always written in the code, so nothing leaks. Later code could put something private in it.

**Fix:** use fixed reasons instead of free text. **Test:** each reason gives the expected message.

### 38. Weak password settings from the cloud give no warning

**Don't fix this on its own:** issue 94 replaces `vault-header.json`, and its new format decides this.

On a new device, the Argon2id settings come from `vault-header.json` in the cloud, because there is no local copy to compare with. Settings below OWASP's minimum are rejected (`src-tauri/src/storage/cloud/vault_header.rs:224`), but settings between the minimum and the app's own defaults are accepted without a word. The app only creates vaults with its defaults, so weaker settings mean that someone changed the file.

**Fix:** tell the user before they type the password. **Test:** a header with weaker settings gives the warning, and one with the defaults doesn't.

---

### 69. Data after the picture in a photo is kept

Some phones and cameras store more after the picture in a JPEG, for example a second, smaller picture with its own location data. Some programs also leave the old picture after the end of a cropped PNG. `strip_exif` (`src-tauri/src/storage/pipeline/exif.rs`) copies everything after the first picture unchanged, so it stays in the file, and the app doesn't say so. The files are encrypted, so the cloud can't see it, but the people you share with can.

**Fix:** remove metadata from the pictures that follow too, and decide what to do with data that isn't a picture: removing it without a word would lose something the user uploaded. **Test:** upload a photo with a second picture that has location data, and check that it is gone.

### 71. File names can show on the lock screen after "Pull & Sync"

**Don't fix this on its own:** issue 135 will solve it ([Decision-014](architecture-decisions/014-one-open-vault.md)). The window starts over after a lock, so the message is gone.

If the vault is locked while "Pull & Sync" is running and some files got a new name because of a conflict, a message with their names is shown for four seconds, also when the vault is locked.

**Why:** `pull_and_reconcile_then_sync` (`src/state/sync_context.rs`) doesn't check that the vault is still open. **Fix:** leave out the names if it isn't, as `warn_about_kept_metadata` (`src/vault.rs`) does. **Test:** lock the vault before the answer arrives, and check the message.

### 75. Some damaged JPEG files keep their metadata without a warning

A JPEG with stray bytes right after its first two (`FF D8`) is saved unchanged, with its location data, and the app doesn't say so. Many programs skip such bytes and still show the photo, so it isn't clear that anything is wrong with it. It is rare.

**Why:** `is_image_magic` (`src-tauri/src/storage/pipeline/exif.rs`) only takes a file for a JPEG if it starts with `FF D8 FF`. That keeps the warning away from other files that happen to start with `FF D8`. **Fix:** treat a file that starts with `FF D8` as a photo that can't be read if its name also ends in `.jpg` or `.jpeg`. **Test:** a photo with stray bytes there must give the warning, and another kind of file with the same two bytes must not.

### 98. Sharing from Backblaze B2 needs a key for the whole account

**Don't fix this on its own:** the review of sharing (issue 121) decides how.

When you connect Backblaze B2, the window says where to make a key, but not which rights it needs. With a key for one bucket, everything works except sharing. For a share, the app makes a new key (`src-tauri/src/sharing/b2_api.rs`), and that needs the right `writeKeys`. Backblaze [says](https://www.backblaze.com/docs/cloud-storage-application-key-capabilities) that this right gives full access to the account. So whoever wants to share has to give the app more than the folder of the vault, and the hint about `writeKeys` is only in the error of the backend.

**Fix:** say in the window which key to make: one for a single bucket if you don't share, and what the other one can do if you do. Look for a way to share without `writeKeys` in the review. **Test:** with a key for one bucket on a real cloud, sharing must say what is missing, and everything else must work.

### 111. Copies of the keys aren't protected against being written to disk

**After issue 134:** the open vault holds the keys, and running work borrows them ([Decision-014](architecture-decisions/014-one-open-vault.md)). Each key also holds the marker that the lock waits for, so that a key in another thread is counted too. Issue 94 replaces the keys after that, and keeps the new ones in the same place. The names below are those from before issue 94.

**What happens:** the keys of the open vault are locked in memory, so the system never writes them to its swap file. But while the app uploads, downloads, shares or syncs, it works with copies that aren't locked. If the computer runs low on memory during a long upload, such a copy can end up on the disk. The copies are wiped after use.

**Why:** the session has its keys in `SecureBytes`, but the functions that use them want a `KeyEncryptionKey`, `SqlcipherKey` or `ManifestKey` (`src-tauri/src/crypto/types/mod.rs`). Those keep their bytes in a `SecretBox`, which is ordinary memory that is wiped, but not locked. So the keys are copied each time: in `extract_kek`, `extract_sqlcipher_key` and `extract_manifest_key` in the command files, in `auth/ceremonies/helpers.rs`, and in `storage` where the work goes on in another thread. They are also in a `SecretBox` while they are derived (`src-tauri/src/crypto/hkdf.rs`).

**Suggested fix:** share the keys instead of copying them.

1. The three key types keep their bytes in `SecureBytes`, and `derive_vault_keys` writes straight into them. All keys share one locked page, so this costs almost no locked memory.
2. `SessionKeys` holds them as `Arc<KeyEncryptionKey>` and so on. An `Arc` is a counted reference: whoever needs a key gets another reference to the same bytes, and the key is wiped when the last one is gone.
3. The functions that copy a key are removed.

Only deriving the keys can then fail because memory can't be locked, and no longer an upload that is about to start. Most functions already borrow the keys (`&KeyEncryptionKey`), so they stay as they are. Locking the vault already waits for running work before it drops the keys, so they are still wiped then.

The simpler way is to do only the first step and keep copying. But then every copy can fail, and there are still more copies than needed.

**What stays:** the master key, the keys of single files and what SQLCipher needs to open the database are also in ordinary memory for a short time. Decide for each if it should use `SecureBytes` too.

**How to test:** take each key as an upload or a sync gets it, and ask the system if its memory is locked, with `is_locked` from `src-tauri/src/memory/platform`. After the vault is locked, no reference to a key may be left.

### 112. A new key file is left behind when a key change fails early

**Fix it with issue 94**, which changes how new keys are made and saved.

If a key file change, or a recovery with a new key file, fails after the new key file is written but before the vault's keys change, the file stays on the drive. The vault still has its old keys. But the next try in the same folder stops, because there already is a key file. It is rare: deriving the new keys has to fail, for example because the computer has no memory left.

**Why:** `rotate_key_file` and `recover_with_phrase` (`src-tauri/src/auth/ceremonies`) write the file first, and derive the new keys after that. Only later errors remove the file. **Fix:** write the file as the last step before `change_vault_keys`. It belongs with issue 67. **Test:** `set_force_lock_failure` makes the new keys fail; the file must not be there afterwards.

### 113. A crash dump can have the keys and decrypted files

**What happens:** if the app crashes while a vault is open, the system may save the app's memory to disk, to help developers find the cause. That file (a crash dump, or core dump) can have the keys and the decrypted files that were open. Many Linux systems do this for every program. Windows and macOS only do it if somebody has turned it on, or in a smaller form.

**Why:** nothing in the app tells the system not to. Locking memory only keeps it out of the swap file.

The last piece of a large file that was added, up to 2 MB, can be in it too, also after a lock: `encrypt_file` reads with `tokio::fs::File`, which doesn't wipe its own buffer. `read_all` in `src-tauri/src/storage/pipeline/source_file.rs` shows how to read without it. Packing small files leaves copies too: the buffer in `pack_into_blob` (`src-tauri/src/storage/vault_ops/epoch_flush.rs`) grows with each file, and the old memory isn't wiped. Reserve all of it first.

**Suggested fix:** turn it off for the whole app when it starts, because SQLCipher's keys and the decrypted files are in ordinary memory: `RLIMIT_CORE` 0 on Linux and macOS, and also `PR_SET_DUMPABLE` on Linux, because a limit of 0 doesn't stop programs that collect the dumps, such as `systemd-coredump`. Find out what Windows Error Reporting saves, and how to leave the app out.

**How to test:** let a test program with these settings crash on Linux, and check that `coredumpctl` has no memory of it.

### 114. A shared file can't be opened while it is downloaded

**Don't fix this on its own:** the review of sharing (issue 121) decides how.

**What happens:** if you click "Download" on a file that somebody shared with you, and then open it before the download is done, one of the two can fail with an error. Trying again helps, and no file is damaged.

**Why:** both put the encrypted chunks in the vault's `staging` folder under the same names (`fetch_received_share_to_local` in `src-tauri/src/sharing/cloud.rs`), and the one that finishes first deletes them.

**Suggested fix:** give each download a folder of its own with a random name, which is deleted when it is dropped. Leftovers from a crash must be deleted too, for example when the vault is opened.

**How to test:** open and save the same shared file at the same time, with a mock cloud that lets one of them wait. Both must work, and nothing may be left in `staging`.

### 115. The code of the window isn't optimized, also in the releases

**What happens:** the installed app has the slow, large kind of code for its window that is meant for developers. The installer is larger than needed, and the window probably starts and reacts more slowly.

**Why:** `beforeBuildCommand` in `src-tauri/tauri.conf.json` runs `trunk build` without `--release`. The backend isn't affected.

**Tested:** the code of the window is 100 MB, and about 8 MB if it is optimized. It is compressed in the app, so the app itself shrinks by less than that. How much faster the window gets wasn't measured.

**Suggested fix:** use `trunk build --release`, but keep the quick build for the e2e tests and `run-app`, which use the same setting. `index.html` asks for `wasm-opt`, which Trunk only downloads for an optimized build. Add it to `scripts/download-tools.js`, so it is checked like the other tools. Without that the CI stops, because Trunk is offline there.

**How to test:** the `.wasm` file in `dist` is about 10 MB or smaller, and the e2e tests pass with `E2E_RELEASE=1`.

### 116. The first folder of an older vault isn't backed up after another storage becomes the primary

**What happens:** in version 0.1.10 and older, you make a vault in a folder, add another storage and make that one the primary. The first folder then becomes a backup, but nothing is ever copied to it again. The Destinations page still says "In sync" for it.

**Why:** a backup to a folder only runs on the device that has the folder (`sync_backup` in `src-tauri/src/ui/sync_commands.rs`). Those versions didn't save which device that is for the first folder of a vault, so no device feels responsible. Vaults that are made now do save it.

**Until it's fixed:** delete the folder on the Destinations page, and add it again.

**Suggested fix:** show such a backup as "Not used on any device", with a button that connects it to this device. The app can't guess it, because another device may have made the vault.

**How to test:** save a folder as a backup without a device. The page must not say "In sync".

### 118. A storage that was emptied can't be filled again

**Don't fix this on its own:** issue 94 replaces the check that notices it. Its rule K11 ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)) asks the user when a storage that had a keyring has none any more. What still has to be built with it is what follows after the answer.

**What happens:** the vault was synced, and then nothing of it is left in its main storage. For example, the folder was moved or renamed, or it is in the trash, or its drive isn't mounted. The app then changes nothing there, and says what to do. That is right as long as the folder can come back. If it is gone for good, the user has to add another storage under Destinations and make it the primary one. They can't choose to go on in the same place, and the app doesn't say which files are lost.

**Suggested fix:** ask the user. Either the folder or the drive comes back, or the files have to be uploaded again as far as this computer has them. In the second case, the window says which files can't be sent because this computer doesn't have them. Issue 72 is the same for backups (rule F3), so use one question for both.

**How to test:** sync a file, empty the storage and sync again. Nothing may be written there before the user has said so. After that, new files must be there, and the window must have named the lost one.

### 122. A password change refuses a second recovery phrase

**What happens** (tested): you set up a recovery phrase, and later a new one. Then you change the password or the key file, and type the new phrase to keep it. The app says "Invalid credentials", and nothing is changed.

**Until it's fixed:** if you have set up a phrase twice, change the password or the key file without typing a phrase, and set up a new one after that.

**Why, the fix and the test** are in `.claude/reviews/recovery-phrase-20261229.md`, because it belongs together with a part of issue 15.

It doesn't wait for issue 94, because it is small, and somebody can lose their only way in.

### 123. A sync from another device removes a new recovery phrase from the cloud

**Don't fix this on its own:** issue 94 will solve it. Its rule K13 ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)) makes a new vault key for a new phrase, so other devices take over the keyring that has it.

**What happens** (tested): you use the vault on two devices, and set up a recovery phrase on device A. The next sync on device B says that it worked, but it removes the phrase from the cloud. The phrase still works on A, and A's next sync puts it back. But if A is lost before that, the 24 words don't open the vault anywhere. On B, Settings says that there is no phrase, so a password change there makes the 24 words useless without a warning.

**Until it's fixed:** set up the phrase on the device that you use most, and sync that one last.

**Why:** each sync uploads the header of its own device, and the check before it (`check_folder_before_writing` in `src-tauri/src/storage/cloud/folder_check.rs`) only compares the keys, not the recovery slots.

**How to test:** set up a phrase on one device and sync another one. The header in the cloud must still have the phrase.

### 124. A new recovery phrase is never shown if you leave Settings too early

**What happens:** you click "Set Up Recovery", and open another page before the 24 words appear. That can take a few seconds, because the vault header is uploaded first. The words are then never shown, but the vault has a recovery phrase, and Settings says so. The result of a password or key file change is lost in the same way.

**Why:** the answer goes to the form in `src/settings.rs`, which is gone by then.

**It also happens if the vault locks or the app stops** before the words are shown (read). After issue 135, the window starts over then.

**Suggested fix:** show the words first, and let the vault take them only after a click on "I have written them down". Then no phrase can be valid that nobody has seen, wherever it stops. For the other results, keep the user on the page while the keys change, for example with the window that shows the progress of an upload (`ProgressModal`). Issue 94 adds more messages after a password change, so they need a place that stays too.

**How to test:** an e2e test that delays the answer of `setup_recovery`, as `vault_settings.spec.js` does for `change_password`. The words must be shown.

### 125. A new vault that has locked itself is shown as open

**Don't fix this on its own:** issue 135 will solve it ([Decision-014](architecture-decisions/014-one-open-vault.md)).

**What happens:** after creating a vault, the app shows one or two messages, about the key file and the recovery phrase. If you leave them there for 15 minutes, the vault locks. A click on "Remind Me Later" or "Set Up Now" then shows the pages of an open vault, but everything in them fails with an error. The "Lock" button brings you back.

**Why:** the window only takes over the new vault after that click (`complete_success` in `src/auth.rs`), and doesn't ask the backend if it is still open. When the vault locked, the window had nothing to close.

**Suggested fix:** let the window ask `get_session_status` before it shows the vault, or show the vault right away and put the messages on top of it.

**How to test:** create a vault with a short time limit, wait until it has locked, and click. The list of vaults must be shown.

### 126. Passwords and the recovery phrase aren't always wiped from memory

**What happens:** the app wipes passwords and the recovery phrase from memory after use, but it forgets some copies. They stay there until something else uses that memory, so they could end up in the system's swap file.

**Why:**

- `ChangePasswordForm` and `RotateKeyFileForm` (`src/settings.rs`) copy what you typed before they check it. If something is missing, such as the key file, they stop without wiping the copies.
- `setup_recovery` (`src-tauri/src/ui/auth_commands.rs`) copies the 24 words into a normal `String` for the answer to the window.

**Suggested fix:** keep the copies in `Zeroizing<String>`, which is wiped when it is dropped. The answer to the window then needs a small type around it. What Tauri and the browser part of the window copy themselves can't be wiped from here. Issue 16 is the same for decrypted files.

### 128. OneDrive can stop answering for minutes, and the app doesn't say so

**Don't fix this on its own:** issue 140 will solve it ([Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)).

**What happens:** after many requests in a few minutes, OneDrive answers "Too many requests" and asks the app to wait for about two minutes. rclone waits, but nobody else knows about it. The window looks as if the upload hangs. If it takes longer than five minutes, the app stops rclone, and the user gets an error that doesn't name the reason. It is most likely in the first upload of a large vault.

**How sure:** partly tested. The trial of Decision-013 met this limit with two vaults that synced without a pause for some minutes, and rclone's log shows the answer. In the app, it was only read in the code: nothing in `src-tauri/src/storage/cloud` looks for it.

**Why:** `run_rclone` (`src-tauri/src/storage/cloud/rclone_subprocess.rs`) only sees how rclone ends. The five minutes are `operation_timeout_seconds` in `sync_config.rs`.

**It can be related to issue 44:** all users of rclone share one login for OneDrive, and may share a limit too. That wasn't tested.

**How to test:** let a mock rclone wait as long as OneDrive asked for. The window must say that OneDrive wants the app to wait, and the upload must go on after that.

### 129. The tests on the real clouds leave empty folders behind

**What happens:** after each run, there are new empty folders in `arx-runa-test` on Google Drive and OneDrive. On 29 December 2026 there were 101 and 86. The six that were opened had no files in them.

**Why:** `cleanup_transport` (`src-tauri/src/tests/scenarios_real_cloud.rs`) only deletes files.

**Suggested fix:** at the end of each test, delete its own folder `ci-…` for good, with `rclone purge`. The old folders can be deleted by hand.

**How to test:** run the tests on the real clouds, and look into `arx-runa-test` afterwards.

### 130. A device with an older list of files can clean up too much in a backup

**Don't fix this on its own:** issue 95 will solve it ([Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md)). Then only one device updates each backup (L11). A backup that is added again on another device can already have a list, so that one must be merged first.

**What happens:** a backup in the cloud can be updated by all devices. Each one replaces the list there with its own, and deletes the contents of all files that aren't on it. Normally that is right, because a sync with the vault's storage comes first, and it stops if the list there is newer. But that storage can be gone. If you then fetch the vault from an older copy and sync, the newer files are deleted from the backup. On Google Drive, OneDrive and Backblaze B2 their contents are in the trash for 30 days, but on S3 they are gone at once. A device that still has the newer list can then no longer open those files.

**Why:** `check_backup_before_writing` (`src-tauri/src/storage/cloud/folder_check.rs`) only compares the keys. It doesn't look if the list in the backup is newer, as `check_folder_before_writing` does for the vault's storage.

**Until it's fixed:** if the storage of your vault is lost, fetch the vault from the backup that was synced last, or go on with the device that was synced last.

**How to test:** sync a file from the first device to a backup. Then sync the backup from a second device that doesn't know the file, with an empty storage. The file must still be in the backup.

### 131. The same storage can be in a vault twice, and a sync can then delete new files of another device

**What happens:** nothing stops you from adding a storage that the vault already has. If one of the two is the primary, each sync also treats that folder as a backup, and deletes what isn't on this device's list. If another device is uploading files at that moment, its list isn't there yet, so the new files are deleted. That device has already removed its own copies, so the files are on the list but can't be opened. On S3 and in folders they are gone for good.

It is easy to get there: you lose the storage, fetch the vault from a backup, and add that backup's storage again to make it the primary (issue 52).

**Why:** `add_destination` (`src-tauri/src/ui/destination_commands.rs`) doesn't compare the new storage with the others, and `sync_backup` (`src-tauri/src/ui/sync_commands.rs`) only leaves out the one that is marked as primary.

**Until it's fixed:** look at the Destinations page. If a storage is there twice, delete the one that isn't the primary. That only removes it from the list, not the files.

**Suggested fix:** let `sync_backup` skip a folder that is also the primary one. The logins can differ, so don't compare those. The list in the folder shows it: each upload is encrypted differently, so if a backup has exactly the list that this device just sent to the primary (`last_seen_manifest`), it is the same folder. Then tell the user to delete the second one. Also refuse to add a folder on this computer, or a bucket, that is already there.

**How to test:** add the storage of a vault as a backup too. Put a blob there that isn't on the list yet, and sync. The blob must stay.

### 132. Deleting many files from the cloud takes very long

**Don't fix this on its own:** issue 140 will solve it, together with issue 88, which has the same cause ([Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md)).

**What happens:** if you delete a large file or many files, the next sync can take very long, and the bar doesn't move. A file of 4 GB has about 1000 blobs. Until the sync is done, you can't change the password or the primary storage. If you close the app, the next sync goes on where it stopped.

**Why:** the app starts rclone once for each blob, one after another (`drain_pending_deletions` in `src-tauri/src/storage/cloud/sync.rs` and `delete_removed_blobs` in `src-tauri/src/storage/cloud/backup.rs`). Each start costs 1 to 4 seconds. It is worst for a backup that had the mode "Accumulating" in version 0.1.10 or older, because its first sync has to delete everything that was ever deleted from the vault.

**Suggested fix:** give rclone a list of all blobs at once (`rclone delete --files-from`), and show the progress. Don't only add a time limit: then a backup on a slow cloud can grow faster than it is cleaned up.

**How to test:** delete a file with many blobs and sync. rclone must be started only a few times.

### 134. One open vault, and one way to lock it

**What to build:** [Decision-014](architecture-decisions/014-one-open-vault.md). It says what the open vault holds, what a lock stops, and what it waits for.

**Today:**

- Locking is written twice in `src-tauri/src/auth/session/manager.rs`: in `lock` and in `run_timer`. `lock_session`, `delete_vault` and the closing of the window (`src-tauri/src/lib.rs`) each clean up something else after it. The timer leaves the most: the connection, the ID in `AppState` and the downloaded parts of files.
- A command that has begun goes on after a lock, with copies of the keys and the database.
- **Quitting with Cmd+Q on a Mac, and an update, don't lock the vault** (read). Only the button that closes the window does it.

**Steps:**

1. `OpenVault` in `auth/session` gets all parts. The connections are those of issue 139: dropping one stops its rclone, so a lock has no file to remove. The parts are: keys, database, connection and login, paths, unlock methods, sync status, the paths that may be shown in the file manager, and the locks for syncing and packing. It is made complete, and only then can it be borrowed. A cloud that can't be connected doesn't stop it.
2. `run` and `finish`, and the marker that the lock waits for. A command gets the vault as an argument (Tauri's `CommandArg`), so it can't forget to ask if one is open. Move all commands to it, a file at a time.
3. One way to lock, one timer that looks once a second, and `RunEvent::Exit` for every end of the app. On Windows, the updater ends the app itself, so it needs its hook `on_before_exit`.
4. Remove what isn't needed any more: the gate and its counter, `begin_vault_operation`, `run_until_locked`, `NoOpCloudTransport`, and `active_vault_id` in `AppState`. Downloaded parts of files are removed at the end of a lock, and again when the vault is opened, for after a crash.

**Packing small files at a lock must stay for now**, although the decision removes it because a sync packs them. A small file can only be opened once it is packed, and a vault without a storage never syncs. So first let `download_file` read a file that waits in the database.

**The last step of adding a file must not be stopped halfway:** the database works on another thread, which goes on when the work is dropped. It could then put the file on the list after the next unlock has removed its parts. So `add_file` in `src-tauri/src/auth/session/vault_files.rs` only stops the encryption, and the lock waits for the rest. The tests in `src-tauri/src/tests/scenarios_lock.rs` check it, and stay. Look for the same in the other commands.

**Work that stands still must not hold back the automatic lock.** The decision says that the timer only counts while nothing is borrowed. But reading a file from a network drive that is gone can take forever without an error, and the vault would then stay open. So `add_file` counts each piece of data that arrives as activity, and the timer goes on in between. Finished parts aren't enough: a photo is read completely before its first part is done, which can take long on a slow drive. Tests check both. Do the same in `run`: a sync gets such signs from its connection (issue 140), or from each blob that is done.

**Look at each step that changes something in the cloud and notes it here:** a lock now stops it halfway, as a crash does. Making or removing the login of a share belongs in `finish` together with the note. Adding a file, a sync and "Pull & Sync" were stopped at every point, and no file was missing. A backup and sharing weren't tried.

`replace_metadata_store` and `swap_active_session` stay until issues 94 and 95 are done.

**How to test:** for each long command, lock halfway: the lock must be done within a second or two, no key, database or login may be left, and the next try must work. A key change must be finished. With a short time limit and a slow simulated cloud, a sync must finish, and the vault must lock afterwards. Stop each of these flows at every point, lock, open the vault and compare the files. Update the invariants 7 and 17, `.claude/rules/auth.md`, `tauri.md` and `storage.md`, and `docs/how-it-works/unlocking.md`.

### 135. The window starts over after a lock

**What to build:** when the backend says that the vault is locked, the window loads itself again ([Decision-014](architecture-decisions/014-one-open-vault.md)). So nothing of the vault is left in it, and answers that come too late have nowhere to go. After issue 134.

**Try this first**, on Windows and Linux, and by hand on a Mac: lock during an upload and during a sync. The list of vaults must be shown within a second, and nothing may be left in the window or go wrong in the next vault. During development, the window already loads itself again while a vault is open, but nobody has tried it at a lock. If it doesn't work, all state of the open vault moves into a component that only exists while a vault is open. That solves the same, but it is more work.

**Also needed:**

- The page asks the backend why the vault was locked, and says it: by the timer, by sleep or by the USB drive. Messages from before are gone, so nothing else can. An error after deleting a vault can be shown there too (issue 103).
- When you click "Lock", the files disappear at once, also if the lock still waits for a key change.
- Remove what isn't needed any more: the three `clear` functions, `hide_file_names`, and the comparison of the vault in `warn_about_kept_metadata`.
- A sign-in to a cloud must be stopped by the backend, because the page can't do it any more. Issue 141 builds that.

**How to test:** e2e tests that lock during an upload of several files and open another vault, that lock during "Pull & Sync", and that let a new vault lock itself while the messages about the key file are shown.

### 136. Small files that are packed together can be lost in a power cut

**What happens:** this only affects vaults that pack small files together, which you choose when you make the vault. If the power goes out within seconds after a sync or a lock has packed them, they can be on the list without their contents, and can't be opened. If you delete the originals, they are lost. A sync that has uploaded them is safe.

**Why:** `pack_into_blob` (`src-tauri/src/storage/vault_ops/epoch_flush.rs`) writes the packed blob with `tokio::fs::write`, which doesn't wait until it is really on the drive. The database does wait, and removes its own copy of the files in the same step. Large files don't have this problem: `write_owner_only` waits for each part.

**Suggested fix:** write the blob with `write_owner_only` in `src-tauri/src/storage/staging.rs`, as `encrypt_file` does. **How to test:** a test can't cut the power, so check by reading that nothing else writes blobs without waiting.

### 137. A dropped folder with a named pipe stops the upload without an error

**What happens:** on Linux and macOS, a folder can have a named pipe in it, which programs use to talk to each other. It looks like a file. If you drop such a folder on the window, the upload waits forever at the pipe, and the files after it aren't added. The vault locks itself after 15 minutes, and then a message says that the upload was stopped.

**Why:** `list_local_directory` (`src-tauri/src/ui/file_commands.rs`) returns everything that isn't a folder as a file, and `encrypt_new_file` (`src-tauri/src/storage/vault_ops/upload_file.rs`) opens it. Opening a pipe waits until another program writes to it.

**Suggested fix:** let `encrypt_new_file` refuse what isn't an ordinary file, with an error that names the reason. **How to test:** on Linux, add a pipe made with `mkfifo`. It must fail at once.

### 139. One rclone for each storage, with the login only in memory

**What to build:** [Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md), rules C1 to C5, C7, C10 and C12, and the time limit in C8.

**Done already:** rule C6 (invariant 23), and the code and commands that nothing used are gone. C6 had to come first, because a running rclone can upload into a folder that is in the trash without an error.

**Today:** the vault's storage, each backup, the check of a new login, a new vault, a fetch, and shares with their receipts each write a login file and start rclone in their own way.

**The design was chosen on 29 December 2026:** the connection starts rclone at its first use, so opening a vault never waits for it. If rclone is gone, the work that needed it fails, and the next work starts a new one, with a new port and password. The connection does this itself, because about 15 places use it and one of them would forget it. After a lock it is closed for good: a command that still runs can't start rclone again. The session owns it, in place of the path to `rclone.conf`, so the automatic lock stops it too. The app keeps the login in its own memory while the vault is open, because it needs it for a new start and for B2's own API. Not chosen: starting rclone when the vault opens, and one rclone for each task.

**Steps:**

1. A type for a login, saved as JSON. The code that reads and writes rclone's config format goes, except for a section that the user pastes. Old vaults don't have to work.
2. The connection: start, port, password, stopping, and the commands. Use `operations/copyfile` for an upload, `--rc-serve` for a download, `operations/list` to list, and `operations/stat` for `look_up`: up to eight at the same time, after one `fscache/clear`. For more than 256 files, one listing is faster, as now. A copy must replace a file that looks the same, in both directions, as `--ignore-times` does now. Forget rclone's memory also before a header or a list is downloaded (C5), because a sync decides by them what it may replace. A blob never changes, so it doesn't need that. Start rclone with `--rc-server-write-timeout 0`: without it, an upload that takes longer than an hour works but gives an error, and a download is cut off (tested with a shorter limit). rclone doesn't try a whole command again in this mode, so the app does that, three times as now. But it waits longer in between, at least half a minute in total: after a sleep, the internet took 15 seconds to come back, and three quick tries all failed. Never log an error with its `input`, because that can be the login.
   How rclone ends with the app (C4) worked on all three systems, also when the app was killed while it started eight at once. The code is in the git history: `git show 8ab8bbc:trial/src/main.rs`, the functions `start` and the constant `STOP_WITH_THE_APP`. Don't use `kill_on_drop` on macOS and Linux: it kills the shell, and rclone goes on.
3. All places use it. The tests with a mock cloud stay as they are, because `CloudTransport` stays.
4. Remove what isn't needed any more: `TemporaryRcloneConfig`, `TemporaryConnection`, the session's `rclone.conf` with its clean-up at a lock and at the start, `ensure_folder` (the connection does it now, C12), `SyncConfig`'s time limit, and one of the two ways to download.

Trash or for good is chosen for each command, as `name,use_trash=false:` for example. Take the options from a table by type of storage, with those of issue 108.

The sign-in may keep its file until issue 141. A new login that is checked already uses the new connection.

**Tried with rclone 1.76.1 on Windows:**

- It starts in 0.33 seconds. The first command after that takes about a second, because it signs in.
- The login goes in with `config/create`, with `nonInteractive` and `noObscure`. A login that is sent with each command can't have a name, and then a renewed one isn't kept.
- A missing file or folder is always status 404, and `operations/stat` gives `"item": null`.
- If the app drops a request, rclone stops the copy and removes the partial file. But if rclone itself is killed during an upload to a folder or a drive, `<name>.<letters>.partial` stays there. Check that nothing removes such files today, and let the new connection do it.
- `--rc-serve` gives an error for a folder in the place of a file. But with a `/` at the end of the path, it gives a web page.

**How to test:** open a vault with a cloud, and look for its login in the vault's folder and in the app's folders in the temporary folder: today it is there. Then no login on the disk during a sync, a backup, a share and a fetch, and rclone is gone after a lock, on all three systems. On a real Google Drive: put the vault's folder in the trash from another connection during a sync. The sync must stop with the message about the emptied storage, also the next time, and the copies on this computer must stay. When the folder is back, the next sync must send them. Do the same before a sync that only changes the list: it must not end up in the trash. Four uploads at the same moment into a new folder, with an `fscache/clear` in between: there must be one folder, with all four files in it. Another program without the password must be refused. The tests on the real clouds must pass. Update invariants 7, 10, 22 and 23, `.claude/rules/storage.md` and `sharing.md`, `docs/how-it-works/cloud-sync.md`, the security model and the glossary.

### 140. Delete many files at once, and say when a cloud wants the app to wait

**What to build:** rule C8 of [Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md), and deleting in batches. After issue 139.

- **Deleting:** `CloudTransport` gets one function that deletes many files and says for each one if it worked. It uses rclone's `job/batch`. The queue of a sync, a backup and the deletion of a vault use it, a few hundred at a time, so that the bar moves and a lock loses little. A file that isn't there counts as deleted. What fails stays in the queue.
- **Waiting:** with the detailed log (`-vv`), rclone 1.76.1 writes this when OneDrive wants the app to wait: `DEBUG : Too many requests. Trying again in 35 seconds.` Look for that line. `pacer: Rate limited, increasing sleep to …` isn't enough, because rclone also writes that when there is no internet. The detailed log can have the login in it, so follow C10. The window says that the cloud wants the app to wait, and for how long.
- **No time limit for a transfer:** the five minutes in `sync_config.rs` go. They also stop a large list on a slow line, every time. rclone gives up by itself when no data arrives (`--timeout` and `--contimeout`, shorter than their defaults).

**Measured:** 10,000 deletions, calculated from 21 with four at once: 4 minutes on Backblaze B2, 40 on Google Drive and 25 on OneDrive, instead of 3 to 8 hours.

**How to test:** delete a file with many blobs and let one of them fail: only that one may be tried again. Let a mock cloud ask for a pause that is longer than five minutes: the window must say so, and the upload must go on. Measure a few hundred deletions on the real clouds.

### 141. The backend signs in to a cloud, and saves renewed logins

**What to build:** rules C9 and C11 of [Decision-015](architecture-decisions/015-rclone-runs-in-the-background.md). After issue 134, because the open vault saves the login, and there is then one way to lock. Before issue 135, because a page that loads itself again can't stop a sign-in.

- **The sign-in:** one object in the app with its own rclone. It asks rclone's questions with `config/create` and `config/update`, waits for the browser, and keeps the login until it is used. The page gets an ID and what to show. `ChosenStorage` gets that ID in the place of a login. Today the page asks every two seconds, holds the whole login, and gives up after five minutes, while the backend does after three.
- **Stopping** is dropping it: on a lock, a new sign-in, "Cancel" and the end of the app.
- **The link** for when the browser doesn't open is a button that calls `open_url` (issue 63).
- **Renewed logins:** after the first command of a connection, and when work with it ends, the open vault compares the login and saves a new one (C9). A lock may lose the last one: Microsoft still accepts the one before it for 90 days.
- **An expired login:** `invalid_grant` becomes an error of its own. The window says that the login has expired, and offers "Sign in again" there and on the Destinations page, for Google Drive and OneDrive. `replace_google_drive_login` becomes one command for both, and still refuses an account without this vault. For a pasted login, the user pastes a new one.
- Leave a place for the user's own client ID for OneDrive (issue 44).

**How to test:** with an imitation of the sign-in server: a whole sign-in, one that is stopped by a lock, and one that is started while another waits. After that, no rclone may run and the port 53682 must be free. A renewed login is there after a lock and an unlock. If the user signs in again during a sync, the new login must stay. An expired login must lead to "Sign in again". By hand: sign in to both on the real clouds, and change the login of a vault that is in use (issue 46).

### 142. Of two files that are added to an empty vault at the same moment, one can disappear

**What happens:** one of the two files is in the list, and the other isn't, without an error. Its contents are still in the vault, but nothing in the app shows them. If you delete the original, you can't get at the file any more.

It only happens with the very first files of a vault, if both start within a few milliseconds. By hand that is almost impossible: you would have to use "Upload File" and drop another file at once. It was tested with two drops at the same time. The window no longer accepts the second one, but the backend still has the problem.

**Why:** `get_or_create_root` (`src-tauri/src/storage/vault_ops/root_folder.rs`) looks if there is a top folder, and makes one if not. Both files find none, so each makes its own, and only the last one is remembered in `root_id`.

**Suggested fix:** make the top folder together with the vault, so that it is always there. Then `list_directory` doesn't need an answer for a vault without one either. Look at the vaults that are fetched or pulled too: `pull.rs` also calls `get_or_create_root`.

**How to test:** add two files with `SessionManager::add_file` at the same time to a new vault, many times. Both must be in the list each time.

### 143. The progress of dropped files disappears when a sync ends

**What happens:** you drop files on the window while a sync is running. When the sync ends, the window with the progress disappears, although the files are still being added. They do arrive, and the list shows them at the end. Until then, nothing says that the app is busy, and you can drop more files, which are then added at the same time.

**Why:** the list is loaded again after a sync. `VaultBrowser` (`src/vault.rs`) shows a spinner in the place of the list meanwhile, and `DropZone` with its progress is part of what is replaced.

**Suggested fix:** put `DropZone` around the spinner and the list, so that it stays. The windows of a file in the list, such as "Downloading file", have the same problem. They would stay if the old list stays until the new one is there.

**How to test:** in an e2e test, click "Sync" and drop a large file at once, as `files.spec.js` does. The window must stay until the file is in the list.

### 144. Saving a shared file waits for the receipt

**Don't fix this on its own:** issue 134 will solve it. Then a lock and the end of the app stop everything that still runs, and since issue 139 there is no login on the disk.

**What happens:** after you save a file that somebody shared with you, the window with the progress stays until the sender's receipt is sent. It says that the file is already saved. That normally takes a few seconds. But if the connection stops at that moment, it can take five minutes, and meanwhile the window covers the whole app, also the lock button.

**Why:** `download_received_share` (`src-tauri/src/ui/sharing_commands.rs`) waits for `write_receipt_blob`. Until that is done, the login for the sender's cloud is in a file in the vault's `staging` folder. If the receipt were sent in the background today, closing the app would leave that file behind (see issue 60).

**Suggested fix:** end the command when the file is saved, and send the receipt in the background as a part of the open vault, so that a lock stops it. `import_share` waits for its receipt too.

**How to test:** let the upload of the receipt stand still. The window must close when the file is saved, and after a lock nothing may still run.

### 145. A dropped connection can make the app take its own list for one of another device

**Don't fix this on its own:** issue 94 replaces the note that causes it.

**What happens:** the list of files is uploaded, but then the connection drops before the app has read it back. Before the next sync, you recover the vault on this computer with the phrase. After that, every sync stops and says that the cloud has another copy with the old password, although no other device was involved. Nothing is lost, and the message says what to do.

**Why:** `push_vault` and `try_upload_changed_keys` only note the checksum of the list (`remember_seen_manifest`) when it was read back. After the recovery, the app has new keys and can't open that list, so it only goes by the checksum. It was the same before when the answer to an upload got lost.

**Suggested fix:** note the new checksum next to the old one before the upload, and accept both until one of them was seen.

**How to test:** let the read-back fail in the mock cloud, recover with the phrase, and sync. It must work.

## Ideas for later

| No. | Idea | Note |
|-----|------|------|
| 26 | Hardware keys such as YubiKey | FIDO2 with `hmac-secret` can give the same secret every time, so it could replace the key file. The report says it can't, but that is only true for the signature. |
| 27 | Sharing with a group | One encrypted file and one key package per person. See `docs/notes/future-multi-user-manifest-design.md`. |
| 28 | Padmé padding | Less wasted space than today. Should be a choice, because it shows more about file sizes. |
| 29 | New key for a single file | The design allows it, but nothing in the app does it. |
| 30 | Hide upload times | The cloud can see when files are uploaded. Uploading at fixed times would hide some of it. |
| 31 | Several vaults open at the same time | |
| 32 | Move a vault to another storage in one step | Today: add the new one as a backup, sync, and make it the primary storage. |
| 33 | Merge single files in a conflict | Instead of only making a "(conflicted copy)". Builds on issue 5. |
| 34 | Shares that update | Today a share is a copy from the moment it was made. |
| 35 | Sharing from OneDrive | Not possible today without an account for the receiver. See `docs/notes/gdrive-onedrive-sharing-feasibility.md`. |
| 117 | Connect the storage first, then name the vault | A form in steps. Errors with the storage come before you type a password, and when you fetch a vault, the app can see whether it needs a key file. The app must keep the login between the steps. `ChosenStorage` was made with this in mind. |
| 36 | A written manual test | Picking files in the real file window, a real USB drive and signing in to a cloud can't be tested automatically, and no scan replaces trying the app. |
| 37 | A security test by someone else | Nobody outside the project has tested the app. Until then, we check the keyring of issue 94 ourselves, see Decision-013. |
| 86 | One list of files for each device | Decided: not this, but lists that are never overwritten. See [Decision-013](architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md). |
| 96 | Encrypt everything again | For when somebody else knows the password and may have copied the old lists. New keys for all files, and every file is uploaded again. Builds on idea 29 and issue 94. |
| 97 | Send only the changes in a sync | Makes syncs of very large vaults faster. The simulation of it found no mistakes, but each device must remember what it has sent. Lists already say whether they are complete (rule L10 in Decision-013), so it can be added later. |
| 100 | Recently deleted | Decided on 27 December 2026: not this. Deleted means deleted (rules M4 and M5 in Decision-013). |

**Limits that are chosen, not bugs:**

- If you lose both the key file and the recovery phrase, nobody can open the vault.
- Revoking a share can't remove a file that has already been downloaded.
- If a contact's private key is stolen, old share packages to that contact can be opened (no forward secrecy).

---

## Checked and not a problem

So nobody has to check these again:

- **"The backup writes an unencrypted database to disk":** wrong. The file has no SQLite header and no readable table names, and it only opens with the vault's key. Tested.
- **"A backup destination can't get files that are no longer on the computer":** wrong. They are fetched from the primary destination.
- **"Folders can't be deleted" and "Files aren't private to the user on Windows":** both are in place.
- **The security reviews from May 2026** (kept outside the repo):
  - Fixed: A-001, B-001, C-001 to C-005, D-001, D-002, E-001, E-002, F-001, G-002 to G-004 and H-001 to H-003. D-003 is mostly fixed.
  - Accepted: G-001, see issue 16.
  - Still open, but harmless today: C-006, see issue 25.
  - No longer relevant: H-004 and H-005, because the code is gone. B-002 was only information.
