---
description: Fix issues from docs/known-issues.md, from a failing test to uncommitted changes that are ready to read. Without a number, it picks the most important one.
argument-hint: "[number] [number]"
disable-model-invocation: true
---

# Fix issue

Numbers: "$ARGUMENTS"

With numbers, fix those and no others. Without, choose first.

## Choose (only without a number)

1. **Check what is already being fixed.** Stop if there are uncommitted changes: they may be a fix that the user hasn't read yet. Run `git fetch`, and read the list with `git show origin/master:docs/known-issues.md`. Fixes that aren't merged yet show up in `git log --all --grep="known issue [0-9]" --not origin/master`. Leave those issues out.
2. **Take the first one in the overview**, which is sorted by importance. Skip an issue if:
   - it says that another issue must be fixed first, and that one is still in the list
   - a bigger change that the user has chosen will solve it
   - it waits for a review
3. **Look for issues to fix with it.** Read its code first. How many depends on its size:
   - **Large:** maybe fix it alone.
   - **Medium:** maybe fix it alone, unless the list says that a Small one belongs with it.
   - **Small:** add up to two other Small ones that have the same cause, are in the same functions, or belong with it according to the list. The same file isn't enough, because some files are very long.

   Depending on your judgement, added more is an option.
4. **Say what you chose** in a few lines: the issues, why they belong together, and which more important ones you skipped and why. Then go on without waiting for an answer.

## Fix

With more than one issue, do steps 4 and 5 for one at a time, the most important first. If an issue you added yourself turns out to be bigger than it looked, leave it in the list and say so.

1. **Understand it.** Read the issue in `docs/known-issues.md` and the code it names. Check that it's still true, because line numbers and code move. Stop and say so if it isn't. The suggested fix is a first guess. Think of the 3 best design options without it and which one you recommend, and compare them all.
   - **If the issue names a decision** (`docs/architecture-decisions/`), that design is already chosen before. Read it. If your design choices dont work with the decision, talk with the user about what should be done to come to the best solution.
   - **If other open issues have the same cause**, and your fix leaves that cause in place, say so and go on. Only stop if a design that is already chosen would throw your fix away.
   - **If the issue is a trial**, follow its text instead of steps 4 to 7: its code is thrown away, so it needs no review. Write the result in the decision, under "Result of the trial". If the design doesn't work, stop: the user chooses again.
2. **Plan with the user.** Now plan with the user to find the most optimal, simple, fitting, best solution to the issue. If a Large issue is too much for one session, the plan can split it into parts that each work on their own, and you do the first one. In step 8, change the issue to describe what is left instead of deleting it, and in step 10 write `Part of known issue N.`
3. **Branch** with `git switch --no-track -c fix/<short-name> origin/master`. Without `--no-track`, git links the branch to `master`, and the user's `git push` fails.
4. **Write the test first.** Start from the issue's "Test" line. Use `add-scenario-test` for a whole flow. Run it and see it fail for the right reason.
5. **Fix the cause**, and look for the same mistake in other places.
6. **Check it.** Run all tests and clippy. If the window is affected, also run e2e and look at the result with `run-app`.
7. **Review it** with `/code-review`. Fix what is a part of this issue/is real/is important. if it is small or rare cases that can happen, it might be better to just add it as a new issue but this will be up to your judgement. Those fixes are new code that nobody has reviewed: test them like the rest (steps 4 to 6), and review again if they changed how something works. Stop when a review finds nothing real. If the third one still does, stop fixing: the design may be wrong. Look for one cause behind the findings, and show the user the options: go on, or a different design.
8. **Update the docs.** Delete the issue from `docs/known-issues.md`, both the section and the line in the overview, and leave the other numbers as they are. Correct the rules and pages that mention it. If users would notice the fix, add a line to `CHANGELOG.md` under "Unreleased".

   If the work showed that another issue is more or less important than its place in the overview in `docs/known-issues.md`, or that its size or "How sure" is wrong, correct that. Move only issues that you learned something new about, and never while choosing. Name each move and the reason at the end.
9. **Ask yourself if you are satisfied.** Read the whole diff once more, and be honest:
   - What do you trust least? "It should work" isn't a test: write one, or try it in the app.
   - Is there a test for each problem you fixed, also for those from the review?
   - What does the change make worse, or do in cases the issue doesn't mention: no connection, a drive that is gone, a lock halfway, two things at once, another system?
   - Do the docs still fit the code after the last fix?

   Do something about each answer now, and take the time it needs. If that changes code, go back to step 6. The user shouldn't have to ask for it. What is outside the issue goes in `docs/known-issues.md`, with a new number.
10. **Leave the changes uncommitted** on the branch. Don't commit, push or open a pull request: the user reads the changes first and does all three. Suggest a commit message that ends with a line `Fixes known issue N.` for each issue, so the fix can be found by its number.

Finish with what was wrong, how it's fixed, which test proves it, what you couldn't test, and what you are still unsure about.
