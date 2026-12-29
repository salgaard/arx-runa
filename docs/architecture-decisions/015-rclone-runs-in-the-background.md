# Decision-015: rclone runs in the background

**Date**: 2026-12-29  
**Status**: Accepted. One part still needs a trial (issue 138), see [Not tested](#not-tested)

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
| C4 | rclone ends with the app, also after a crash. On Windows with a job object. On macOS and Linux with a small shell that waits for the app and then stops rclone. |
| C5 | **Whoever looks at the folder looks without memory.** `fscache/clear` comes before every listing and every lookup, inside the connection, so nobody can forget it. |
| C6 | **The copy of a blob on this computer is only removed after such a look has seen the blob, with the right size.** This is rule L12 of [Decision-013](013-no-file-in-the-cloud-is-overwritten.md), but earlier. |
| C7 | rclone only reads a download, and the app writes it. Every download has a largest size. |
| C8 | There is no limit for the time that a transfer takes. rclone gives up when no data arrives, and waits when the provider asks for it. The window says so. |
| C9 | A login that the provider has renewed is saved in the vault's database, but only if the saved one is still the one that this connection started with. |
| C10 | rclone's log can have the login in it. The app only looks for lines that it knows, and never saves or shows the others. |
| C11 | A sign-in belongs to the backend and has its own rclone. There is at most one. A lock, a new sign-in and the end of the app stop it. The window never gets the login, only the ID of the sign-in. |

**Why C5 and C6:** a running rclone remembers the IDs of folders. In a test on Google Drive, another device put the vault's folder in the trash. The first one went on uploading into the trash, got no error, and still saw the files there. Nobody else did. With the local copies removed, those files would be gone when Google empties the trash.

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
- `ensure_folder` isn't needed any more. Within one rclone, uploads at the same moment make a folder only once (tested).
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

## Not tested

- If rclone ends with the app on macOS and Linux (C4), uploads that take hours, and a computer that sleeps during a sync. Issue 138 tries these. If C4 can't be done on a system, that system needs another way to stop rclone, and this decision must be looked at again.
- The real message of OneDrive when it wants the app to wait. An imitation of B2 was used, and rclone's code for OneDrive was only read.
