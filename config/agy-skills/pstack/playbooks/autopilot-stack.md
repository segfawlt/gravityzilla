# Autopilot-Stack Playbook

**Build and independently verify a queue or dependent stack of PRs overnight, stopping at verified-and-green without merging.**

1. Follow `autopilot-full.md` Steps 1–3, **omitting Step 4's merge**: stop each PR once its cold non-author verifier records `PASS` / `PASS+NOTES` on the current head SHA and CI is green.
2. **Stack only on real code dependencies:** Independent items branch directly off trunk; dependent items branch off their immediate parent PR (`opening-a-pr.md`). When a lower PR updates, restack children and preserve prior verdicts only where `git patch-id` and runtime targets stay unchanged.
3. **Freeze after handoff:** Push no further commits after reporting the verified PR queue via `/ketchup` until the user reviews and approves landing (`shipping.md` or `/ship`).
