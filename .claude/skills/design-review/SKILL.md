---
description: Review the design of the whole app, or of one area in depth, and compare it with the design you would choose if you started today. Changes nothing until the user has chosen.
argument-hint: "[area number]"
disable-model-invocation: true
---

# Design review

Area: "$ARGUMENTS"

Without a number, review the whole app: how the parts work together. With a number, review that area in depth. The whole comes first, because a problem between two areas can't be seen from inside one.

The user wants to know what the best design would be, to choose it while changing it is cheap. Don't look for single bugs. If you find one that can lose data, say so.

Change nothing before the user has chosen: no code, no docs.

## Why this is needed

Since December 20, 2026, most changes fixed one issue at a time (`git diff e20e52f origin/master`), and reviews added special cases. So each fix may be fine while the whole is not. Look at the design as it is now, not only at what changed. The pull requests below show where to look.

## What is fixed

Until version 1.0, everything may change: the vault format, the files in the cloud, the database, earlier decisions, and the rules in `CLAUDE.md` and `docs/architecture/design-invariants.md`. Older app versions and vaults don't have to keep working. Only these goals are fixed:

- The cloud never learns file names, contents or keys.
- No files are lost, also with several devices, a lost connection or a crash.
- No server of our own. Users bring their own cloud, and no lock works on all of them.
- It works on Windows, macOS and Linux.

## What a good design is

In this order:

1. It reaches those goals, and solves the whole problem.
2. It is logical and easy to understand: each problem is solved in one place, and nothing is there without a reason.
3. It is hard to use wrong: mistakes are impossible, not just checked for.
4. It is easy to build on.

Don't judge it by its number of lines: more code can be the better design.

## Areas

The whole app was reviewed on December 27, 2026: [Decision-013](../../../docs/architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md). What is left, in this order:

1. **Area 7**, before issue 94 is built, because that changes who holds the keys.
2. **Area 2.**
3. **Area 4:** decide after issue 94 if it needs a review.

Area 1 is decided. Areas 3, 5 and 6 need no review of their own. A new review of the whole can change this list.

**1. Sync, backups, keys and locking** (decided: Decision-013. Only review it again if its trial fails)
- Code: `src-tauri/src/storage/cloud` (without `wizard.rs`, `rclone*.rs` and `destination_session.rs`), `list_history.rs`, `schema.rs` and `sqlcipher.rs` in `src-tauri/src/storage`, and `src-tauri/src/auth`, `crypto` and `memory`
- Pull requests: #61, #64, #66, #68, #70, #72, #73, and the one that fixed known issue 11
- These belong together: most fixes to sync since December 20 also changed the code for keys.
- Hard cases: two devices sync at the same moment, the app stops at any step of a sync or a key change, the password changes while another device is offline, an old backup is restored, a device is away for a year, 100,000 files, the lock comes during long work, the key file is gone, the phrase is used on another device

**2. Connecting a cloud**
- Code: `wizard.rs`, `rclone*.rs` and `destination_session.rs` in `src-tauri/src/storage/cloud`, `src-tauri/src/ui/destination_commands.rs`, `src/cloud_setup.rs`, `src/destinations.rs`
- Pull requests: #60, #61, #70, #72
- Start from known issues 18, 57, 60 and 88, and `docs/notes/rclone-in-memory-daemon.md`.
- Hard cases: the login expires, the user stops halfway, the folder has another vault, the storage changes during a sync, a new provider is added

**3. Adding, packing, opening and deleting files, and photo metadata**
- Code: `src-tauri/src/storage/pipeline` and `vault_ops`, `file_commands.rs` and `video_stream.rs` in `src-tauri/src/ui`
- Pull requests: #69, #71
- Hard cases: a full disk, a file of 50 GB, 100,000 small files, a damaged photo, the vault locks while a file is open

**4. Sharing and contacts**
- Code: `src-tauri/src/sharing`, `src-tauri/src/storage/sharing.rs`, `src-tauri/src/ui/sharing_commands.rs`, `src/shares.rs`, `src/contacts.rs`
- Pull requests: #51
- Hard cases: a new password or a recovery after sharing, revoking, an expired share, a fake or damaged package, "Pull & Sync" after a new share

**5. The commands and the window**
- Code: `src-tauri/src/ui` and all of `src`
- Pull requests: #60, #61, #64, #69, #70, #72
- Start from known issue 61.
- Hard cases: two actions at once, a lock during an action, an error that the user must act on, a new page or command is added

**6. Tests, build, releases, docs and the Claude setup**
- Code: `src-tauri/src/tests`, `src-tauri/tests`, `.github`, `.claude`, `CLAUDE.md`, `docs`
- Pull requests: #46 to #59, #62 to #67
- Start from known issues 62, 83 and 89. Which tests check the same thing, or a design that is gone? Which rules contradict each other or are out of date?
- Hard cases: a new session without any background, two sessions at once, a failed release

**7. The open vault:** what exists from unlocking until locking, and who owns it
- Code: `src-tauri/src/auth/session`, `src-tauri/src/auth/device_monitor`, `state.rs`, `commands_common.rs` and the lock and unlock commands in `src-tauri/src/ui`, the start and the closing of the window in `src-tauri/src/lib.rs`, and `src/state`
- Pull requests: #61, #64, #70, #72, #74
- Start from known issues 41, 58, 59, 66, 70 and 73. It must fit the rules for keys in Decision-013.
- Hard cases: each of the ways to lock (the button, the timer, closing the window, sleep, removing the USB drive) during each long action, another vault is opened while something still runs, the app is started twice, the app crashes

## Review the whole app

Read for the connections, not every line. Of the window (`src`), only its calls to the backend matter here. Do read the command files (`src-tauri/src/ui`): parts of many flows are still in them (known issue 61).

1. **List the problems first**: all open issues in `docs/known-issues.md`, the ones that were fixed since December 20 (see step 1 below), and the hard cases of all areas. Put those with the same cause together, also if they are in different areas.
2. **Sketch the whole app** from the goals and the problems alone, before you read the code: which data there is, where each piece is stored, which part may change it, and in which order.
3. **Follow each flow through all the parts it touches**: create a vault, add a file, sync, "Pull & Sync", change the password, recover with the phrase, share a file, lock. Write down what each step reads and saves.
4. **Look for what only shows from above**: one problem solved in several places, data that more than one part changes, a part that must know how another one works inside, and steps that are only right in one order.
5. **Compare** your sketch with the app as it is. If decisions on single areas exist already, check that they fit together. Then test your design as described below.

Report as below, and add which areas need a review in depth, in which order, and which don't. Change the split if a problem runs through it.

## Review one area

Read the decision about the whole app first (`docs/architecture-decisions/`). If there is none, say that the whole should come first, and ask if the user wants to go on. Follow every flow to its end, also into other areas. If the best design needs a change there, say which.

1. **List the problems first.** Go through the commits that changed the area (`git log e20e52f..origin/master --no-merges -- <paths>`). For each one, find the issue that it fixed: `git show <commit>^:docs/known-issues.md` has the old text. Not every commit names a number. Then use its message, and the text that it removed from `docs/known-issues.md`. Add the open issues of the area and the hard cases. Say how likely each problem is, and how bad.
2. **Sketch a design that solves them all together**, from the goals and the problems alone. Do it before you read how they were solved, so that the current code doesn't decide your answer.
3. **See how each problem was solved, and judge it.** Read the commit, its tests and the code as it is now. Does it solve the cause or the symptom? Is it still needed? Does another fix do nearly the same?
4. **Judge the whole.** Explain in plain sentences how the area works now. If that is hard, that is a finding. List every other mechanism (saved values, extra files, checks, special cases) and why it is there. Good fixes can still be a bad design together.
5. **Compare the designs.** Improve your sketch with what you have learned. Where the best design is in doubt, make two or three that really differ. Test each one, and the current one, against every problem from step 1, step by step, and say where it fails. Then test it as described below.

Read the code itself: comments and docs can be wrong. Look up what libraries and cloud services can do instead of relying on memory.

## Test the design

Before you recommend it:

- **Attack it.** What can a cloud provider do that cheats: make files of its own, change or swap them, or bring old ones back? What can someone with an old password do, or with the computer while the vault is locked? Say what is possible that wasn't before.
- **Simulate it, if files or keys can be lost.** Several devices or actions run at the same time, everything can stop at every step, and the checks run after every step. Break each rule on purpose: if no check notices, the simulation says nothing about that rule. `src-tauri/tests/sync-simulation/sync_simulation.py` is an example.

## Report

In plain words, with technical terms explained:

- Your verdict, and what is good and should stay.
- A table of the problems: what was wrong, how it was solved, your judgement, and whether the best design still needs that solution.
- The designs side by side: what each makes unnecessary, its weak points, its price, and which open issues it solves.
- What you recommend and how sure you are, and which decisions are hard to change after version 1.0.
- For a big change: what must be true for it to work that nobody has tested yet, and the smallest trial that would show it.

If the current design is already the best, say so. Don't invent problems. Then stop, and let the user choose.

## After the choice

1. Write a short record in `docs/architecture-decisions/`, with a line in its `README.md`: what was chosen, why, and what was not. Do it also if everything stays as it is, so nobody has to review it again without a reason. For the whole app, also write down which part owns which data, and which areas to review next: the sessions for single areas start from that.
2. If something will change, add it to `docs/known-issues.md`, split into parts that each work on their own. Name the issues that it solves, and say in those that this change will solve them, so that `/fix-issue` skips them.
3. A big change starts with the trial, as its own part. The other parts say that it must be done first. Write down:
   - what it tests, and which result means that the design doesn't work
   - what the user must do, such as signing in to a real cloud
   - that its code is thrown away, and its result goes in the decision record. If it fails, the user chooses again.
4. Leave the changes uncommitted, and suggest a commit message. Building it is work for new sessions: `/interactive-design` if details are still open, otherwise `/fix-issue`.
