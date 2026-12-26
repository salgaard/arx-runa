---
description: Fix a numbered issue from docs/known-issues.md, from a failing test to uncommitted changes that are ready to read.
argument-hint: "<number> [number]"
disable-model-invocation: true
---

# Fix issue $ARGUMENTS

1. **Understand it.** Read the issue in `docs/known-issues.md` and the code it names. Check that it's still true, because line numbers and code move. Stop and say so if it isn't.
2. **Decide if you must ask.** Show a short plan and wait for a yes if the size is Large, or if the fix changes the security design, what users see or the vault format. Otherwise go on.
3. **Branch** from `origin/master`: `fix/<short-name>`.
4. **Write the test first.** Start from the issue's "Test" line. Use `add-scenario-test` for a whole flow. Run it and see it fail for the right reason.
5. **Fix the cause**, and look for the same mistake in other places.
6. **Check it.** Run all tests and clippy. If the window is affected, also run e2e and look at the result with `run-app`.
7. **Review it** with `/code-review`, and fix what is real.
8. **Update the docs.** Delete the issue from `docs/known-issues.md`, both the section and the line in the overview, and leave the other numbers as they are. Correct the rules and pages that mention it.
9. **Leave the changes uncommitted** on the branch. Don't commit, push or open a pull request: the user reads the changes first and does all three. Suggest a commit message that ends with a line `Fixes known issue N.` for each issue, so the fix can be found by its number.

Finish with what was wrong, how it's fixed, which test proves it, and anything you couldn't test.
