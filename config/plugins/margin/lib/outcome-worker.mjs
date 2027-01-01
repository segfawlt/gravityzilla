#!/usr/bin/env node
// Detached background worker classifying finished-turn Outcomes via Flash.
import { spawn } from 'node:child_process';
import { existsSync, realpathSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { DEFAULT_MODEL, runEphemeralAgyPrompt } from './agy-worker.mjs';
import { readIntent } from './intent.mjs';
import {
  buildHeuristicOutcome,
  buildOutcomePrompt,
  extractTurnExecution,
  isOutcomeRunning,
  mergeOutcome,
  parseOutcomeReply,
  readOutcomeState,
  writeOutcomeState,
} from './outcome.mjs';
import { intentPath, outcomePath, topicsPath, transcriptPath } from './paths.mjs';
import { readTopicsState, upsertDeterministicTopics, writeTopicsState } from './topics.mjs';
import { isMarginToolCall, readRows, resolveTurnSteps, summarize, toolCalls } from './transcript.mjs';

function syncTopicsIfStale(brain, rows, userStep) {
  if (!brain || process.env.AGY_MARGIN_NO_TOPICS_WORKER === '1') return;
  try {
    const tFile = topicsPath(brain);
    const prevTopics = readTopicsState(tFile);
    if (prevTopics && prevTopics.askUserStep >= userStep) return;
    const storedIntent = readIntent(intentPath(brain));
    const freshWants = storedIntent && storedIntent.userStep === userStep && storedIntent.wants ? storedIntent.wants : '';
    const nextTopics = upsertDeterministicTopics(prevTopics, rows, { wants: freshWants });
    if (nextTopics) writeTopicsState(tFile, nextTopics);
  } catch {
    // Topic sync is best-effort.
  }
}

function writeDeterministicOutcome(brain, oFile, facts, exec, now) {
  const storedIntent = readIntent(intentPath(brain));
  const freshIntent = storedIntent && storedIntent.userStep === facts.userStep ? storedIntent : null;
  const steps = resolveTurnSteps(facts.turnRows, freshIntent);
  const heuristic = buildHeuristicOutcome(exec, { take: freshIntent?.take, steps });
  const merged = mergeOutcome({ heuristic, stored: null, userStep: facts.userStep, finalStep: exec.finalStep, exec, now });
  writeOutcomeState(oFile, {
    userStep: facts.userStep,
    finalStep: exec.finalStep,
    kind: merged.kind,
    mark: merged.mark,
    label: merged.label,
    summary: merged.summary,
    items: merged.items,
    evidence: merged.evidence,
    verifyState: merged.verifyState,
    hasFollowUpPause: Boolean(merged.hasFollowUpPause ?? (merged.kind === 'next_step' || merged.kind === 'needs_input')),
    running: false,
    failed: false,
    targetUserStep: facts.userStep,
    targetFinalStep: exec.finalStep,
    startedAtMs: 0,
    updatedAt: new Date(now).toISOString(),
  });
}

/** Return true when `turnRows` invoked at least one non-Margin work tool. */
export function turnHasWorkTools(turnRows) {
  if (!Array.isArray(turnRows)) return false;
  for (const r of turnRows) {
    if (r?.type !== 'PLANNER_RESPONSE') continue;
    for (const c of toolCalls(r)) {
      if (!isMarginToolCall(c?.name, c?.args)) return true;
    }
  }
  return false;
}

/**
 * Spawn a detached worker to refine `outcome.json` for a completed turn.
 * Returns `true` if a worker was launched, `false` if skipped/already done/running/disabled.
 */
export function spawnOutcomeWorker(brain, now = Date.now()) {
  if (!brain || process.env.AGY_MARGIN_NO_OUTCOME_WORKER === '1') return false;
  const tp = transcriptPath(brain);
  if (!existsSync(tp)) return false;

  const rows = readRows(tp);
  const facts = summarize(rows, now);
  if (facts.status !== 'done') return false;

  const exec = extractTurnExecution(facts.turnRows, { brain });
  if (exec.finalStep < 0 || !exec.finalReply.trim()) return false;
  if (!turnHasWorkTools(facts.turnRows) && !exec.unresolvedErrors) {
    syncTopicsIfStale(brain, rows, facts.userStep);
    return false;
  }

  const oFile = outcomePath(brain);
  const prev = readOutcomeState(oFile);
  if (prev && prev.userStep === facts.userStep && prev.finalStep === exec.finalStep && !isOutcomeRunning(prev, now)) {
    return false;
  }
  if (process.env.AGY_MARGIN_LLM_WORKERS !== '1') {
    syncTopicsIfStale(brain, rows, facts.userStep);
    try {
      writeDeterministicOutcome(brain, oFile, facts, exec, now);
      return true;
    } catch {
      return false;
    }
  }
  if (
    isOutcomeRunning(prev, now) &&
    prev.targetUserStep === facts.userStep &&
    prev.targetFinalStep === exec.finalStep
  ) {
    return false;
  }

  try {
    writeOutcomeState(oFile, {
      ...(prev || {}),
      running: true,
      failed: false,
      targetUserStep: facts.userStep,
      targetFinalStep: exec.finalStep,
      startedAtMs: now,
      updatedAt: new Date(now).toISOString(),
    });
  } catch {
    return false;
  }

  try {
    const selfPath = fileURLToPath(import.meta.url);
    const child = spawn(process.execPath, [selfPath, '--worker', '--brain', brain], {
      detached: true,
      stdio: 'ignore',
      env: { ...process.env, AGY_HOOK_INTERNAL: '1' },
    });
    child.unref();
    return true;
  } catch {
    try {
      writeOutcomeState(oFile, {
        userStep: facts.userStep,
        finalStep: exec.finalStep,
        kind: '',
        label: '',
        summary: '',
        items: [],
        running: false,
        failed: true,
        targetUserStep: facts.userStep,
        targetFinalStep: exec.finalStep,
        startedAtMs: 0,
        updatedAt: new Date(now).toISOString(),
      });
    } catch {
      // ignore
    }
    return false;
  }
}

/** Run the outcome classifier synchronously for `brain` (used by `--worker` CLI). */
export function runOutcomeWorker(brain, { preMarked = false } = {}) {
  if (!brain || process.env.AGY_MARGIN_NO_OUTCOME_WORKER === '1') return { ok: false, skipped: true };
  const tp = transcriptPath(brain);
  const oFile = outcomePath(brain);
  if (!existsSync(tp)) return { ok: false, skipped: true };

  const now = Date.now();
  const rows = readRows(tp);
  const facts = summarize(rows, now);
  if (facts.status !== 'done') return { ok: false, skipped: true };

  const exec = extractTurnExecution(facts.turnRows, { brain });
  if (exec.finalStep < 0 || !exec.finalReply.trim()) return { ok: false, skipped: true };
  if (!turnHasWorkTools(facts.turnRows) && !exec.unresolvedErrors) {
    syncTopicsIfStale(brain, rows, facts.userStep);
    return { ok: true, skipped: true };
  }

  const prev = readOutcomeState(oFile);
  if (prev && prev.userStep === facts.userStep && prev.finalStep === exec.finalStep && !isOutcomeRunning(prev, now)) {
    return { ok: true, skipped: true };
  }
  if (process.env.AGY_MARGIN_LLM_WORKERS !== '1') {
    syncTopicsIfStale(brain, rows, facts.userStep);
    try {
      writeDeterministicOutcome(brain, oFile, facts, exec, now);
      return { ok: true, error: '' };
    } catch (e) {
      return { ok: false, error: e?.message || 'write_failed' };
    }
  }
  if (
    !preMarked &&
    isOutcomeRunning(prev, now) &&
    prev.targetUserStep === facts.userStep &&
    prev.targetFinalStep === exec.finalStep
  ) {
    return { ok: true, skipped: true };
  }

  if (!preMarked) {
    writeOutcomeState(oFile, {
      ...(prev || {}),
      running: true,
      failed: false,
      targetUserStep: facts.userStep,
      targetFinalStep: exec.finalStep,
      startedAtMs: now,
      updatedAt: new Date(now).toISOString(),
    });
  }

  const storedIntent = readIntent(intentPath(brain));
  const freshIntent = storedIntent && storedIntent.userStep === facts.userStep ? storedIntent : null;
  const steps = resolveTurnSteps(facts.turnRows, freshIntent);
  const prompt = buildOutcomePrompt({
    ask: facts.ask,
    wants: freshIntent?.wants || '',
    steps,
    exec,
  });

  const res = runEphemeralAgyPrompt({
    prompt,
    guard: 'Do NOT call any tools, read files, or run commands. Reply ONLY with STATUS, LABEL, SUMMARY, and optional "- " lines.',
    model: process.env.AGY_MARGIN_OUTCOME_MODEL || DEFAULT_MODEL,
    logPrefix: 'agy-margin-outcome',
    timeoutSec: 40,
  });

  const parsed = res.ok ? parseOutcomeReply(res.rawText) : { ok: false };
  const merged = parsed.ok
    ? mergeOutcome({
        heuristic: {
          kind: parsed.kind,
          label: parsed.label,
          summary: parsed.summary,
          items: parsed.items,
        },
        stored: {
          userStep: facts.userStep,
          finalStep: exec.finalStep,
          kind: parsed.kind,
          label: parsed.label,
          summary: parsed.summary,
          items: parsed.items,
        },
        userStep: facts.userStep,
        finalStep: exec.finalStep,
        exec,
        now: Date.now(),
      })
    : null;
  const doneIso = new Date().toISOString();
  writeOutcomeState(oFile, {
    userStep: facts.userStep,
    finalStep: exec.finalStep,
    kind: merged ? merged.kind : '',
    label: merged ? merged.label : '',
    summary: merged ? merged.summary : '',
    items: merged ? merged.items : [],
    running: false,
    failed: !parsed.ok,
    targetUserStep: facts.userStep,
    targetFinalStep: exec.finalStep,
    startedAtMs: 0,
    updatedAt: doneIso,
  });

  return { ok: parsed.ok, error: res.error || '' };
}

function main() {
  const args = process.argv.slice(2);
  let brain = '';
  let preMarked = false;
  let spawnMode = false;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--brain' && args[i + 1]) brain = args[++i];
    else if (args[i] === '--worker') preMarked = true;
    else if (args[i] === '--spawn') spawnMode = true;
  }
  if (!brain) {
    process.stderr.write('usage: outcome-worker.mjs --brain <dir> [--worker|--spawn]\n');
    process.exit(1);
  }
  const absBrain = resolve(brain);
  if (spawnMode) {
    spawnOutcomeWorker(absBrain);
    return;
  }
  runOutcomeWorker(absBrain, { preMarked });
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
