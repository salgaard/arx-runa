# Decision-013: No file in the cloud is overwritten

**Date**: 2026-12-27  
**Status**: Accepted. It passed a trial on real clouds on 29 December 2026, see [the result](#result-of-the-trial)

## Context

A review of the whole app looked at every problem that was found since December 20, and at what they have in common. Most come from two causes:

- **All devices share one list of files, and each sync replaces all of it.** No lock works with every provider, so a device can replace the list of another one. [Decision-012](012-the-list-of-files-has-a-history.md) made that repairable, but not impossible, and every fix added a check.
- **The password makes the keys that encrypt everything.** So a new password has to encrypt the list and all file keys again, on every device and in every storage. It can be interrupted in many places, and other devices are locked out.

## Decision

**Lists.** Every sync reads all lists in the cloud and merges them into its own database, row by row. If none of them has everything, it writes one that does, under a new random name. Once that one can be seen and opened, the others are removed. So nothing that a device has written can be lost because another one writes too, and no device has to remember what it has sent.

**Keys.** The vault has its own random key, and each password change makes a new one. A *keyring* is a small file in the cloud that holds all vault keys so far. It is locked with the password, and a second time with the recovery phrase. It replaces `vault-header.json`.

So each step opens the next one: the password (or the phrase) opens the keyring, a vault key opens the list, and the list has the key of each file. A new password only needs a new keyring and a new list. The files stay as they are.

**Lists and keyrings follow the same rule:** read all, write one that has everything, remove the others. This is built once and used for both. The difference is that only a keyring can make a device wait (K1 and K8).

**Order of a sync:** keyrings, then read and merge all lists, then upload blobs, then write a list if needed. Once that list can be seen, remove the other lists, and then the blobs that nobody needs any more. The backups come after that (F2).

A *blob* is an encrypted piece of a file, or several small files packed together. Blobs never change, so they need none of this.

## What the keyring holds

| Part | Content | Where it is today |
|---|---|---|
| Readable without the password | Format number, vault ID, and whether the vault needs a key file on a USB drive | `vault-header.json` |
| | Salt and settings of Argon2id, which make guessing slow, for the password and for the phrase | `vault-header.json` |
| | Which vault keys are inside, and which one is current. Not the keys themselves (K2) | new |
| | A checksum, to notice a damaged file (K7) | new |
| Locked with the password, and the key file on the USB drive if there is one | All vault keys, and which one is current | new. Today the password makes the main key itself |
| Locked with the phrase, if there is one | The same | the recovery slot in `vault-header.json`, with only the main key |
| Proofs over the whole file (K12) | One for each vault key inside, made with that key | new |

**Not in the keyring:** the name of the vault and the fingerprint of the key file on the USB drive. They stay on the device, as now, next to a copy of the keyring, because the app needs them before the vault is open and without a connection. File names, file keys, contacts and the private key for sharing are on the list. Logins are only in the database of the device.

The *key file* is only the file on the USB drive.

## The rules

Most rules were found or confirmed by a simulation, `src-tauri/tests/sync-simulation/sync_simulation.py`. The last column is the situation there in which the rule matters. Where it says "none", the simulation doesn't cover the rule. **Each rule needs its own test in the real code, with the same situation if there is one**, because random runs find some mistakes only once in hundreds of runs, or never.

### Keys

| | Rule | Situation |
|---|---|---|
| K1 | If a keyring is there whose password hasn't been typed on this device, the device doesn't sync until it is. It uploads nothing and removes nothing. The window says that it waits, and why. | `new_password_not_typed_yet` |
| K2 | The app never asks for a password that was replaced. A keyring is replaced if another one has all its keys and a newer current key, and proves that it has the current key of the replaced one (K12). Which keys a file says it has can be seen without the password; the keys themselves can't. A device that can't check that proof yet asks for the new password once, and tries it on every keyring that it can't open. | `two_passwords_one_after_the_other` |
| K3 | A new keyring holds all older keys. Keyrings are only removed if one that is there has all keys of all the others, and is at least as new. If none has (two passwords were changed at the same moment), the device where both were typed writes one with all keys, locked with the password of the newest, and without a part for the phrase (K13). It makes no new vault key for that, otherwise the devices never finish. | `two_passwords_at_the_same_moment` |
| K4 | "Newest" is the highest counter, then the highest device ID, then the highest key number, never the clock. The key number is random. Otherwise two copied computers, which have the same ID and counter, could give two different keys the same name, and one of the keys would be lost. So of two passwords that were changed at the same moment, all devices keep the same one. Of equal keyrings, the one with the smallest name stays. | `two_passwords_at_the_same_moment` |
| K5 | A device remembers one keyring: the newest that it knows, from the moment it is made. If it got lost, it is sent again. | `new_keyring_never_arrives` |
| K6 | A key is only used for lists once its keyring can be seen, and a device never goes back to an older key. | `new_keyring_never_arrives_but_the_list_does` |
| K7 | A keyring only counts if it was downloaded and opened. A damaged one is ignored, and removed by the device that sent it. It has a checksum, so the app doesn't ask for a password that can't work. | `new_keyring_arrives_damaged` |
| K8 | If a device's keyring is missing, it waits before it sends it again: longer than a new file can take to show up (one hour, until issue 94 decides: the trial suggests 10 minutes). It doesn't sync meanwhile, and the window says why. Otherwise it can bring an old password back, because a newer keyring may be there that it can't see yet. | `new_keyring_shows_up_late` |
| K9 | But it does send it again. Otherwise the old password works again after the provider puts the folder back to an earlier day. | `provider_puts_the_old_keyring_back` |
| K10 | It looks again right before it writes a keyring. If anything has changed, it stops, and the next sync starts from the beginning. | `computer_sleeps_before_it_writes_a_keyring` |
| K11 | If there is no keyring at all, a device that has seen one in this folder waits first, as in K8. After that, the app asks the user, because it can be the wrong folder. | none |
| K12 | A device only uses a keyring that was made by someone who already had the vault's keys. Every keyring has the first key of the vault, and for each key that it says it has, a proof over the whole file, made with that key. A device that has the vault checks the proofs of all keys that it knows before it asks for a password. If one is missing or wrong, it ignores the keyring, like a damaged one (K7). After opening a keyring, every device checks all its proofs, and with the new keys also those of the other keyrings again. If the readable part and the locked part say different things, the keyring is refused. | none, see issue 94 |
| K13 | The part for the phrase can only be made with the phrase. So a password change asks for the 24 words. Without them, the old phrase stops working. The window says so, and offers a new phrase right away. Adding or replacing a phrase makes a new vault key, like a password change. Otherwise there would be two equal keyrings with different phrases, and K4 would keep either one. For the same reason, a keyring that joins two password changes (K3) never has this part, and the window offers a new phrase then too. | none, see issue 94 |

**Why K12:** the cloud provider can cheat, and put a keyring of its own in the folder. It can't make one that opens with the password or the phrase, because it knows neither. The proofs (each one a *MAC*, a checksum that only someone with a key can make) also keep such a file from stopping a device that already has the vault. All keyrings have the first key of the vault (K3), so every device can check at least that proof.

The proofs with the newer keys are against someone with an old password, who has the first key too. With only that one, their keyring could say that it replaces the real one. Then no device would ask for the real password any more, and once somebody typed the old one, the real keyring would be removed.

### Lists and blobs

| | Rule | Situation |
|---|---|---|
| L1 | Blobs are uploaded before the list that has them. | `a_new_file` |
| L2 | A list leaves out files whose blob still waits, and all other files in that blob, also deleted ones. | `file_deleted_before_its_blob_is_sent` |
| L3 | Lists are only removed when one that can be seen has everything, never right after an upload. | `new_list_never_arrives` |
| L4 | For that, the device must have downloaded and opened the new list. Its name isn't enough, also if the device wrote it itself. | `new_list_arrives_damaged` |
| L5 | A device never removes a list that it can't open. It can belong to a keyring that isn't there yet. Only the device that sent a damaged one removes it. | `list_is_visible_before_its_keyring` |
| L6 | Of equal lists, the one with the newest key stays, and if those are the same, the one with the smallest name. So two devices never remove each other's. | `two_devices_clean_up_equal_lists` |
| L7 | If no list with the newest key has everything that this device knows, it writes one. So a lost list repairs itself, and after a password change the old list is replaced, also if nothing else has changed. | `password_changed_after_the_last_list` |
| L8 | A blob is only removed when all files in it are deleted, and a list that can be seen and opened says so. | `one_of_two_packed_files_deleted` |
| L9 | A blob that is on any list in a folder counts as uploaded to that folder. This only saves work: without it, the simulation finds no mistakes either. | none |
| L10 | Each list and each keyring says which format it has. A list also says whether it holds everything or only changes. A device that finds a newer format stops and asks for an update. | none |
| L11 | What belongs to one device never goes into a list: its storage, logins and folders, also those of its backups, and what waits for upload. Of each backup, the list only has the name, which device updates it, and which vault key it got last. | none |
| L12 | The copy of a blob on this device is only removed once the blob can be seen in the vault's storage, with the right size. Until then, it still waits (L2). If it doesn't show up within the waiting time of K8, it is sent again. | none |

### Merging

| | Rule | Situation |
|---|---|---|
| M1 | Every field has a version: a counter, one higher than the highest that the device has seen, and the device's ID. The higher counter wins, then the higher ID. Never the clock. | `clock_is_wrong` |
| M2 | Each field is merged on its own. If a name is changed on one device and an email address on another, both stay. | `two_fields_of_one_contact_changed` |
| M3 | **Equal versions with different values** are possible after a vault folder was copied or a computer restored from a backup, because then two devices have the same ID and counter. The higher value wins, compared byte by byte. | `vault_folder_copied` |
| M4 | Deleting is a mark that is never taken back. It wins over every other change, before or after. | `file_deleted_and_renamed` |
| M5 | When a file is deleted, its key leaves the list and the database. Only the mark and the name of its blob stay. Files that are packed together share the key of their blob, so that key only goes when all of them are deleted, also if that happened on different devices. Merging with an older list must not bring a key back. | `file_deleted` |
| M6 | Deleting a folder marks the folder and everything in it that this device knows. A folder is shown as long as something in it isn't deleted, so a file that another device added isn't lost. | `file_added_to_a_deleted_folder` |
| M7 | Folders with the same name are shown as one. Of files with the same name, the one with the lower version of its name keeps it, and the others are shown as `a.txt (2)`. A folder keeps its name over a file. This is worked out for the window only, and never saved or sent. | `two_files_with_the_same_name` |
| M8 | A contact is identified by its public key. Removing it is a normal field, so it can be added again. | none |
| M9 | A revoked share keeps its row, with a mark that is never taken back, like M4. A share of a deleted file counts as revoked too. | `share_revoked` |

### Deleting in the cloud

| | Rule |
|---|---|
| D1 | Lists and keyrings are deleted for good, not moved to the cloud's trash. Otherwise an old password still opens them there. |
| D2 | Blobs go to the cloud's trash, as a safety net against mistakes in the app. |
| D3 | On Backblaze B2, a deleted file is only hidden, and stays forever. The app removes blobs for good that have been hidden for 30 days. |
| D4 | The app only deletes what is its own. It never empties the whole trash, as `rclone cleanup` does on Google Drive. |

For D3, B2 has a setting ([lifecycle rules](https://www.backblaze.com/docs/cloud-storage-lifecycle-rules)), but the app can't use it: a key that is limited to one bucket [isn't allowed to change it](https://www.backblaze.com/docs/cloud-storage-application-key-capabilities), and a change [replaces all rules](https://www.backblaze.com/apidocs/b2-update-bucket) that the user has. So the app does it itself, only in the vault's folder, and with the time of B2 instead of the computer's clock.

### The vault's storage and the backups

Each of them is a folder with its own keyring, lists and blobs, and all rules above apply to each one. The simulation only has one folder.

| | Rule |
|---|---|
| F1 | A device keeps apart what it knows about each folder: which blobs are there, which keyring it has seen there, and since when that one is missing. So the list in a backup leaves out a file whose blob isn't in that backup yet (L2), also if the vault's storage has it. |
| F2 | A sync starts with the vault's storage. If the device must wait there (K1 and K8), it doesn't update its backups either. In a backup, it doesn't wait as in K8, because no other device writes there (L11): it sends a new keyring at once. |
| F3 | A device remembers for each folder if it has been filled. It fills a new, empty backup. If a backup that was filled is empty, it writes nothing and asks the user, because the drive may not be connected (issue 72). |

## What was tested

- **The simulation:** 18,720 random runs with two, three and four devices, without a mistake. Syncs overlap and stop at any step. Files show up late, never arrive or arrive damaged. Devices are lost, copied and restored, and the provider brings old files back. The checks run after every step. All 25 rules that can be broken on purpose are noticed when they are.
- **A changed copy of the simulation**, which isn't in the repo, for rules that were added after a review:
  - Someone with an old password makes a keyring that says it has all keys. With a proof by the first key alone, all devices stopped. With one for each key (K12), they ignored it. 2,874 random runs with that rule, but without a faked keyring, had no mistake.
  - Packed files share one key. If it goes with the first deleted file, 1,621 of 2,092 runs failed. With M5, none of 2,084.
  - 3% of the blobs never arrive. If the copy on the device is removed at once, 764 of 2,483 runs failed. With L12, none of 2,517.
- **Real clouds** (Backblaze B2, Google Drive and OneDrive, with rclone 1.76.1): new files were listed at once, 5 of 5 times on each. Two uploads at the same moment were both there. Deleting for good works on all three. On B2, a file that was deleted the way the app does it now could still be read. For OneDrive the proof is weaker: its trash stayed empty, but nobody checked that a normal delete fills it.
- **Size:** a full list of 100,000 files takes 13 to 23 MB if it only holds the rows. A copy of the database, as it is sent now, takes 55 to 115 MB.

**Not tested:** a provider that cheats, the part for the phrase (K13), backups (F1 to F3), real encryption and speed, two devices on a real cloud, and moving folders (the app can't do that; two moves at the same moment could make a loop, so it needs its own rule).

## What was not chosen

- **A public key for the phrase.** Then a password change wouldn't need the 24 words. But everybody can lock something with a public key, so a provider could make a keyring that opens with the real phrase, and read everything that is added after a recovery. That would need a proof that is harder to get right, and a mistake in it would never show.
- **One shared list, merged better.** Two devices could still replace each other's list, and every check that exists because of that would stay.
- **One list for each device** (idea 86). It solves the same problem, but lists of lost devices stay forever, a new password has to reach the lists of devices that are off, and the cloud sees how many devices there are.
- **Small files with only the changes.** They passed the simulation too, and make syncs of large vaults faster. But each device must remember what it has sent and what arrived, and that is where the mistakes were. They can be added later (L10).
- **The same vault key after a password change.** Whoever has copied the old keyring could read all future lists.

## Consequences

- "Pull & Sync", the questions about conflicts and the history from Decision-012 are no longer needed. A sync always takes over everything from the other devices.
- After a password change, the other devices ask for the new password, and don't sync until it is typed. If two passwords were changed at the same moment, they ask for both once, and one of them stays valid.
- **Same field changed on two devices:** one of the two changes is lost, without a message.
- **The trash only helps while the file is still on the list.** It protects against blobs that are deleted by mistake. A file that was deleted in the app can't be opened again, because its key is gone (M5). That is on purpose: deleted means deleted (idea 100 was not chosen).
- **A deleted small file** can still be opened by someone who has the list, if it was packed together with others, until all files in its blob are deleted (M5).
- The backup mode "Accumulating" goes away (issue 99). It keeps the contents of deleted files, but nobody can open them without their keys.
- S3-compatible storages and local folders have no trash, so there D2 deletes for good. If the user has turned on versions in an S3 bucket, old versions stay, and the app can't change that.
- **A copy that someone already has can't be taken back.** With the old password, an old keyring and an old list, they can open the files from before the change, as long as the blobs are in the cloud. Only encrypting everything again would help (idea 96).
- Marks of deleted files stay forever, as in Decision-012.
- The logins and folders of backups stay on their device (L11). A new device says which backups the vault has, and which of them must be added again. After a password change, every device can name the backups that still open with the old password.
- After a password change without the 24 words, the password is the only way in until the user makes a new phrase (K13). It is like that today too. After two password changes at the same moment, it is always like that.
- The cloud can see how often the password or the phrase was changed.
- **What someone with an old password can still fake**, if they can also write in the cloud folder. They have the old vault keys, so no check can tell them from a device of the user:
  - A keyring that is locked with the old password and only says that it has the old keys and a new one. It looks like two passwords that were changed at the same moment (K3), so all devices stop syncing and ask for a password that the user has never chosen. If somebody types the old password there, the attacker's key can become the newest, and then they can read everything that is added from then on. Issue 94 must decide what the window offers. A recovery with the phrase can't be faked.
  - A list that is encrypted with an old vault key. The devices merge it, so false contacts and deletions can get in. They can't read anything new that way, unless the user shares a file with a false contact.

  So after a password change, the window says that someone who knows the old password must also lose their access to the cloud folder.
- A provider can still show a new device an older state of the folder, with real files. A new device can't notice that, because it has nothing to compare it with.

**Known gaps.** No rule can prevent these without a lock. Both need the provider to put the folder back to an earlier day, and the next sync repairs them:

- If it happens while a device is removing old files, a new device misses files until another device syncs.
- If two devices then write a keyring at the same moment, an old password works again until one of them syncs.

## Which part owns which data

| Data | Owner | Others |
|---|---|---|
| Vault keys, keyrings, passwords, phrase | `auth` | ask `auth` to encrypt and decrypt a list; never see the password |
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

## How the keyring is checked

Nobody outside the project checks it (decided on 27 December 2026), so we do it ourselves:

1. **Before it is built** (issue 94): write down the exact format, with a reason for each part, and only use methods that the app already uses. List every attack that we can think of, by the cloud provider, by someone with an old password and by someone with the computer, and the rule that stops it.
2. **When it is built:** one test for each attack on that list. Also tests with fixed input and output, where the output was calculated by a second program that doesn't use our code.
3. **After that:** a new session without any background gets only the format and the code, and tries to break it.

This finds mistakes in the code well, and mistakes in the thinking less surely. So the docs for users say that nobody outside the project has checked the app.

## Hard to change after version 1.0

The names and folders in the cloud, the keyring, how the phrase opens it, the format of the lists, and that deleting always wins (M4).

## Result of the trial

**Done on 29 December 2026. The design works on Google Drive, OneDrive and Backblaze B2**, with rclone 1.76.1. For large vaults, a device should remember which lists it has opened, see "Speed".

**How it was tested:** with the rules and checks of the simulation, unchanged, but in real cloud folders. Two devices synced at the same time, each with its own rclone, which was stopped at random moments. A third one read the folder the whole time, as a new device would, and the checks ran on what it found. Rule L12 was added, because the simulation doesn't have it. The waiting time of K8 was one minute. Rules that were broken on purpose were noticed here too.

| | Google Drive | OneDrive | Backblaze B2 |
|---|---|---|---|
| Vaults, and syncs in them | 9 and 765 | 7 and 711 | 5 and 1,580 |
| Stopped at a random moment | 175 times | 81 times | 395 times |
| Password changes | 63 | 28 | 39 |
| Vaults that failed a check | 0 | 1, see below | 0 |
| New files that were in the first listing | 304 of 304 | 304 of 304 | 304 of 304 |
| Files that were listed once and missing later | 0 | 0 | 0 |
| Files that were deleted for good and could still be read | 0 of 576 | 0 of 413 | 0 of 723 |

Of the files in the last row, 304 on each cloud were small test files, and a second device asked for them by name. The others were the lists and keyrings of the syncs. They were looked for by their ID on Google Drive and OneDrive, and among the old versions on B2. A file in the normal trash is found by its ID.

**The vault that failed** wasn't finished when the time ran out. Twelve devices used the same account without a break, and then all requests to OneDrive hung for minutes. The log of the next run showed the reason: OneDrive answers "Too many requests" and asks for a pause of about two minutes. The two vaults in that run got enough time, and passed. In a copy of the situation in a local folder, all four vaults failed in the same way with too little time, and none with enough.

**What real clouds do that the simulation doesn't:**

- **OneDrive shows a file while it is still being uploaded, and it is empty until then.** An interrupted upload can leave it like that. So a device often sees a damaged list or keyring, and must ignore it (K7, L4) instead of reporting an error. Google Drive and B2 only show complete files.
- **A listed file can be gone before it is downloaded**, because another device has removed it. This happened 295 times. If it is a list, the device goes on without it. If it is a keyring, the sync starts again.
- **A new device can find a list that it can't open**, if the password is changed while it reads the folder. It then starts again with the keyrings.
- **OneDrive limits how much is asked in a few minutes** (issue 128). A sync then takes minutes longer, but nothing is lost.

**The waiting time of K8:** no new file took longer than the first listing, which was done at most 2.1 seconds after the upload. All devices were in the same place, and others may see a file later. So the time should be much longer than that. 10 minutes is a suggestion, and issue 94 decides.

### Speed

A vault with 100,000 files of three blobs in 1,000 folders, with the app's own encryption and SQLCipher, at 20 Mbit/s, and with a new rclone for each step, as the app does it now. One file was renamed.

| Seconds for one sync | Google Drive | OneDrive | Backblaze B2 |
|---|---|---|---|
| The device with the change: gets the old list, sends the new one, gets it back to check it, and removes the old one | 58 | 59 | 41 |
| The same, but it doesn't get the old list again, because it has opened it before | 43 | 43 | 30 |
| The other device: gets the new list and merges it | 24 | 23 | 17 |

- **The limit was one minute, so the first row is too close to it.** With a simpler format, the list had 33 MB instead of 26 MB, and the same sync took 66 seconds on OneDrive. So a device should remember the names of the lists that it has opened, with a checksum of what was in them. No device changes a list, and a new one still has to be downloaded and opened first (L4). If a device forgets what it has opened, it only downloads the list again. The weak point: if the provider damages a list later, the device doesn't notice it until the next change. So it also compares the size in the listing, and downloads the list again from time to time. Then the small files with only the changes aren't needed from the start (chosen on 29 December 2026).
- **Memory:** 83 MB for the sync and 101 MB for rclone, of the 500 MB that were allowed. The app's window isn't counted.
- **The list has 26 MB**, if the file keys in it aren't encrypted a second time. More than half of it is the names and checksums of the blobs. The database has 121 MB.
- **A new device** needs 36 seconds on OneDrive to get the list (of 33 MB) and store it.
- **Starting rclone and connecting** takes about 1 second for each step on B2, and 1.5 to 4 seconds on the others. Together that is more than 20 of the 59 seconds, so one rclone that keeps running (issue 120) would help more than a smaller list.
- Two devices that change something at the same moment need longer, because each one also gets the list of the other. That wasn't measured.

### Not tested

Devices in different places, a folder with 300,000 blobs (one sync must never list them all, only look them up by name), a provider that cheats, the part for the phrase (K13), and backups (F1 to F3). The app's own code doesn't exist yet: each rule still needs its test there.
