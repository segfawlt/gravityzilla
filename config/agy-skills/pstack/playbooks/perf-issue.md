# Perf Issue Playbook

**Tie every change to a vetted measurement — never optimize by reading source alone.**

1. **Capture & vet baseline:** Measure the real workload on the matching surface and vet the baseline against all 7 questions in `~/.agents/skills/benchmark-checklist/SKILL.md` (limiter/"why not double?", release/production tuning, physical limits, zero errors, `>= 5` interleaved runs median/spread, end-to-end user share, work inside timed region).
2. **Order hypotheses by the 7 performance mantras (cheapest win first):**
   1. *Don't do it* (drop unused work).
   2. *Do it, but don't do it again* (memoize/dedup).
   3. *Do it less* (batch/coalesce/throttle).
   4. *Do it later* (lazy/defer off critical path).
   5. *Do it when they're not looking* (idle/background precompute).
   6. *Do it concurrently* (parallelize independent I/O or cores).
   7. *Do it cheaper* (tighter algorithm/allocation).
   Stop as soon as an earlier mantra hits the target.
3. **Implement & measure one unit at a time (`principle-sequence-verifiable-units`):**
   - Run `~/.agents/skills/architect/SKILL.md` if crossing module boundaries; delegate scoped implementation to `poteto-agent` if multi-file.
   - Interleave before/after runs (`A, B, A, B...`) and revert any change whose gain sits inside run-to-run noise.
4. **Report:** Verdict (`faster | no measurable difference | inconclusive`), baseline → post-fix median, run count, spread, and profiler-backed limiter (`Measured`). For iterative multi-step optimization loops, use `hillclimb.md`.
