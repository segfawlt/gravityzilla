---
name: ketchup
description: "Plain-English read-only catch-up (/ketchup) summarizing what changed since your last message, visual proof captured, and concrete decision calls waiting on you."
---

# Ketchup (`/ketchup`)

Catch the user up on everything that changed in this session since the **last human message before `/ketchup`**, and lay out every decision waiting on them so they can decide from this reply alone. Treat background task notifications and subagent messages as agent activity, not user messages.

## 1. Read-Only Gathering

- Mutate zero files, start no servers/jobs, and post nothing externally.
- Collect work completed since the user's prior turn, subagent/task outcomes, and live `git status` / `gh pr view` / CI states touched by this chat. Re-verify any count or metric against live state before citing it.
- Separate **calls only the user can make** (product tradeoffs, destructive ops, merge approvals, missing credentials/access) from remaining reversible work you can finish yourself. Never invent fake action items.

## 2. Plain-Spoken Brief Contract

- **Opening verdict (1 sentence):** State immediately what waits on the user, or say nothing waits on them.
- **Visuals first (when applicable):** Link or embed any real screenshots/recordings captured during the work, or draw a small Mermaid diagram (`<= 6` nodes, `<= 8` plain words per node) when a dependency chain, PR stack, or state flow lands faster visually than in prose. Never draw disconnected boxes or duplicate table facts.
- **What happened (`< 100` words, plain human language):**
  - One crisp bullet per goal: what changed for users and whether it is done, running, blocked, or unverified (e.g., *"Login retries now survive token refresh; live CLI check passed"* — skip commit hashes, internal file paths, and tool names in visible prose unless required to act).
  - Note in one line any remaining reversible step you can still run yourself.
- **Calls waiting on you (full detail, ~30 words per item, riskiest first):**
  - State the exact decision (`merge`, `approve`, `pick A vs B`), **your recommended pick**, what it changes for users, the evidence behind your pick, and concrete risk (even when low). Put file/SHA citations inside collapsed `Tech proof` if helpful.
