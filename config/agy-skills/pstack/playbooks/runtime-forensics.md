# Runtime Forensics Playbook

**Diagnose a live running process from captured runtime signals rather than source speculation.** Deliverable is a proven diagnosis (no fix unless requested).

1. **Capture live signal before restarting:** Collect a real runtime artifact from the misbehaving process (`/proc/<pid>/{stack,fd,status}`, `py-spy` / `perf` / `node --cpu-prof` CPU profile for hangs/spins, heap snapshot for leaks, `strace -c` / `lsof` / `ss` for descriptor/socket stalls, or browser CDP performance/console trace) before bouncing the service. Once captured offline, analyze bulky dumps with `trace-forensics.md`.
2. **Reduce outside main context (`principle-guard-the-context-window`):** Parse bulky traces or snapshots via a script or `research` subagent to isolate the hot stack frame, retainer chain, or tight wakeup loop.
3. **Confirm mechanism live:** Verify the suspected trigger via targeted non-destructive probe or toggle before concluding.
4. **Map to exact source (`file:line` & symbol)** and report signal captured, reduced smoking gun, verification evidence (`Observed`), and artifact path. Hand off to `bug-fix.md` or `perf-issue.md` if the user asks to fix it.
