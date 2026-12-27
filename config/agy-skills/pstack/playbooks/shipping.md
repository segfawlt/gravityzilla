# Shipping Playbook (Stacked GitHub PRs)

*(Note: For merging local `.worktrees/<slug>` branches into `main` via `git-wt-sync`, use `/ship` (`~/.agents/skills/ship/SKILL.md`) instead. Use this playbook when landing stacked remote GitHub PRs.)*

**Verify each PR independently via a non-author verifier and land only the contiguous verified stack bottom-up.**

1. **Independent live verification per PR:** Spawn one cold non-author verifier (`poteto-agent` / `run_workflow` `workspace="branch"`) per open PR in the stack to drive the change on the real artifact (`verify-<app>`, CLI, browser) and record `PASS`, `PASS+NOTES`, or `FAIL` against its head SHA. Green CI and bot approvals never substitute for live verification.
2. **Compute the contiguous verified ceiling:** Walk upward from the lowest unmerged PR and stop before the first PR lacking `PASS` / `PASS+NOTES`. Verified PRs sitting above an unverified gap wait.
3. **Check `git patch-id` stability across rebases:** Before trusting an earlier verdict after a parent merge/restack, compare `git patch-id` at the verdict SHA vs current head; rerun live verification whenever runtime behavior or non-test/non-doc paths drifted.
4. **Land bottom-up one PR at a time:**
   - Merge the lowest verified PR (`gh pr merge <pr> --squash`), then verify `gh pr view <pr> --json state,mergedAt,baseRefName` actually reads `MERGED` into trunk (merge-queue enqueue != merged).
   - Retarget the immediate child PR to trunk (`gh pr edit <child> --base <trunk>`), rebase onto trunk, push with `--force-with-lease`, re-check `patch-id` + CI, and repeat up to the verified ceiling.
5. **Report:** Verified stack run & ceiling, per-PR verifier verdict + SHA, merged PRs confirmed on trunk, and next blocker if stopped early.
