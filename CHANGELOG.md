# Changelog

What you notice in each version of Arx Runa, newest first. Versions before 0.1.9 aren't described here. What is still wrong is in [Known Issues](https://salgaard.github.io/arx-runa/known-issues.html).

## Unreleased

**When you update**

- Update Arx Runa on all your devices at the same time. Version 0.1.10 and older can't read the list of files that a newer version has synced, and replace it without asking.
- If you use Google Drive, change its login. Until now, vaults used a login that is shared between many people, and Google is shutting it down. Follow [the guide](https://salgaard.github.io/arx-runa/guides/google-drive.html), and click "Change Google login" under Cloud Destinations. Your files stay where they are.
- On a Mac, you need macOS 13 or newer. On macOS 12, the app still opens, but it can't reach the cloud any more.
- Check the JPEG photos that you uploaded with an older version, while you still have the originals. A few kinds were destroyed by the upload (see below), and Arx Runa can't repair them.

**New**

- Google Drive is connected with a client ID that you make with your own Google account, so nobody else's account can cut off your access.
- A vault can be fetched from a folder or an external drive with the password. Before, that only worked with the recovery phrase.
- Before a backup becomes the primary storage, Arx Runa checks that no files are missing from it.

**Fixed: problems that could lose files or lock you out**

- If the upload failed while you changed the password or key file, you could be locked out of the vault, and the copy in the cloud could end up so that nobody could open it.
- After a password change, a device that still had the old password replaced the vault in the cloud with its own copy. It is now stopped, and tells you what to do.
- Two devices that synced at the same moment could overwrite each other's list of files.
- Two vaults in the same storage folder could overwrite each other. Arx Runa now refuses a folder that already holds another vault.
- Some JPEG photos were destroyed by the upload, although it said that it worked.
- Recovering a vault with a new key file deleted the vault's database on the computer, if the chosen folder already had a key file.
- Fetching a vault from the cloud could delete files on the computer that weren't synced yet.
- Files from an interrupted sync never reached the backups. The next sync now copies what is missing.
- "Pull latest" could run during a sync, and lose what the sync had just saved.
- Saving a file that somebody shared with you, for example as `photo.jpg`, deleted a file `photo.tmp` in the same folder.

**Fixed: other problems**

- Photos keep their rotation and colour profile, and thermal photos keep their temperatures. Photos that are already uploaded don't get them back.
- A backup that only worked partly is now shown as failed, and one that can't be reached no longer stops the others.
- Files can be saved to network drives that can't confirm that a file was written. Before, saving a file from the vault there failed.
- When you save a file whose name has characters that Windows doesn't allow, such as `10:30.txt`, the window now suggests a name that works.
- Errors from the cloud are short and readable. If the Google Drive API is turned off, the message links to the page where you turn it on.

**Security**

- Files that others share with you, and the receipts that come back for files that you share, are checked more strictly before the app uses them. Please update if you use sharing.
- rclone, the program that talks to the cloud, is updated from version 1.73.5 to 1.76.1. The new version fixes several security problems.
- When you opened a file that somebody shared with you, it was written unencrypted to the computer's temporary folder for a moment. It now stays in memory, like your own files. Older versions deleted it right after, but special software may still be able to restore it.
- On Backblaze B2, files that you had deleted or replaced stayed in the cloud forever, also the old list of files. Somebody with an old password and access to the bucket could still open them. Arx Runa now removes old lists with every sync, and deleted files after 30 days. The first syncs can take a minute longer, and a long history can take a few of them. This doesn't work if you have connected B2 through its S3 address. On Google Drive and OneDrive, old lists can still stay for a while, see [issue 94](https://salgaard.github.io/arx-runa/known-issues.html).
- After a change of the password or key file, the extra list of files that is uploaded for it is deleted for good from Google Drive, OneDrive and Backblaze B2. Before, it stayed in the trash.
- While a vault is open, its keys are protected against being written to the system's swap file on the disk. After a change of the password or key file, that protection was gone. It now lasts until the vault is locked. Hibernation, crash dumps and copies that the app makes while it works aren't covered yet, see [issues 66, 111 and 113](https://salgaard.github.io/arx-runa/known-issues.html).
- More copies of the vault's keys are wiped from memory after use.
- The app's window no longer has permission to start rclone, the program that talks to the cloud. It never needed it.

## 0.1.10 (25 December 2026)

- Security: files that others share with you are now checked before the app uses them. Please update if you use sharing.

## 0.1.9 (21 December 2026)

- Security: dependencies with known vulnerabilities have been updated.
