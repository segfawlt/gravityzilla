#!/usr/bin/env node
// Standalone Stop hook for Margin outcomes.
import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { runOutcomeWorker, spawnOutcomeWorker } from '../lib/outcome-worker.mjs';
import { appDataDirs, brainDirOf, ID_RE, transcriptPath } from '../lib/paths.mjs';
import { isBtwPrompt, isBtwTranscript, readRows } from '../lib/transcript.mjs';

const STOP_OK = `${JSON.stringify({ decision: 'stop' })}\n`;

function resolveBrainFromPayload(payload, dirs = appDataDirs()) {
  const cid = String(payload?.conversationId || '').trim();
  if (cid && ID_RE.test(cid)) {
    const direct = brainDirOf(cid, dirs);
    if (direct) return direct;
  }
  const tp = String(payload?.transcriptPath || '').trim();
  if (tp) {
    const abs = resolve(tp);
    const candidate = resolve(dirname(abs), '..', '..');
    const roots = dirs.map((d) => `${resolve(d, 'brain')}/`);
    if (roots.some((r) => candidate.startsWith(r)) && existsSync(join(candidate, '.system_generated', 'logs'))) {
      return candidate;
    }
  }
  return null;
}

export function handleStopPayload(payload, dirs = appDataDirs()) {
  if (process.env.AGY_HOOK_INTERNAL === '1' || process.env.AGY_MARGIN_NO_OUTCOME_WORKER === '1') {
    return { decision: 'stop' };
  }
  if (!payload || typeof payload !== 'object') return { decision: 'stop' };
  if (payload.fullyIdle === false) return { decision: 'stop' };
  if (payload.terminationReason && payload.terminationReason !== 'NO_TOOL_CALL') {
    return { decision: 'stop' };
  }
  if (payload.parentConversationId || payload.isSubagent) return { decision: 'stop' };
  if (isBtwPrompt(payload.lastUserInput)) return { decision: 'stop' };

  const brain = resolveBrainFromPayload(payload, dirs);
  if (!brain || existsSync(join(brain, '.system_generated', 'parent.json'))) {
    return { decision: 'stop' };
  }
  const tp = transcriptPath(brain);
  const rows = readRows(tp);
  if (isBtwTranscript(rows, tp)) return { decision: 'stop' };

  if (process.env.AGY_MARGIN_LLM_WORKERS === '1') {
    spawnOutcomeWorker(brain);
  } else {
    runOutcomeWorker(brain);
  }
  return { decision: 'stop' };
}

function main() {
  try {
    const raw = readFileSync(0, 'utf8');
    const payload = raw.trim() ? JSON.parse(raw) : {};
    process.stdout.write(`${JSON.stringify(handleStopPayload(payload))}\n`);
  } catch {
    process.stdout.write(STOP_OK);
  }
}

function isMain() {
  if (!process.argv[1]) return false;
  try {
    return fileURLToPath(import.meta.url) === realpathSync(process.argv[1]);
  } catch {
    return false;
  }
}

if (isMain()) {
  main();
}
