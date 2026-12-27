# Decision-013: No file in the cloud is overwritten

**Date**: 2026-12-27  
**Status**: Accepted. A trial comes first (issue 91 in [Known Issues](../known-issues.md))

## Context

A review of the whole app looked at every problem that was found since December 20, and at what they have in common. Most come from two causes:

- **All devices share one list of files, and each sync replaces all of it.** No lock works with every provider, so a device can replace the list of another one. [Decision-012](012-the-list-of-files-has-a-history.md) made that repairable, but not impossible, and every fix added a check.
- **The password makes the keys that encrypt everything.** So a new password has to encrypt the list and all file keys again, on every device and in every storage. It can be interrupted in many places, and other devices are locked out.

## Decision

**Lists.** Every sync reads all lists in the cloud and merges them into its own database, row by row. If none of them has everything, it writes one that does, under a new random name. Once that one can be seen and opened, the others are removed. So nothing that a device has written can be lost because another one writes too, and no device has to remember what it has sent.

**Keys.** The vault has its own random key, and each password change makes a new one. A key file holds all vault keys so far. It is locked with the password, and also with the recovery phrase. For that, it has a public key that belongs to the phrase, so a password change doesn't need the phrase.

**Lists and key files follow the same rule:** read all, write one that has everything, remove the others. This is built once and used for both. The difference is that only a key file can make a device wait (K1 and K8).

**Order of a sync:** key files, then read and merge all lists, then upload blobs, then write a list if needed. Once that list can be seen, remove the other lists, and then the blobs that nobody needs any more.

A *blob* is an encrypted piece of a file, or several small files packed together. Blobs never change, so they need none of this.

## The rules

Every rule was found or confirmed by a simulation, `src-tauri/tests/sync-simulation/sync_simulation.py`. The last column is the situation there in which the rule matters. **Each rule needs its own test in the real code, with the same situation**, because random runs find some mistakes only once in hundreds of runs, or never.

### Keys

| | Rule | Situation |
|---|---|---|
| K1 | If a key file is there whose password hasn't been typed on this device, the device doesn't sync until it is. It uploads nothing and removes nothing. The window says that it waits, and why. | `new_password_not_typed_yet` |
| K2 | The app never asks for a password that was replaced. A key file is replaced if another one has all its keys and a newer current key. Which keys a file has can be seen without the password; the keys themselves can't. | `two_passwords_one_after_the_other` |
| K3 | A new key file holds all older keys. Key files are only removed if one that is there has all keys of all the others, and is at least as new. If none has (two passwords were changed at the same moment), the device where both were typed writes one with all keys, locked with the password of the newest. It makes no new vault key for that, otherwise the devices never finish. | `two_passwords_at_the_same_moment` |
| K4 | "Newest" is the highest counter, then the highest device ID, then the highest key number, never the clock. So of two passwords that were changed at the same moment, all devices keep the same one. Of equal key files, the one with the smallest name stays. | `two_passwords_at_the_same_moment` |
| K5 | A device remembers one key file: the newest that it knows, from the moment it is made. If it got lost, it is sent again. | `new_key_file_never_arrives` |
| K6 | A key is only used for lists once its key file can be seen, and a device never goes back to an older key. | `new_key_file_never_arrives_but_the_list_does` |
| K7 | A key file only counts if it was downloaded and opened. A damaged one is ignored, and removed by the device that sent it. It has a checksum, so the app doesn't ask for a password that can't work. | `new_key_file_arrives_damaged` |
| K8 | If a device's key file is missing, it waits before it sends it again: longer than a new file can take to show up (one hour, until the trial has measured it). It doesn't sync meanwhile, and the window says why. Otherwise it can bring an old password back, because a newer key file may be there that it can't see yet. | `new_key_file_shows_up_late` |
| K9 | But it does send it again. Otherwise the old password works again after the provider puts the folder back to an earlier day. | `provider_puts_the_old_key_file_back` |
| K10 | It looks again right before it writes a key file. If anything has changed, it stops, and the next sync starts from the beginning. | `computer_sleeps_before_it_writes_a_key_file` |
| K11 | If there is no key file at all, the app asks the user, because it can be the wrong folder. | none |
| K12 | A device only accepts a key file that was made by someone who already had the vault's keys, also when it is opened with the phrase on a new device. A key file without that proof is treated like a damaged one (K7). A device that has the vault checks it before it asks for a password. | none, see issue 94 |

**Why K12:** the cloud provider can cheat. Everybody who has the public key of the phrase can lock a vault key of their own with it. A recovery would then use that key, and the provider could read everything that is added afterwards.

**How:** every key file has a proof over the whole file (a *MAC*, a checksum that only someone with a secret can make). The secret is inside every key file, so everyone who can open one can make the next. It can also be calculated from the phrase, but not from its public key, and it doesn't show the phrase. So a new device can check the proof with the phrase alone. With only the password, it finds the secret in the part that the password opens.

The public key is still needed. If the phrase's part were locked with that secret alone, someone with an old password could open the key files that come later.

### Lists and blobs

| | Rule | Situation |
|---|---|---|
| L1 | Blobs are uploaded before the list that has them. | `a_new_file` |
| L2 | A list leaves out files whose blob still waits, and all other files in that blob, also deleted ones. | `file_deleted_before_its_blob_is_sent` |
| L3 | Lists are only removed when one that can be seen has everything, never right after an upload. | `new_list_never_arrives` |
| L4 | For that, the device must have downloaded and opened the new list. Its name isn't enough, also if the device wrote it itself. | `new_list_arrives_damaged` |
| L5 | A device never removes a list that it can't open. It can belong to a key file that isn't there yet. Only the device that sent a damaged one removes it. | `list_is_visible_before_its_key_file` |
| L6 | Of equal lists, the one with the newest key stays, and if those are the same, the one with the smallest name. So two devices never remove each other's. | `two_devices_clean_up_equal_lists` |
| L7 | If no list with the newest key has everything that this device knows, it writes one. So a lost list repairs itself, and after a password change the old list is replaced, also if nothing else has changed. | `password_changed_after_the_last_list` |
| L8 | A blob is only removed when all files in it are deleted, and a list that can be seen and opened says so. | `one_of_two_packed_files_deleted` |
| L9 | A blob that is on any list counts as uploaded. This only saves work: without it, the simulation finds no mistakes either. | none |
| L10 | Each list says which format it has, and whether it holds everything or only changes. A device that finds a newer format stops and asks for an update. | none |
| L11 | What belongs to one device never goes into a list: its storage, logins and folders, also those of its backups, and what waits for upload. Of each backup, the list only has the name, which device updates it, and which vault key it got last. | none |

### Merging

| | Rule | Situation |
|---|---|---|
| M1 | Every field has a version: a counter, one higher than the highest that the device has seen, and the device's ID. The higher counter wins, then the higher ID. Never the clock. | `clock_is_wrong` |
| M2 | Each field is merged on its own. If a name is changed on one device and an email address on another, both stay. | `two_fields_of_one_contact_changed` |
| M3 | **Equal versions with different values** are possible after a vault folder was copied or a computer restored from a backup, because then two devices have the same ID and counter. The higher value wins, compared byte by byte. | `vault_folder_copied` |
| M4 | Deleting is a mark that is never taken back. It wins over every other change, before or after. | `file_deleted_and_renamed` |
| M5 | When a file is deleted, its key leaves the list and the database. Only the mark and the name of its blob stay. Merging with an older list must not bring the key back. | `file_deleted` |
| M6 | Deleting a folder marks the folder and everything in it that this device knows. A folder is shown as long as something in it isn't deleted, so a file that another device added isn't lost. | `file_added_to_a_deleted_folder` |
| M7 | Folders with the same name are shown as one. Of files with the same name, the one with the lower version of its name keeps it, and the others are shown as `a.txt (2)`. A folder keeps its name over a file. This is worked out for the window only, and never saved or sent. | `two_files_with_the_same_name` |
| M8 | A contact is identified by its public key. Removing it is a normal field, so it can be added again. | none |
| M9 | A revoked share keeps its row, with a mark that is never taken back, like M4. A share of a deleted file counts as revoked too. | `share_revoked` |

### Deleting in the cloud

| | Rule |
|---|---|
| D1 | Lists and key files are deleted for good, not moved to the cloud's trash. Otherwise an old password still opens them there. |
| D2 | Blobs go to the cloud's trash, as a safety net against mistakes in the app. |
| D3 | On Backblaze B2, a deleted file is only hidden, and stays forever. The app removes blobs for good that have been hidden for 30 days. |
| D4 | The app only deletes what is its own. It never empties the whole trash, as `rclone cleanup` does on Google Drive. |

For D3, B2 has a setting ([lifecycle rules](https://www.backblaze.com/docs/cloud-storage-lifecycle-rules)), but the app can't use it: a key that is limited to one bucket [isn't allowed to change it](https://www.backblaze.com/docs/cloud-storage-application-key-capabilities), and a change [replaces all rules](https://www.backblaze.com/apidocs/b2-update-bucket) that the user has. So the app does it itself, only in the vault's folder, and with the time of B2 instead of the computer's clock.

## What was tested

- **The simulation:** 18,720 random runs with two, three and four devices, without a mistake. Syncs overlap and stop at any step. Files show up late, never arrive or arrive damaged. Devices are lost, copied and restored, and the provider brings old files back. The checks run after every step. All 25 rules that can be broken on purpose are noticed when they are.
- **Real clouds** (Backblaze B2, Google Drive and OneDrive, with rclone 1.76.1): new files were listed at once, 5 of 5 times on each. Two uploads at the same moment were both there. Deleting for good works on all three. On B2, a file that was deleted the way the app does it now could still be read. For OneDrive the proof is weaker: its trash stayed empty, but nobody checked that a normal delete fills it.
- **Size:** a full list of 100,000 files takes 13 to 23 MB if it only holds the rows. A copy of the database, as it is sent now, takes 55 to 115 MB.

**Not tested:** a provider that cheats (K12), real encryption and speed, two devices on a real cloud, moving folders (the app can't do that; two moves at the same moment could make a loop, so it needs its own rule), and blobs that never arrive although rclone said so.

## What was not chosen

- **One shared list, merged better.** Two devices could still replace each other's list, and every check that exists because of that would stay.
- **One list for each device** (idea 86). It solves the same problem, but lists of lost devices stay forever, a new password has to reach the lists of devices that are off, and the cloud sees how many devices there are.
- **Small files with only the changes.** They passed the simulation too, and make syncs of large vaults faster. But each device must remember what it has sent and what arrived, and that is where the mistakes were. They can be added later (L10).
- **The same vault key after a password change.** Whoever has copied the old key file could read all future lists.

## Consequences

- "Pull & Sync", the questions about conflicts and the history from Decision-012 are no longer needed. A sync always takes over everything from the other devices.
- After a password change, the other devices ask for the new password, and don't sync until it is typed. If two passwords were changed at the same moment, they ask for both once, and one of them stays valid.
- **Same field changed on two devices:** one of the two changes is lost, without a message.
- **The trash only helps while the file is still on the list.** It protects against blobs that are deleted by mistake. A file that was deleted in the app can't be opened again, because its key is gone (M5). Idea 100 would give the user 30 days to undo it.
- The backup mode "Accumulating" goes away (issue 99). It keeps the contents of deleted files, but nobody can open them without their keys.
- S3-compatible storages and local folders have no trash, so there D2 deletes for good. If the user has turned on versions in an S3 bucket, old versions stay, and the app can't change that.
- **A copy that someone already has can't be taken back.** With the old password, an old key file and an old list, they can open the files from before the change, as long as the blobs are in the cloud. Only encrypting everything again would help (idea 96).
- Marks of deleted files stay forever, as in Decision-012.
- The logins and folders of backups stay on their device (L11). A new device says which backups the vault has, and which of them must be added again. After a password change, every device can name the backups that still open with the old password.
- **What someone with an old password can still fake**, if they can also write in the cloud folder. They have the secret of K12 and the old vault keys, so no check can tell them from a device of the user:
  - A key file with a vault key of their own. A recovery with the phrase accepts it, and they can then read what is added. A device that already has the vault asks for a password that the user has never chosen. It only accepts the file if somebody types the old password there, because it looks like two passwords that were changed at the same moment (K3).
  - A list that is encrypted with an old vault key. The devices merge it, so false contacts and deletions can get in. They can't read anything new that way, unless the user shares a file with a false contact.

  So after a password change, the window says that someone who knows the old password must also lose their access to the cloud folder.
- A provider can still show a new device an older state of the folder, with real files. A new device can't notice that, because it has nothing to compare it with.

**Known gaps.** No rule can prevent these without a lock. Both need the provider to put the folder back to an earlier day, and the next sync repairs them:

- If it happens while a device is removing old files, a new device misses files until another device syncs.
- If two devices then write a key file at the same moment, an old password works again until one of them syncs.

## Which part owns which data

| Data | Owner | Others |
|---|---|---|
| Vault keys, key files, passwords, phrase | `auth` | ask `auth` to encrypt and decrypt a list; never see the password |
| Lists, and merging every table | sync, in `storage` | change rows through one function that also raises the version |
| Blobs and what waits for upload | the pipeline, in `storage` | sync asks it which blobs still wait |
| Shares and contacts | `sharing`, as rows that sync merges like all others | |
| Storage, logins and folders of this device | the local database, never on a list | |
| The open vault: its keys, database, cloud connection and running work | one object that is made when the vault opens and is gone when it locks | the commands and all timers use it |
| Connections to a cloud | one function that makes them, for sync, backups, sharing and recovery | |

The last two don't exist yet, see below.

## Which areas to review next

1. **Now, without a review:** issue 51, because it can delete files, and then 62, 83 and 89, because they make the tests faster for everything that follows.
2. **The trial** (issue 91). It decides if the rest can be built like this.
3. **The open vault** (new, runs through areas 1, 3 and 5): review in depth, before issue 94 is built, because that changes who holds the keys. Nobody owns the open vault today, so locking does three different things, and issues 41, 58, 59, 66, 70 and 73 have that cause.
4. **Connecting a cloud:** review in depth, with one rclone that runs while the vault is open and gets the login in memory (issues 18, 57, 60 and 88).
5. **Sync, backups, keys and locking:** no further review. Build issues 93, 94 and 95 in that order. 93 and 99 don't have to wait for the reviews.
6. **Sharing and contacts:** decide after issue 94 if it needs a review, because its keys change (issues 55, 64 and 65).
7. **Commands and window:** no review of its own. Follow issue 61, after the open vault is decided.
8. **Files, packing and photos** and **tests, build and docs:** no review needed.

## Must be checked before version 1.0

Someone who knows encryption must check the key file, before anybody relies on it: K12, the way the phrase opens it, and what someone with an old password can do. The simulation says nothing about that, and neither do our own tests.

## Hard to change after version 1.0

The names and folders in the cloud, the key file, how the phrase opens it, the format of the lists, and that deleting always wins (M4).

## Result of the trial

Not done yet. Issue 91 says what it tests, and which result means that this design doesn't work.
