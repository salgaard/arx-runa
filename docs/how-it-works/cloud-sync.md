# What the Cloud Sees

The cloud is the most obvious place to ask: *what if someone gets in?* A compromised S3 bucket, a subpoena to your provider, a rogue employee with storage access — any of these might give an attacker read access to everything you've uploaded. This page explains what they would find.

## What is actually stored in the cloud

Your cloud storage holds a flat directory of encrypted blobs, a vault header file, and an encrypted manifest backup. Nothing else.

```
<remote>:<cloud_root>/
  vault-header.json               -- public parameters only, no key material
  manifest/
    manifest-backup.blob          -- encrypted SQLCipher export
    manifest-backup-<id>.blob     -- the same with new keys, only while you change your password or key file
  vault/
    <uuid>.blob                   -- your encrypted file chunks
```

Every encrypted chunk is named with a random UUID — 128 bits with no relation to the file it came from, the chunk's position in that file, or any other identifying information. There is no folder structure. There are no file names. There are no timestamps that reveal when a file was last modified. From the outside, the vault directory is an undifferentiated pile of identically sized blobs.

## What the cloud provider can observe

An observer with full read access to your cloud storage can see:

| What they see | What it reveals |
|---|---|
| Number of blobs in `vault/` | Approximate vault size in 4 MiB increments — not file count or individual file sizes |
| Each blob's size | Nothing — all blobs are padded to exactly the same size before encryption |
| Blob names | Nothing — each is a random UUID with no connection to file identity |
| Upload and download timing | When you are active; upload order is randomised, so which blobs belong to the same file cannot be inferred from timing alone |
| `vault-header.json` contents | Only public parameters needed to re-derive keys: the Argon2id salt, memory settings, and a BLAKE3 fingerprint of your USB key file — no key material, no decryptable content |
| `manifest/manifest-backup.blob` | That a manifest backup exists; the content is AEAD-encrypted and unreadable without your master key |
| `manifest/manifest-backup-<id>.blob` | That a change of the password or key file is being uploaded, or was interrupted; the content is encrypted in the same way, and the id is made from the public salt |
| File names, folder structure, file content | Nothing — all of this lives inside encrypted ciphertext |

The one thing the cloud does learn is a lower bound on how much data you have — blob count multiplied by 4 MiB. This is inherent to any cloud backup system and cannot be hidden without far more complex techniques.

## Staging is local and temporary

Before any chunk reaches the cloud, it passes through a local staging directory on your device. Chunks are encrypted and written to staging first, then uploaded by the sync layer, then deleted from staging when the sync is done. The staging directory is never exposed to the cloud and is cleared of orphaned blobs on startup. The cloud receives only finished, encrypted blobs.

## Rclone as the transport layer

Arx Runa does not implement its own cloud protocol. Instead it uses [rclone](https://rclone.org) — a mature, open-source tool that speaks to over 70 storage backends — as a sidecar process that handles the actual bytes-over-the-wire work. Arx Runa manages what gets uploaded and in what order; rclone handles authentication and transfer.

Each storage gets its own rclone: the storage of the vault, each backup, and the cloud of somebody who has shared a file with you. It starts when it is needed first, and runs in the background until you lock the vault or close the app. Arx Runa talks to it over a port that only this computer can reach, with a new random password each time. An upload may take as long as it needs, and Arx Runa only gives up when nothing has moved for five minutes. After many requests, a cloud can ask Arx Runa to wait, mostly OneDrive. Then the bottom of the window says until when, and it goes on by itself, slowly at first. If the internet is gone for a moment, for example after your computer has slept, Arx Runa tries again for about half a minute.

You choose the storage when you create a vault: a folder, Backblaze B2, OneDrive or Google Drive. The folder can be on your computer, on an external drive or on a network share. Google Drive also needs a [client ID of your own](../guides/google-drive.md), so your access never depends on anyone else's Google account. For every other provider, such as AWS S3, Wasabi or Cloudflare R2, choose "Custom (Rclone)" and paste a section of an rclone configuration. That gives access to all backends rclone supports.

Your cloud logins are stored in your vault's encrypted database, with the same protection as the list of your files. While the vault is open, rclone and Arx Runa have them only in memory. There is one exception: while you sign in to OneDrive or Google Drive, rclone keeps the new login in a temporary file. Arx Runa removes it as soon as you are signed in or cancel, or at its next start if it was closed in between.

## Multiple destinations

You can configure one primary destination and any number of backup destinations. Every sync first goes to the primary, and then copies what is new to the backups. It also compares each backup with the vault and copies files that are missing, for example after an interrupted sync. If something can't be copied, the backup shows a failure until it works. Files that you delete are also deleted from the backups, so a backup doesn't help against deleting a file by mistake. Because the blobs are already encrypted before they leave your device, copying them to a second cloud provider requires no re-encryption — the same XChaCha20-Poly1305 ciphertext lands verbatim on the backup. Losing your primary provider does not mean losing your data.

Each vault needs its own folder, because two vaults in the same folder would overwrite each other. Arx Runa checks this before it creates, syncs or backs up a vault, and before it changes the password, key file or recovery phrase. If the folder already holds another vault, it stops and changes nothing.

## The vault header in the cloud

One file in the cloud is intentionally readable before you authenticate: `vault-header.json`. It contains the Argon2id salt and parameters your device needs to re-derive your keys on a new machine, and the BLAKE3 fingerprint that identifies your USB key file. It contains no key material and no decryptable content. Anyone who downloads it learns only that Arx Runa is being used and which Argon2id parameters were chosen — the same information that would be visible on the login screen of any app.

Storing the header in the cloud is what makes new-device recovery possible without any server on Arx Runa's side. See [Recovery: If You Lose Your Key](recovery.md) for the full flow.

If the upload fails while you change your password or key file, the change still counts on this computer, and the app asks you to sync to update the cloud. Until then, the copy in the cloud opens with either the old or the new password or key file, depending on how far the upload came. So if you lose this computer before the sync, try both.

That works because the header and the list of files must fit each other, and only one file can be replaced at a time. Arx Runa first uploads the new list under a name of its own, `manifest-backup-<id>.blob`. Then it replaces the header, then the usual list, and last it removes the extra file. A device that fetches the vault uses the extra file if the usual list doesn't fit the header. Backups get a new password or key file in the same order, with the next sync.

A new password or key file also replaces the list of files in the cloud. So if another device has synced files that this one doesn't have yet, Arx Runa refuses the change until you have synced.

If you use the vault on several devices, the others still have the old password or key file after a change. They can't read what is in the cloud any more, so Arx Runa stops them before they overwrite it. It sees this from the salt in the vault header, which is new after every change. Each vault remembers the salts it had earlier, and if the cloud has one that it never had, nothing there is changed. You then choose which copy to keep:

- **You changed it on another device:** sync that device, so that the cloud has everything. Then save the files you have added on this one lately, delete the vault from this computer, and fetch it again with the new password or key file.
- **This computer has the newest vault:** delete `vault-header.json` in the storage folder, and sync again. The vault on this computer then replaces the one in the cloud. This can be needed after a change with version 0.1.10 or older, because those didn't save the old salt.

If the other device was interrupted before it had sent everything, files that you added there can still be missing in the cloud. Arx Runa then asks you to sync that device first, and not to delete the vault from this computer. If you no longer have that device, first try to fetch the vault on another computer with the new password or key file, because the copy in the cloud can have files that this computer doesn't. Only if that fails, keep the vault here as described above. It can fail because version 0.1.10 and older can leave a copy that nobody can open. Those versions also can't fetch a vault while a change is unfinished.

The device with the new password or key file is careful too. It may replace a copy with the old one, but only the copy that it saw there last. Each vault remembers a checksum of that copy. If it's another one, a device with the old password has probably synced since: maybe it added files before the change reached the cloud, or you chose to keep its copy. It can also happen after a recovery from a backup, because the cloud can have newer files than the backup. Arx Runa then changes nothing, and you choose:

- **Keep the new password or key file:** save the files you have added on the other device lately, delete `vault-header.json` in the storage folder, and sync this computer again. Then fetch the vault again on the other device.
- **Keep the old one:** save the files you have added on this computer lately, delete the vault from it, and fetch it again.

A backup is often an older copy, so there Arx Runa only looks at the salt. A backup with a salt that the vault never had isn't changed. If you are sure that it is an old copy, delete `vault-header.json` in its folder and sync again. The files in it don't have to be copied again.

Every device needs a version of Arx Runa with this check: 0.1.10 and older versions overwrite the cloud.

## What is left after you delete something

Most providers don't delete a file right away. Arx Runa uses that where it helps you, and avoids it where it would help someone else:

- **The contents of deleted files go to the provider's trash.** That is only a safety net against a mistake in the app. You can't use it to get a deleted file back, because its key is gone from the list of files.
- **A list of files that is no longer needed is deleted for good.** It could otherwise still be opened with the password that you had then.

| Storage | Contents of deleted files | Replaced headers and lists of files |
|---|---|---|
| Backblaze B2 | removed by Arx Runa after 30 days | removed by Arx Runa as soon as the new ones are there |
| Google Drive | 30 days in the trash | kept by Google for 30 days or 100 versions |
| OneDrive | 30 days in the trash (93 for work or school) | the last 25 versions are kept by Microsoft (private accounts) |
| S3-compatible storage, folders and drives | gone at once | gone at once |
| Drime, Jottacloud, MEGA, PikPak, Quatrix, SugarSync and Yandex Disk | in the trash, for as long as the provider keeps them there | deleted for good, but the provider can keep older versions |
| Other providers | up to the provider | up to the provider. Some have a trash that rclone can't avoid, such as Box, Dropbox and pCloud |

B2 never removes anything by itself, so Arx Runa does it at the end of a sync. If that is interrupted, the next sync goes on. After an update from a version that didn't do this yet, there can be thousands of old lists. A sync spends at most 30 seconds on them, so a long history can take a few syncs. If you change your password because somebody knows it, sync a few times afterwards. It needs an application key that may delete files, which a key with "Read and Write" access may. It only touches files that it has made itself, in the vault's own folder.

Two things to know:

- **An S3 bucket that keeps versions** keeps everything, also old lists of files. Arx Runa can't change that. Turn versions off, or set a rule in the bucket that removes old ones. This also goes for Backblaze B2 if you have connected it through its S3 address, because it keeps versions there by default. Choose "Backblaze B2" instead.
- **On Google Drive and OneDrive, an old password can still open old versions** for as long as the table says. If somebody knows your password and can read your cloud folder, follow issue 94 in [Known Issues](../known-issues.md).

## Two devices at the same time

There is one list of files in the cloud, and no lock that works with every provider. So Arx Runa checks that a sync doesn't replace the list of another device. Every sync gets a random ID, and the list has the IDs of all syncs that it includes. If the list in the cloud has an ID that this device doesn't know, another device has synced. Arx Runa then asks you to pull the changes first.

It checks this before it uploads your files, and again when they are uploaded, because that can take hours. When you pull, the list from the cloud replaces the one on this computer, and the files that only this computer has are added to it. If two files have the same name, yours is renamed to "(conflicted copy)". A file that you deleted on another device stays deleted, because the list also has the random IDs of everything that was deleted from it. Some other changes are lost in a pull, see issue 5 in [Known Issues](../known-issues.md).

If two devices send their lists within the same few seconds, one list can still replace the other. No files are lost. But the files of one device are missing on the others until that device syncs again and you accept the pull.

Update Arx Runa on all your devices at the same time. Version 0.1.10 and older can't open a list that a newer version has synced, and replace it without asking.

## When an upload doesn't arrive

A provider can accept a file without an error, and still nobody can see it. On Google Drive, that can happen if the vault's folder is put in the trash during a sync. So Arx Runa looks for everything that it has sent, and reads the list of files and the vault header back. Your new files stay on this computer until all of that is in the cloud. If something is missing, the sync isn't done, and the app says so. The next sync only sends what isn't there yet.

## When the vault's folder is gone

You can delete, move or rename the vault's folder in the cloud by mistake, or its drive isn't connected. Arx Runa notices that nothing of the vault is there any more, and changes nothing. Until the folder is back, every sync stops with a message, and what you haven't synced stays on this computer. You can't share files or change the password until then either.

- **The folder is in the trash:** if there is a new folder with the same name, delete that one first. Then restore the old one and sync again. Google Drive could otherwise have both, and Arx Runa would use the new one. The table above says how long a provider keeps deleted files.
- **The files are gone for good:** Arx Runa doesn't keep synced files on this computer, so only a backup still has them. Make it the primary storage on the Destinations page. Without a backup, add another storage there and make that one the primary: the vault then goes on with the files that weren't synced yet, and the others can't be opened any more.

Single files that somebody deletes in the folder aren't noticed until you open them. You can restore them from the trash in the same way.

## Sync sequence

The diagram below shows a complete push and pull cycle, including conflict detection. All blob uploads are randomised in order and parallelised; the manifest backup is uploaded last, after the cloud has shown all chunks. If the cloud still has an old password or key file, the first two steps described above come before the chunks.

```mermaid
sequenceDiagram
    participant User
    participant Sync as Sync Module
    participant Meta as MetadataStore (SQLCipher)
    participant Stage as Staging Directory
    participant RT as RcloneTransport (sidecar)
    participant Cloud as Cloud Remote

    note over User,Cloud: Push Flow (upload local changes)
    User->>Sync: push()
    Sync->>Meta: get_meta("snapshot_counter") #45;#62; local_counter
    Sync->>RT: download_blob("vault-header.json", temp)
    RT->>Cloud: read vault-header.json
    Cloud-->>RT: vault-header.json
    RT-->>Sync: temp file
    break another vault, or keys that this vault never had
        Sync-->>User: STOPPED - nothing is changed in the cloud
    end
    Sync->>RT: download_blob("manifest/manifest-backup.blob", temp)
    RT->>Cloud: read manifest/manifest-backup.blob
    Cloud-->>RT: manifest-backup.blob
    RT-->>Sync: temp file
    Sync->>Sync: decrypt manifest backup #45;#62; cloud_counter
    break the list in the cloud has a sync ID that is not known here
        Sync-->>User: CONFLICT - pull first
    end
    break old keys, and not the copy that this device saw last
        Sync-->>User: STOPPED - nothing is changed in the cloud
    end

    Sync->>Meta: get all staged blob_names
    Sync->>Sync: Fisher-Yates shuffle(blob_list)
    
    Sync->>RT: look_up(all blobs), so that those of a stopped sync aren't sent again
    RT-->>Sync: names and sizes
    note over Sync,Cloud: 4 uploads at a time

    par Upload blob 1
        Sync->>RT: upload_blob(staging/uuid1.blob)
        RT->>Cloud: upload vault/uuid1.blob
        Cloud-->>RT: ok
        RT-->>Sync: ok
    and Upload blob 2 to 4
        Sync->>RT: upload_blob(staging/uuid2.blob)
        RT->>Cloud: upload vault/uuid2.blob
        Cloud-->>RT: ok
        RT-->>Sync: ok
    end
    note over Sync: Repeat until all blobs are uploaded
    Sync->>RT: look_up(all blobs)
    RT->>Cloud: look for each blob, or list the folder
    Cloud-->>RT: names and sizes
    RT-->>Sync: names and sizes
    break a blob is missing or has another size
        Sync-->>User: STOPPED - all blobs are still on this computer
    end
    Sync->>RT: check the header and the manifest backup again
    break nothing of the vault is left, or another device has synced or changed the keys
        Sync-->>User: CONFLICT or STOPPED - the list in the cloud isn't replaced
    end
    Sync->>Meta: increment_snapshot_counter() #45;#62; new_counter, new sync ID
    Sync->>Meta: set_meta("last_synced_at", now)
    Sync->>Sync: VACUUM INTO temp#59; encrypt with manifest_key
    Sync->>RT: upload_blob(temp, manifest/manifest-backup.blob)
    RT->>Cloud: upload manifest/manifest-backup.blob
    Cloud-->>RT: ok
    Sync->>RT: read the manifest backup back and compare it
    Sync->>RT: upload_blob(vault-header.json, vault-header.json)
    RT->>Cloud: upload vault-header.json
    Cloud-->>RT: ok
    Sync->>RT: read the header back and compare it
    Sync->>Stage: delete the blobs that were sent
    Sync-->>User: push complete (new_counter blobs synced)

    note over User,Cloud: Pull Flow (new-device recovery)
    User->>Sync: pull()
    Sync->>RT: download_blob("vault-header.json", temp)
    RT->>Cloud: read vault-header.json
    Cloud-->>RT: vault-header.json
    RT-->>Sync: temp file
    Sync->>Sync: parse VaultHeader #45;#62; salt, params, key_file_blake3
    Sync-->>User: prompt: password + USB key file
    User->>Sync: password + key_file_path
    Sync->>Sync: Argon2id(password || key_file, salt) #45;#62; master_key
    Sync->>Sync: HKDF #45;#62; key_encryption_key, sqlcipher_key, manifest_key
    Sync->>Sync: zeroize(master_key)
    Sync->>RT: download_blob("manifest/manifest-backup.blob", temp)
    RT->>Cloud: read manifest/manifest-backup.blob
    Cloud-->>RT: manifest-backup.blob
    RT-->>Sync: temp file
    Sync->>Sync: decrypt manifest backup with manifest_key
    Sync->>Meta: import SQLCipher DB (keyed with sqlcipher_key)
    Sync-->>User: the vault is open, without the blobs

    note over User,Cloud: Later, when a file is opened
    User->>Sync: open a file
    Sync->>Meta: get the chunk rows of the file #45;#62; (blob_name, blake3_checksum)
    Sync->>RT: download_blob(vault/uuid1.blob)
    RT->>Cloud: read vault/uuid1.blob
    Cloud-->>RT: uuid1.blob
    RT-->>Sync: staging/uuid1.blob
    Sync->>Sync: Verify BLAKE3 (delete and stop on mismatch)
```
