---
description: Review the design of the whole app, or of one part in depth, and compare it with the design you would choose if you started today. Changes nothing until the user has chosen.
argument-hint: "[issue number and notes]"
disable-model-invocation: true
---

# Design review

What to review: "$ARGUMENTS"

- **With an issue number**, review the part of the app that this issue in `docs/known-issues.md` describes. Read the decisions that it names first.
- **Without**, review the whole app: how the parts work together. A problem between two parts can't be seen from inside one.

The user wants to choose the best design while changing it is cheap. Fixes come one at a time, so each one can be fine while the whole is not. Judge the design as it is now. Don't look for single bugs, but say so if you find one that can lose data.

**Change nothing before the user has chosen:** no code, no docs.

## The goals

Only these are fixed. Everything else may change until version 1.0, also earlier decisions and the rules in `CLAUDE.md` and `docs/architecture/design-invariants.md`.

- The cloud never learns file names, contents or keys.
- No files are lost, also with several devices, a lost connection or a crash.
- No server of our own. Users bring their own cloud, and no lock works on all of them.
- It works on Windows, macOS and Linux.

The best design reaches them and solves the whole problem. It is as simple as it can be, fits the rest of the app, is easy to understand and to build on, and makes mistakes impossible instead of checking for them. More code can be the better design.

## 1. List the problems

- **Open issues:** those that the plan in `docs/known-issues.md` lists for this review, and others with the same cause.
- **Problems that were fixed:** go through the commits that changed the code (`git log --no-merges -- <paths>`). `git show <commit>^:docs/known-issues.md` has the old text of an issue.
- **Hard cases**, those that can happen here:
  - the app stops, the vault locks or the connection drops at any step
  - two devices or two actions at the same moment, or the app is started twice
  - the password changes while another device is offline, or a device is away for a year
  - an old backup is restored, or the key file or a drive is gone
  - a login expires, or a folder already has another vault
  - a full disk, a file of 50 GB, 100,000 files, a damaged file or package
  - something new is added: a provider, a page, a command

Put problems with the same cause together. Say how likely each one is, and how bad.

## 2. Sketch your own design

Make one design that solves them all together, from the goals and the problems alone. Do it before you read how the app solves them, so that the current code doesn't decide your answer. Say which data there is, where it is stored, which part may change it, and in which order.

## 3. Judge the design as it is

Read the code itself, because comments and docs can be wrong. Follow each flow to its end, also into other parts. For the whole app, read for the connections and not every line: create a vault, add a file, sync, "Pull & Sync", change the password, recover with the phrase, share a file, lock.

- Explain in plain sentences how it works. If that is hard, that is a finding.
- List every extra mechanism (saved values, extra files, checks, special cases) and why it is there. Does it solve a cause or a symptom? Is it still needed?
- Look for one problem that is solved in several places, data that more than one part changes, and steps that are only right in one order.

## 4. Compare and test

1. Improve your sketch with what you have learned. Where the best design is in doubt, make two or three that really differ. Look up what libraries and cloud services can do, instead of relying on memory.
2. **Make the best one simpler.** Take away one part at a time, and see which problem comes back. If none does, leave it out.
3. **Go through every problem from step 1**, with each design and the current one, and say where it fails.
4. **Attack it.** What can a cloud provider do that cheats: make files of its own, change or swap them, or bring old ones back? What can someone do with an old password, or with the computer while the vault is locked? Say what is possible that wasn't before.
5. **Simulate it, if files or keys can be lost.** Several devices or actions run at the same time, everything can stop at every step, and the checks run after every step. Break each rule on purpose: if no check notices, the simulation says nothing about that rule. `src-tauri/tests/sync-simulation/sync_simulation.py` is an example.

## 5. Report

In plain words, with technical terms explained:

- your verdict, and what is good and should stay
- the problems in a table: what is wrong, the cause, and what each design does about it
- the designs side by side: what each makes unnecessary, its weak points, its price, and which issues it solves
- what you recommend, how sure you are, and what is hard to change after version 1.0
- what nobody has tested yet, and the smallest trial that would show it
- how it changes the plan in `docs/known-issues.md`: the new steps, their place, and what happens to the steps that are there
- for the whole app: which parts need a review of their own

If the current design is already the best, say so. Don't invent problems.

**Then stop, and let the user choose.**

## 6. Write down the choice

1. **The decision:** a short record in `docs/architecture-decisions/`, with a line in its `README.md`: what was chosen, why, what was not, and which part owns which data. Do it also if everything stays as it is, so nobody has to review it again without a reason.
2. **The plan:** change `docs/known-issues.md` by the rules at its top. Replace the issue of this review with new ones that each work on their own, and give each one its place among the steps. Then go through **every** step that is left, and correct its place and its text: does the decision make it unnecessary or smaller, or must something new be built before it?
3. **A trial**, if the design depends on something that nobody has tested. It is a step of its own, before the steps that need it. Write down what it tests, which result means that the design doesn't work, and what the user must do, such as signing in to a real cloud. Its code is thrown away, and its result goes in the decision.
4. **More reviews:** each part that needs one becomes a step too. Its text goes under "Design reviews", like the ones that are there.
5. Leave the changes uncommitted, and suggest a commit message. Building is work for new sessions: `/interactive-design` if details are still open, otherwise `/fix-issue`.

Finish with the commands to start next, in their order, and what changed in the plan.
