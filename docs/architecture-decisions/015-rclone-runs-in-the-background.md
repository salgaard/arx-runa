# Decision-015: rclone runs in the background

**Date**: 2026-12-29  
**Status**: Accepted. It passed a trial on 29 December 2026, see [the result](#result-of-the-trial)

## Context

Each step in a cloud started its own rclone, with its own file that held the login. About ten places in the code did that, and there were five ways to clean the file up. Issues 18, 57, 60, 88, 128 and 132 came from it:

- The login was on the disk, and stayed there after a crash.
- A login that the provider had renewed was thrown away.
- Each start of rclone cost 1 to 4 seconds, so deleting many files took hours.
- The app only saw how rclone ended. So it couldn't say that a cloud wants it to wait.

## Decision

**A connection is one running rclone for one storage.** It is `rclone rcd`, which takes commands over a local port. Its settings, with the login, are only in memory (`--config ""`). Dropping the connection stops rclone, and the login is gone with it. The rest of the app still only sees `CloudTransport`.

| | Rule |
|---|---|
| C1 | **Every storage has its own rclone:** the vault's storage, each backup, and the cloud of somebody who shared a file. So a stranger's cloud never meets the user's own login. |
| C2 | rclone listens on `127.0.0.1`, on a port that the system chooses. It has a random password for each start, which it gets through its environment, because other users can read a command line. The app reads the port from rclone's own output. |
| C3 | A connection never starts rclone again by itself. If rclone is gone, the work fails, and the next work makes a new connection. Otherwise another program could wait on the old port. |
| C4 | rclone ends with the app, also after a crash. On Windows with a job object. On macOS and Linux with a small shell that waits for the app and then stops rclone. The app stops rclone in the same way: it closes the job object, or the input of the shell. It never kills the shell, because rclone would go on. |
| C5 | **Whoever looks at the folder looks without memory.** `fscache/clear` comes before every listing and every lookup, and before every download of a header or a list of files. The connection does it, so nobody can forget it. |
| C6 | **The copy of a blob on this computer is only removed after such a look has seen the blob, with the right size.** This is rule L12 of [Decision-013](013-no-file-in-the-cloud-is-overwritten.md), but earlier. A list of files or a header is read back, and must have the same contents: it usually replaces one of the same size. |
| C7 | rclone only reads a download, and the app writes it. Every download has a largest size. |
| C8 | There is no limit for the time that a transfer takes. rclone gives up when no data arrives, and waits when the provider asks for it. The window says so. rclone also has a limit of its own, an hour for each command, and it is turned off (`--rc-server-write-timeout 0`). |
| C9 | A login that the provider has renewed is saved in the vault's database, but only if the saved one is still the one that this connection started with. |
| C10 | rclone's log can have the login in it. The app only looks for lines that it knows, and never saves or shows the others. |
| C11 | A sign-in belongs to the backend and has its own rclone. There is at most one. A lock, a new sign-in and the end of the app stop it. The window never gets the login, only the ID of the sign-in. |
| C12 | **The connection makes a folder before the first upload into it, one at a time.** What it knows about folders is forgotten together with rclone's memory (C5). It does this itself, so nobody can forget it. |

**Why C5 and C6:** a running rclone remembers the IDs of folders. In a test on Google Drive, another device put the vault's folder in the trash. The first one went on uploading into the trash, got no error, and still saw the files there. Nobody else did. With the local copies removed, those files would be gone when Google empties the trash.

**Why C5 and C6 are also for lists and headers** (added when issue 139 was built): in another test on Google Drive, a second connection put the vault's folder in the trash, and could no longer read the header there. The first rclone then replaced the header without an error, and could read the new one. Without C5 and C6, a sync that only changes the list, such as after a new name, would say that it worked, and nobody else would see the change.

**Why the copies stay until the sync is done** (also added then): looking once after each upload isn't enough. rclone can also make a new folder in place of the one in the trash. The files sent after that are there, but those from before aren't, and neither are the older ones. So all blobs are looked up again after the last upload. And if the vault has seen its list in the storage before, and there is neither a list nor a header now, nothing is written there: otherwise the next sync would take the new folder for the one of a new vault, and remove the copies. The price is disk space: the copies are no longer removed on the way. A sync that was stopped sends only what is missing.

**Why C12:** the trial showed that uploads that start at the same moment each make the folder for themselves, if rclone doesn't have the storage in its memory. That is so after its start, and after each `fscache/clear`. Google Drive then has several folders with the same name, and only the files in one of them are seen. See [the result](#folders-that-are-made-twice).

**How the app sees that a storage has stopped** (added when issue 139 was built): rclone doesn't always give up when no data arrives. It begins again up to ten times, and it waits forever for a network drive that is gone. Limits in total were tried first, and each one was too short for somebody: for a slow line, a large list, or a computer that slept in between. So there is one rule for everything: the app asks rclone every ten seconds how much a command has moved, and stops it when nothing has moved in 30 looks. The looks are counted, because the clock can go on during sleep. A key change has no limit of its own either, although a lock waits for it.

**A login has one form:** the type of the storage and its settings, saved as JSON. The app no longer reads or writes rclone's config format, except for a section that the user pastes.

## Which part owns which data

| Data | Owner |
|---|---|
| The connections, and which one belongs to which storage | the open vault ([Decision-014](014-one-open-vault.md)) |
| The saved login | the local database |
| The login in use | the rclone of that connection, and nobody else |
| A sign-in, until its login is used | the app, because it can happen before a vault is open |

## What was not chosen

- **Keeping the files, and cleaning them up in one way.** Cheaper, but the login stays on the disk, and the seconds for each start stay too.
- **No rclone, but the Rust library OpenDAL.** No extra program and no port. But fewer providers, the app would have to do every sign-in itself, and its documentation names no way to delete for good on Google Drive or OneDrive.
- **rclone built into the app as a library.** It must be built with Go and a C compiler for each system, so the official file with its checksum can't be used. A crash in it ends the app.
- **One rclone for all storages.** It saves about 50 MB of memory for each one more, but breaks C1, and stopping it would no longer end one connection.
- **A socket file instead of a port.** The libraries that the app uses can't do that on Windows, so it would need two ways.

## Consequences

- Nothing changes in the cloud. In the database, only the form of the login does, so this can still be changed after version 1.0.
- `ensure_folder` goes, because the connection does it now (C12).
- **A program of the same user can read rclone's memory**, as it could read the file before. rclone's memory isn't locked, so the system can move it to the disk when memory runs low.
- rclone uses 47 MB when it has nothing to do, and 99 MB after uploads, for as long as the vault is open.
- Backblaze B2 still needs its own API to remove old versions. If B2 stays is up to issue 121, and changes nothing here.
- **Some providers, such as Box, only accept each login once.** If the app crashes right after such a login was renewed, the user must sign in again.

## What was tested

With rclone 1.76.1 on Windows. The code was thrown away.

| Seconds, a new rclone and a running one | Backblaze B2 | Google Drive | OneDrive |
|---|---|---|---|
| List a folder | 1.0 and 0.1 | 1.3 and 0.3 | 1.6 and 0.3 |
| Download a small file | 1.1 and 0.1 | 3.8 and 1.4 | 3.0 and 0.6 |
| Delete one file, and one of 21 in a batch | 1.0 and 0.02 | 3.0 and 0.23 | 2.7 and 0.15 |

- **The login:** a sign-in, using it and renewing it left no file. Without the password, rclone refuses every command. OneDrive gave a new login each time, Google Drive didn't.
- **Stopping:** a sign-in and a download ended at once. After the app was killed, rclone went on running without a job object, and was gone with one.
- **Shared files:** the key in a share package from Backblaze B2 is enough, although it may not list the folder (with an imitation of B2).
- **Trash or for good** can be chosen for each command, with `name,use_trash=true:` in place of `name:`.
- **An expired login:** rclone says `invalid_grant`. The app didn't recognise that before.
- **A simulation of C6 and C9**, with every order of uploads, locks, crashes, a folder in the trash and a new sign-in. It found no mistake, and noticed each rule that was broken on purpose.

## Result of the trial

**Done on 29 December 2026 (issue 138). The design works on Windows, macOS and Linux**, with rclone 1.76.1. Two things had to be added: C12, and turning off rclone's own time limit (C8). The code is in the git history: `git show 8ab8bbc:trial/src/main.rs`.

### Does rclone end with the app?

A test program with the same library for processes as the app started eight rclones at once, each with a copy that was still running. Then it was ended in different ways. This ran on GitHub's computers: twice on Windows and Ubuntu 24.04, and once on macOS (Apple processor).

| How the app ended | How long rclone went on, at most |
|---|---|
| Killed | 31 ms |
| Ended by itself, without cleaning up | 39 ms |
| Crashed | 276 ms |
| Went on, but dropped four of its eight connections | 37 ms, and the other four still worked |
| Killed 15 times while it started them | None was left after five seconds |
| Killed, without a job object or a shell | All eight went on, so the test notices a failure |

**A known limit on macOS and Linux:** if somebody kills only the shell and not the app, rclone goes on, also after the app has ended.

### Uploads for more than an hour, with a sleep in between

On Windows, with four uploads of small files at the same time, for 62 minutes. After ten minutes, the computer slept for twelve.

| | Google Drive | OneDrive |
|---|---|---|
| Files sent | 6,494 | 4,982 |
| Missing afterwards | 0 | 0 |
| Login renewed on the way | Once | Once |
| First upload after waking, through the same rclone | 14 s | 55 s |
| Longest time for one file | 35 s | 253 s |

- **After a sleep, the internet needs some time.** Here it was about 15 seconds. A file that was tried three times in the first two seconds failed.
- **A transfer that is running when the computer goes to sleep can fail**, and then starts from the beginning. That happened to a large file on both clouds.
- **OneDrive asked for a pause at least five times**, of 35 to 115 seconds. rclone waited and went on. Its log says `Too many requests. Trying again in 35 seconds.` One file can meet several pauses, so the five minutes that the app allows today are nearly reached.
- **One upload can take longer than an hour.** A file that was sent slowly on purpose took 65 minutes on Google Drive and 81 on OneDrive, without a sleep. The login was renewed on the way, and the file had the right size. This needs C8: with rclone's own limit of an hour, the upload would have worked, but the app would have got an error.

### Folders that are made twice

Before, this decision said that uploads at the same moment make a folder only once. That is only true if rclone has the storage in its memory. Four uploads at once into a new folder:

| | Google Drive | OneDrive |
|---|---|---|
| Right after the start of rclone | 4 folders, 1 of 4 files seen | 1 or 2 of 4 uploads failed |
| The storage was used before | 1 folder, 4 files seen | 1 folder, 4 files seen |
| The same, with `fscache/clear` in between (C5) | 4 folders, 1 of 4 files seen | 0 or 1 of 4 uploads failed |
| The folder was made first (C12) | 1 folder, 4 files seen | 1 folder, 4 files seen |
| The folder was made first, `fscache/clear` before every upload | 1 folder, 4 files seen | 1 folder, 4 files seen |

C6 would have noticed the missing files, so nothing would have been lost. But they would have been sent again, and the extra folders stay. Making the folder four times at the same moment also gives four folders on Google Drive, so C12 says one at a time.

### Not tested

- A sleep of several hours, and a sleep on macOS and Linux.
- Mac computers with an Intel processor.
- Two devices that make the same new folder at the same moment. On Google Drive, two rclones did make it twice.
