---
description: Fix issues from docs/known-issues.md, from choosing the best design with the user to uncommitted changes that are ready to read. Without a number, it picks the most important one.
argument-hint: "[numbers and notes]"
disable-model-invocation: true
---

# Fix issue

Issues: "$ARGUMENTS"

The goal is the best design for the problem: optimal, simple, and fitting the rest of the app. Working code with passing tests isn't enough.

## 1. Start

1. Stop if there are uncommitted changes: the user may not have read them yet. Otherwise run `git switch master` and `git pull --ff-only`, so you read the newest list and code.
2. Choose the issues in `docs/known-issues.md`. Its overview is the plan, and its rules are at the top.
   - **With numbers**, take those and no others. If the plan says that something must come first, or that another step solves them, say so and ask before you go on.
   - **Without**, take the first step, or the first issue under "Everything else" if no steps are left. If it is already fixed on a branch (`git log --all --grep="known issue [0-9]" --not origin/master`), stop and tell the user to merge that first, because later steps can build on it. Add others if they have the same cause or are in the same functions. How many is up to you.
   - **A design review** isn't work for this skill. Stop, and tell the user to start `/design-review` with its number.
3. `git switch -c fix/<short-name>`.

## 2. Understand the problem

1. Read the issue, the ones that the plan says it solves, everything they name, and the code. Line numbers and code may have moved. Find definitions, callers and types with the LSP tool (load it with ToolSearch), so you miss no caller.
2. Show that the problem is real, with a failing test if you can. If it isn't there any more, stop and say so.
3. List what a solution must survive here: no connection, a slow one, a server or drive that is gone or says nothing, a lock or crash halfway, a computer that has slept, two actions or devices at once, another system.
4. If code will be replaced, list what the old code does that is easy to miss: retries, limits, fallbacks, clean-up, error texts. Its tests show a part of it.
5. Look for open issues with the same cause.

## 3. Choose the design with the user

1. Think of three designs that really differ. The suggested fix in the issue is only a first guess. If there are fewer real choices, say so instead of inventing one.
2. Test each one against your lists from step 2, and against the decisions in `docs/architecture-decisions/` and the open issues that will change the same code.
3. **Try what the designs depend on** before you show them. Where one only works if a library, tool, system or service behaves in a certain way, try that with a small throwaway test, also if the docs promise it, and remove it afterwards. Say what you couldn't try.
4. Show the user, in plain words: the problem, why you chose this issue if they didn't, each design with its weak points and price, and which one you recommend. Say if the best one goes against a decision, or leaves the cause of another issue in place. Also say what the old code does that will go, and why. Limits and retries are a part of the design, not details for later.
5. If it is too much for one session, split it into parts that each work on their own, and do the first one.

**Wait for the user's choice before you build.**

## 4. Build

With several issues, do them one at a time, the most important first. If one that you added yourself is bigger than it looked, leave it in the list and say so.

**Don't build a temporary fix that another known issue will make unnecessary.** If the planned solution clearly removes the problem, write what you learned in that issue instead. There are two exceptions, and then the smallest safe fix is enough:

- this change causes the problem or makes it worse
- it can lose files or let the wrong person in, and there can be a release before that step

1. **Tests first.** See them fail for the right reason. Use the first type that can show the problem, because the later ones are slower and need more setup:
   - a unit test
   - a scenario test, for a whole flow in the backend (`add-scenario-test`)
   - a test on a real cloud, if a mock can't show the problem (`add-scenario-test`)
   - an e2e test, if only the window can show it (`add-e2e-test`)
2. **The riskiest part first**, if other code will use it. Test it, and review its files (step 6, "some files"), before the rest uses it.
3. **Fix the cause**, and look for the same mistake in other places. Only delete a test if the user has agreed in step 3 that what it checks goes.
4. **Run all tests.** If the window is affected, also run e2e, and look at the result with `run-app`.

## 5. Judge the design

Do this before the review, while changing it is still cheap. Read the whole diff:

- Would you choose this design again, now that you know the code?
- Is anything in it that the problem doesn't need?
- Does it fit the rest of the app?
- What do you trust least? Test that, or try it in the app.

If you now see a better design, go back to step 3.

## 6. Review

Codex does the review, so that another model reads the code. Run it in the background, and write the findings to a file outside the repo:

```
codex exec --sandbox read-only review <target> -m gpt-6.3-astra -c model_reasoning_effort=<effort> -o <file>
```

| Review | `<target>` | `<effort>` |
|---|---|---|
| Full | `--uncommitted` | `high` |
| Some files | `"Review the uncommitted changes in <paths> for bugs."` | `high` |
| After small fixes | the same | `medium` |

If Codex fails or has reached its limit, tell the user, and use `/code-review high` instead (`medium` after small fixes). Never skip the review.

Check each finding against the code, and sort them before you fix anything:

1. **Group it by cause.** If three findings have the same cause, the design of that part is wrong. Go back to step 3 with it, instead of fixing them one by one.
2. **Fix** what is real, important and part of this issue, with a test for each.
3. **Everything else** goes in `docs/known-issues.md`, by the rules at its top. The repo is public, so those also say where a security hole goes. What a later step replaces goes in the text of that step, see step 4.

If a fix changed how something works, review again, but only the files that changed ("after small fixes"). A full review is only needed again after a new design. Stop when a review finds nothing important.

**Also go back to step 3** if the same part needs a second correction, or if a third review still finds real problems.

## 7. Hand over

1. **The plan:** update `docs/known-issues.md` by the rules at its top. Remove what is fixed, give new issues their place, and check if the steps that are left still have the best order.
2. **Other docs:** correct what the change made wrong, and add a line to `CHANGELOG.md` if users would notice it.
3. Run all tests once more if any code changed since the last run.
4. Leave the changes uncommitted, and suggest a commit message. It ends with `Fixes known issue N.` or `Part of known issue N.` for each issue, so the fix can be found by its number.

Finish with a short report:

- what was wrong, how it's fixed, and which test proves it
- if you would choose this design again, and its weakest point. Be honest: the user shouldn't have to ask.
- what you couldn't test
- which issues you added or moved, and why
- the command to start next

## If the issue is a trial

Follow its text instead of steps 4 to 6. Its code is thrown away, so it needs no review. Write the result in the decision, under "Result of the trial". If the design doesn't work, stop: the user chooses again.
