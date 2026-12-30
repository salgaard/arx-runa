# Decision-014: One open vault, and one way to lock it

**Date**: 2026-12-29  
**Status**: Accepted. Corrected on 2026-12-30, while it was built: what `finish` is for, the timer, the keys and the updater

## Context

No part of the app owned the open vault. Its keys, database, login, ID and running work were in about ten places in `SessionManager` and `AppState`. Locking was written twice, for the button and for the timer, and each caller cleaned up something else. Commands took copies of the keys and the database, and a lock didn't get those back. Issues 41, 58, 59, 66, 70, 71, 73 and 125 came from that, and a test showed that it could lose a file (issue 133).

## Decision

**One object holds everything that belongs to the open vault:** its ID and folders, what opens it, the keys, the database, the connection to its storage with the login, and the lock file. It is made when the vault opens, and it is only visible once it is complete. Nothing else keeps a part of it.

**Work borrows it, in one of two ways:**

| | A lock | For |
|---|---|---|
| `run` | stops the work where it is, as a crash would | everything, unless it is in the next row |
| `finish` | waits for it | a few short steps on this computer that belong together, such as a key change without its upload. Never a cloud: it can take minutes, and the lock would wait |

Only one `finish` runs at a time. So a file can't be saved with the old keys while the vault gets new ones, or into a database that is just being replaced.

**There is one way to lock**, for the button, the timer, sleep, a removed USB drive, deleting the vault and the end of the app. Nobody can borrow the vault any more, the work is stopped, and the lock waits until the last key, the database and the login are really gone. Each of them holds a marker for that, also while another thread still uses it.

**The timer** goes by the last sign that something happens, and by nothing else. A sign is a command, data that arrives from a file or a cloud, a pause that a cloud asks for, and the end of a command. So a long sync isn't stopped, and the 15 minutes start when it ends. That something is borrowed is no sign: reading from a network drive that is gone can take forever, and the vault would stay open.

**The keys are shared, never copied.** Whoever works with one holds the same locked memory, and the lock waits until the last one is dropped.

**The login of a share is made in `run`.** A lock can come between making it and the note about it, and then it is left in the cloud. That is harmless: nobody has got the package, on Backblaze B2 it ends after at most a week, and on Google Drive it only opens a folder with encrypted parts. When a share is revoked, its login goes first, so that the user sees that there is something left to do.

**An update** is downloaded first, then the vault is locked, and then the installer starts.

**The window starts over after a lock.** It loads itself again and asks the backend what to show. So nothing can be left in it, and an answer that comes too late has nowhere to go.

**Only one app has a vault open.** It holds a lock file in the vault's folder, which the system releases after a crash. A second start of the app shows the window that is already there. The start only removes logins that nobody uses.

## Which part owns which data

| Data | Owner |
|---|---|
| Keys, database, connection, login, lock file, sync status, and the locks that keep two syncs apart | the open vault, in `auth/session` |
| Whether a vault is open, and the timer | the one place that holds the open vault |
| What is on the screen | the window, until the next lock |
| Tries with a wrong password, and sign-ins to a cloud before a vault is open | the app |

## What was not chosen

- **Repairing the old structure**, with one function around all commands that stops them. It would still have had five of the six kinds of mistakes in the simulation.
- **Restarting the app at each lock.** It is little code and clears the most memory. But the app disappears for a moment, and an automatic lock could bring its window to the front.
- **A session number in each call from the window**, so that an old call can't reach another vault. Not needed, because the window starts over.
- **Packing small files when the vault is locked.** Not needed: they are safe in the database, can be opened from there, and a sync packs them.
- **Waiting up to ten seconds for a cloud** when the login of a share is made. A lock would be slow just when the connection is bad, and could still leave the login behind.

## Consequences

- **A lock is now like a crash for the work that it stops.** So a gap that only a crash could hit before is hit more often. Each step that changes something in the cloud and notes it here needs a look: can the note come first, or can the next try find out?
- A long sync keeps the vault open while nobody is at the computer. A very slow cloud can make that longer.
- Removing the USB drive with the key file locks the vault, also during a sync. The next sync goes on. It can't work on macOS before issue 8 is fixed.
- The memory of the window can't be wiped, only given back.
- Nothing changes in the cloud or in the files on the computer, so this can still be changed after version 1.0.
- For issue 94: a password change shouldn't change the key of the local database. Then nothing has to be replaced while the vault is open.

## What was tested

The code was thrown away.

- **A simulation** of every order of events, with up to three unlocks, five actions of the user, two apps and a crash. The old design failed in six ways, this one in none. When one of its rules was broken on purpose, a check noticed it, for each rule.
- **A prototype with real Tauri commands:** 400 locks at random moments took at most 4 ms, and nothing was left. It had no real database and no rclone.
- **Stopping the real code at every point**, followed by a lock and an unlock: adding a file at 22 points, a sync at about 85 and "Pull & Sync" at about 72, with a simulated cloud. The vault always opened, and no file was missing.

**Not tested:** the window that loads itself again (issue 135 starts with that), locking before the computer sleeps (issue 66), stopping a backup, a move to another storage or sharing halfway, and macOS and Linux.
