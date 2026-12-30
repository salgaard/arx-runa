# Changelog

What you notice in each version of Arx Runa, newest first. Versions before 0.1.9 aren't described here. What is still wrong is in [Known Issues](https://salgaard.github.io/arx-runa/known-issues.html).

## Unreleased

## 0.2.0 (30 December 2026)

**When you update**

- Update Arx Runa on all your devices at the same time. Version 0.1.10 and older can't read the list of files that a newer version has synced, and replace it without asking.
- If you use Google Drive, change its login. Until now, vaults used a login that is shared between many people, and Google is shutting it down. Follow [the guide](https://salgaard.github.io/arx-runa/guides/google-drive.html), and click "Change Google login" under Cloud Destinations. Your files stay where they are.
- On a Mac, you need macOS 13 or newer. On macOS 12, the app still opens, but it can't reach the cloud any more.
- If the path of a storage folder or a backup has wide characters such as `：` or `？`, look next to it before you sync. If there is a folder with an extra `‛` in its name, your files are in that one. Move everything from there to the folder that you chose.
- If you have a recovery phrase and changed your password or key file without typing the 24 words, the phrase no longer works. You can see it on the device where you made that change: if "Recovery Phrase" under "Change Password" in Settings says "optional", set up a new one there. If you use the vault on more devices, sync that device last.
- If you have a backup with the mode "Accumulating", the next sync removes the contents of deleted files from it. They couldn't be opened, because their keys are deleted together with the files. If there are thousands of them, that can take an hour or more. You can close Arx Runa in the meantime, and the next sync goes on where it stopped.
- Check the JPEG photos that you uploaded with an older version, while you still have the originals. A few kinds were destroyed by the upload (see below), and Arx Runa can't repair them.

**New**

- Google Drive is connected with a client ID that you make with your own Google account, so nobody else's account can cut off your access.
- A vault can be fetched from a folder or an external drive with the password. Before, that only worked with the recovery phrase.
- Before a backup becomes the primary storage, Arx Runa checks that no files are missing from it.
- "Local Filesystem" and "External Drive" are now one choice, "Folder or drive", because they did the same. Vaults that use one of them keep working. Only if the folder was saved in a way that the app can't use reliably, such as without its full path, a sync asks you to add it again. If it was saved as a whole drive, such as `E:`, first move the vault's files to a folder on that drive.
- "Custom (Rclone)" has fields for a bucket and a folder. Without them, storages such as Amazon S3 couldn't be used.
- You can still change the folder name after you have signed in to OneDrive or Google Drive.
- Everything in the cloud starts faster, because the program that talks to it (rclone) now stays ready while the vault is open.
- After you delete many files, the next sync is much faster, because it deletes several of them in the cloud at the same time. Before, thousands of files could take hours. Stopping a share is faster too.
- The bar on the "Sync" button moves with every part of a file that is uploaded or deleted. Before, it stood still until all of them were done.
- In a vault that packs small files together, you can open, save and share a new small file at once. Before, you had to sync or lock the vault first.
- If a cloud asks Arx Runa to wait after many requests, as OneDrive does, the bottom of the window says until when. Before, it looked as if the sync hung.

**Fixed: problems that could lose files or lock you out**

- If the upload failed while you changed the password or key file, you could be locked out of the vault, and the copy in the cloud could end up so that nobody could open it.
- Settings didn't warn you that a change of the password or key file deletes your recovery phrase if you don't type the 24 words, and could say afterwards that the vault still had one.
- After a password change, a device that still had the old password replaced the vault in the cloud with its own copy. It is now stopped, and tells you what to do.
- Two devices that synced at the same moment could overwrite each other's list of files.
- If the vault was locked while a file was being added, and then opened again, the file could be on the list without its contents. The automatic lock now waits until the file is added. If you lock the vault yourself, the upload stops, and a message says so.
- Two vaults in the same storage folder could overwrite each other. Arx Runa now refuses a folder that already holds another vault.
- Some JPEG photos were destroyed by the upload, although it said that it worked.
- Recovering a vault with a new key file deleted the vault's database on the computer, if the chosen folder already had a key file.
- Fetching a vault from the cloud could delete files on the computer that weren't synced yet.
- A sync now makes sure that your files have arrived in the cloud before it removes its own copies from this computer. If the storage doesn't show them, the app says so and keeps them.
- If the vault's folder was deleted, moved or renamed in the cloud, or its drive isn't connected, a sync made a new folder without your older files, and said that it worked. It now stops, and tells you how to get the folder back.
- On storages that don't keep the time of a file, such as some WebDAV servers, a new list of files wasn't always uploaded, although the sync said that it worked.
- Files from an interrupted sync never reached the backups. The next sync now copies what is missing.
- If the new list of files couldn't be copied to a backup, the contents of deleted files were still removed from it. The old list there then had files that couldn't be opened.
- "Pull latest" could run during a sync, and lose what the sync had just saved.
- A file that you added during "Pull & Sync" could disappear without an error. So could one of the very first files of a vault, if you added two at the same moment.
- Saving a file that somebody shared with you, for example as `photo.jpg`, deleted a file `photo.tmp` in the same folder.

**Fixed: other problems**

- The window with the progress could stay open and cover the whole app, so that you couldn't even lock the vault. That happened when you added or saved an empty file, when a file couldn't be added or saved, and when you added a small file to a vault that packs small files together.
- Text files were shown wrong when you opened them, if they had letters such as `å` or `é`. The files themselves were always right.
- Files that you dropped on the window while others were still being added could be ignored without a word. A message now says that they weren't added.
- A vault could be created without choosing where to store it, and then nothing could be synced. The form now says what is missing. If you have such a vault, a sync tells you how to add a storage.
- In a vault with a key file, you couldn't change the password or the key file, or set up a recovery phrase, because Settings didn't ask for the key file.
- The vault locked itself after 15 minutes without a click, also in the middle of a sync, a backup, a download or a video, and stopped it. It now stays open as long as something moves.
- A sync, a download or sharing a file could go on for a while after you locked the vault. A lock now stops all of that at once.
- A locked vault could still say that it would lock in a minute.
- The clock at the bottom of the window is gone. It should have shown when the vault locks, but it stood still. You still get a message a minute before the vault locks.
- If you chose OneDrive or Google Drive for a new vault, but didn't sign in, the vault was created in the storage that you had selected before.
- Network shares, such as `\\server\share`, can be used as storage on Windows. They could be chosen before, but nothing was saved there.
- A new vault can't be made directly on a drive such as `E:\`, in your home folder or in a folder that OneDrive syncs, because its files would be mixed with others. Choose a folder there, such as `E:\arx-runa`. Backups already had this rule.
- If the path of a storage folder had certain wide characters, such as `：` or `？`, the files went to another folder next to it. Arx Runa now uses exactly the folder that you choose.
- When another storage became the primary, the first folder of the vault was no longer backed up. For vaults that you already have, delete that folder on the Destinations page and add it again.
- Photos keep their rotation and colour profile, and thermal photos keep their temperatures. Photos that are already uploaded don't get them back.
- A backup that only worked partly is now shown as failed, and one that can't be reached no longer stops the others.
- Files can be saved to network drives that can't confirm that a file was written. Before, saving a file from the vault there failed.
- When you save a file whose name has characters that Windows doesn't allow, such as `10:30.txt`, the window now suggests a name that works.
- An upload, a download or a look into a very large backup was stopped after five minutes, also when it was still going on. On a slow connection, large lists of files never arrived. Now Arx Runa only gives up when nothing has moved for five minutes.
- After your computer has slept, a sync no longer fails because the internet needs a few seconds to come back.
- Errors from the cloud are short and readable. If the Google Drive API is turned off, the message links to the page where you turn it on.
- The backup mode "Accumulating — retain deleted files" is gone, because it didn't do what it promised: the contents of deleted files were kept, but nobody could open them. All backups now work like "Mirror" did, and the form says that files you delete are also deleted there.

**Security**

- Files that others share with you, and the receipts that come back for files that you share, are checked more strictly before the app uses them. Please update if you use sharing.
- rclone, the program that talks to the cloud, is updated from version 1.73.5 to 1.76.1. The new version fixes several security problems.
- When you opened a file that somebody shared with you, it was written unencrypted to the computer's temporary folder for a moment. It now stays in memory, like your own files. Older versions deleted it right after, but special software may still be able to restore it.
- On Backblaze B2, files that you had deleted or replaced stayed in the cloud forever, also the old list of files. Somebody with an old password and access to the bucket could still open them. Arx Runa now removes old lists with every sync, and deleted files after 30 days. The first syncs can take a minute longer, and a long history can take a few of them. This doesn't work if you have connected B2 through its S3 address. On Google Drive and OneDrive, old lists can still stay for a while, see [issue 94](https://salgaard.github.io/arx-runa/known-issues.html).
- After a change of the password or key file, the extra list of files that is uploaded for it is deleted for good from Google Drive, OneDrive and Backblaze B2. Before, it stayed in the trash.
- When you quit with Cmd+Q on a Mac, or when an update is installed, the vault is now locked first, as when you close the window. The automatic lock now also removes the encrypted parts of files that were downloaded to open them.
- While a vault is open, its keys are protected against being written to the system's swap file on the disk. After a change of the password or key file, that protection was gone. It now lasts until the vault is locked. That now also covers the keys that an upload or a sync works with. Hibernation, crash dumps and some keys that are only needed for a moment aren't covered yet, see [issues 66, 111 and 113](https://salgaard.github.io/arx-runa/known-issues.html).
- More copies of the vault's keys are wiped from memory after use.
- The logins for your clouds are no longer in a file on the computer while the vault is open. They could also stay there after a crash, and are removed when you open the vault. Now they are only in memory, and gone when the vault is locked. Only while you sign in to OneDrive or Google Drive, there is still a temporary file, and it is now also removed right away if you cancel.
- When you revoke a file that you shared from Backblaze B2, the other person's access key is now removed. Before, it worked until it expired, at most a week later.
- With "Custom (Rclone)", old lists of files are now also deleted for good from Drime, Jottacloud, MEGA, PikPak, Quatrix, SugarSync and Yandex Disk. Before, they went to the trash there, and an old password could still open them.
- If an upload to a folder or a drive was interrupted, a part of the list of files could stay there, also after you changed the password. It is now removed.
- If the app was stopped during a sync, a copy of the list of files could stay on the computer until the next sync, and an old password could still open it. It is now removed when you open the vault.
- The app's window no longer has permission to start rclone, the program that talks to the cloud. It never needed it.

## 0.1.10 (25 December 2026)

- Security: files that others share with you are now checked before the app uses them. Please update if you use sharing.

## 0.1.9 (21 December 2026)

- Security: dependencies with known vulnerabilities have been updated.
