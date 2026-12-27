---
name: benchmark-checklist
description: "Vet any performance, latency, throughput, or speedup number against 7 empirical checks (limiter, tuned parity, physical limits, error count, interleaved median/range, E2E share, work inside timed region) before trusting or reporting it."
disable-slash-command: true
---

# Benchmark Checklist (`benchmark-checklist`)

Answer every question from an actual run (`Measured`), never code reading alone. For a quick single-run ballpark explicitly requested as a rough check, still verify Questions **4** and **7** and label it `1-run ballpark`.

## Pre-Flight

- Write down the exact claim under test (e.g., `"index lookup p50 drops 35% on 50k rows"`).
- Inspect the benchmark script to see what lies inside vs outside the timer, and check host load (`uptime`, `nproc`); interleave runs if background load cannot be quieted.

## The 7 Mandatory Questions

1. **Why not double? (Name the limiter):** Profile in a separate un-reported run (`perf`, `py-spy`, `node --cpu-prof`, `pidstat`, `strace -c`) and map the bottleneck to source (or to a saturated load generator).
2. **Was every side tuned identically?** Release builds, production flags, warm/cold cache parity, identical batch/pool/index config, same dataset. Comparing tuned code against untuned defaults invalidates the winner pick.
3. **Does it violate physical/Amdahl limits?** Check bytes/sec vs disk/memory/network ceilings and time saved vs the share of runtime the touched code actually consumed. Super-physical wins indicate cached, skipped, or broken work.
4. **Did either side error?** Count non-zero exits, rejected requests, and wrong outputs explicitly (fast failures fake speedups; retries fake regressions).
5. **Does it reproduce interleaved?** Run `>= 5` alternating pairs (`A, B, A, B...`) and report **median + min..max range**. Any delta smaller than run-to-run spread is **`no measurable difference`**.
6. **Does it matter end-to-end?** Measure the user-facing path alongside microbenchmarks and state the micro path's share of total latency.
7. **Did the work happen inside the timed region?** Verify rows written, bytes parsed, or promises awaited *before* the clock stops (guarding against lazy iterators, unawaited async, and dead-code elimination).

## Verdict Contract

Report **`faster | slower | no measurable difference | inconclusive`** with unit, run count, median, range, and profiler-backed limiter (mark `inconclusive` whenever Questions 1, 2, 4, or 7 lack proof).
