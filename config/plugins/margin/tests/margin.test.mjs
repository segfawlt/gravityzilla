import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { applyNow, enrichTake, merge, readIntent, readTake, TAKE_MARKS } from '../lib/intent.mjs';
import {
  buildHeuristicOutcome,
  buildOutcomePrompt,
  extractTurnExecution,
  isOutcomeRunning,
  mergeOutcome,
  parseOutcomeReply,
} from '../lib/outcome.mjs';
import { runOutcomeWorker, spawnOutcomeWorker, turnHasWorkTools } from '../lib/outcome-worker.mjs';
import { brainDirOf, intentPath, newestConversation, outcomePath, topicsPath, transcriptFullPath } from '../lib/paths.mjs';
import {
  applyTopicsReply,
  buildTopicsPrompt,
  clearSkillDescriptionCache,
  dedupeAdjacentTopics,
  extractUserPrompts,
  extractUserPromptsWithSteps,
  formatTopicPrompt,
  isTopicsRunning,
  keptTopics,
  MERGE_TO,
  OVERVIEW_CAP,
  parseAsk,
  parseSummary,
  parseTopics,
  TOPIC_RULE,
  writeTopicsState,
} from '../lib/topics.mjs';
import { bashPaths, computeContext, extractNativeSteps, resolveTurnSteps, stripUserText, summarize } from '../lib/transcript.mjs';
import { handleCall } from '../mcp/server.mjs';
import { handleStopPayload } from '../scripts/stop-hook.mjs';
import { checkpoint, CONV, generic, makeBrain, planner, user } from './fixtures.mjs';

process.env.AGY_MARGIN_NO_TOPICS_WORKER = '1';
process.env.AGY_MARGIN_NO_OUTCOME_WORKER = '1';

const T0 = '2026-01-01T10:00:00Z';
const T1 = '2026-01-01T10:00:30Z';
const T2 = '2026-01-01T10:01:00Z';
const at = (iso) => Date.parse(iso);

test('stripUserText keeps only the request body', () => {
  assert.equal(stripUserText('<USER_REQUEST>\nhello\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>'), 'hello');
});

test('status: planning, working, done, stopped', () => {
  const u = user(0, 'do it', T0);
  assert.equal(summarize([u], at(T0) + 1000).status, 'planning');
  const working = [u, planner(1, [['read_file', { Path: '"/a/b.txt"' }]], T0), generic(2, T0)];
  const s = summarize(working, at(T0) + 5000);
  assert.equal(s.status, 'working');
  assert.deepEqual(s.used, { files: 1 });
  assert.deepEqual(s.files, ['/a/b.txt']);
  assert.equal(summarize([...working, planner(3, [], T1)], at(T1) + 1000).status, 'done');
  assert.equal(summarize(working, at(T0) + 6 * 60_000).status, 'stopped');
  assert.equal(summarize([u, planner(1, [['run_command', {}]], T0), generic(2, T0, 'ERROR')], at(T0) + 90_000).status, 'stopped');
});

test('only the latest turn counts, and margin_intent / call_mcp_tool(margin) calls are not work', () => {
  const rows = [
    user(0, 'old', T0), planner(1, [['run_command', {}]], T0), planner(2, [], T0),
    user(3, 'new', T1), planner(4, [
      ['margin_intent', {}],
      ['call_mcp_tool', { ServerName: '"margin_margin"', ToolName: '"margin_intent"', Arguments: '{}' }],
      ['search_web', { query: '"sqlite wal"' }],
    ], T1),
  ];
  const s = summarize(rows, at(T1) + 1000);
  assert.equal(s.ask, 'new');
  assert.deepEqual(s.used, { web: 1 });
  assert.equal(s.turnTools, 1);
  assert.equal(s.userStep, 3);
});

test('merge & TAKE marks: strict readTake, optional why, 1-based now, prevAnswered, and new turn reset', () => {
  assert.deepEqual(TAKE_MARKS, { fine: '✓', concern: '!', against: '✗', unsure: '?' });
  assert.deepEqual(readTake({ stance: 'fine', label: 'small fix' }), {
    stance: 'fine',
    label: 'small fix',
    why: '',
    mark: '✓',
  });
  assert.equal(enrichTake({ stance: 'fine', label: 'clear', why: 'ok' }).mark, '✓');
  assert.equal(enrichTake({ stance: 'concern', label: 'risky', why: 'watch out' }).mark, '!');
  assert.equal(enrichTake({ stance: 'against', label: 'data loss', why: 'drops db' }).mark, '✗');
  assert.equal(enrichTake({ stance: 'unsure', label: 'needs repro', why: 'check logs' }).mark, '?');
  assert.equal(readTake({ stance: 'bogus', label: 'clear' }), null);
  assert.equal(readTake({ stance: 'fine', label: '   ' }), null);
  assert.equal(readTake(null), null);

  // 1-based now: now=1 activates step 1, now=2 activates step 2, now=3 activates step 3
  const a = merge(null, {
    wants: 'w',
    take: { stance: 'concern', label: 'x'.repeat(40), why: 'y'.repeat(120) },
    steps: [{ text: 'a', agents: ['scout'] }, 'b', 'c'],
    now: 1,
  }, 5);
  assert.equal(a.take.label.length, 16);
  assert.equal(a.take.why.length, 60);
  assert.equal(a.take.mark, '!');
  assert.deepEqual(a.steps[0].agents, ['scout']);
  assert.deepEqual(a.steps.map((s) => s.status), ['in_progress', 'pending', 'pending']);

  const b = merge(a, { now: 2 }, 5);
  assert.equal(b.wants, 'w');
  assert.deepEqual(b.steps.map((s) => s.status), ['completed', 'in_progress', 'pending']);

  const c = merge(b, { now: 3 }, 5);
  assert.deepEqual(c.steps.map((s) => s.status), ['completed', 'completed', 'in_progress']);

  // Invalid take preserves previous valid take from the same turn rather than synthesizing "? unsure"
  const kept = merge(c, { take: { stance: 'bogus', label: '', why: '' } }, 5);
  assert.equal(kept.take.stance, 'concern');
  assert.equal(kept.take.mark, '!');

  // 0-based now=0 is tolerated alongside fresh steps; standalone applyNow requires 1..steps.length
  const compat = merge(null, { wants: 'compat', steps: ['one', 'two'], now: 0 }, 5);
  assert.deepEqual(compat.steps.map((s) => s.status), ['in_progress', 'pending']);

  const pendingLast = [{ text: 'x', status: 'in_progress' }, { text: 'y', status: 'pending' }];
  assert.deepEqual(applyNow(pendingLast, 2).map((s) => s.status), ['completed', 'in_progress']);
  assert.deepEqual(applyNow(pendingLast, 0).map((s) => s.status), ['in_progress', 'pending']);
  assert.deepEqual(applyNow(pendingLast, 99).map((s) => s.status), ['in_progress', 'pending']);

  // prevAnswered preserves steps for bare { now } ping, but resets prior take when starting a new report
  const pingAfterAnswer = merge(b, { now: 3 }, 5, { prevAnswered: true });
  assert.equal(pingAfterAnswer.take.stance, 'concern');
  assert.deepEqual(pingAfterAnswer.steps.map((s) => s.status), ['completed', 'completed', 'in_progress']);
  const newReportAfterAnswer = merge(b, { wants: 'sub-task', steps: ['s1'] }, 5, { prevAnswered: true });
  assert.equal(newReportAfterAnswer.take, null);

  // New userStep resets cleanly and omits verdict
  const d = merge(c, { wants: 'next' }, 9);
  assert.deepEqual([d.steps, d.take, d.verdict], [[], null, undefined]);

  // Flattens multiline/extra-whitespace wants and keeps normal 160-char sentences untruncated
  const longWants = 'Refactor session auth validation cleanly without changing external routes or breaking any current callers. '.padEnd(160, 'x');
  const flatWants = merge(null, { wants: 'line one\n  line\t two\r\n  three' }, 10);
  assert.equal(flatWants.wants, 'line one line two three');
  assert.equal(merge(null, { wants: longWants }, 11).wants, longWants);
});

test('brainDirOf rejects path-traversal ids', () => {
  const home = mkdtempSync(join(tmpdir(), 'margin-'));
  const { dirs } = makeBrain(home, [user(0, 'x', T0)]);
  assert.equal(brainDirOf('../../etc', dirs), null);
  assert.equal(brainDirOf('abc', dirs), null);
  assert.ok(brainDirOf(CONV, dirs));
});

test('MCP call writes intent.json cleanly and resets across user turns', () => {
  const home = mkdtempSync(join(tmpdir(), 'margin-'));
  const { brain, dirs } = makeBrain(home, [
    user(0, 'first', T0),
    planner(1, [['read_file', { Path: '"/repo/a.js"' }]], T0),
    generic(2, T0),
  ]);
  const r = handleCall({
    conversation_id: CONV,
    wants: 'first thing',
    take: { stance: 'fine', label: 'clear', why: 'straightforward' },
    steps: ['step one', 'step two'],
    now: 1,
  }, dirs);
  assert.equal(r.ok, true);

  const saved = readIntent(intentPath(brain));
  assert.equal(saved.wants, 'first thing');
  assert.equal(saved.take.mark, '✓');
  assert.equal(saved.userStep, 0);
  assert.deepEqual(saved.steps.map((s) => s.status), ['in_progress', 'pending']);

  makeBrain(home, [
    user(0, 'first', T0),
    planner(1, [['read_file', { Path: '"/repo/a.js"' }]], T0),
    generic(2, T0),
    planner(3, [], T0),
    user(4, 'second', T1),
  ]);
  const r2 = handleCall({ conversation_id: CONV, wants: 'second thing', take: { stance: 'concern', label: 'check first' } }, dirs);
  assert.equal(r2.ok, true);
  const saved2 = readIntent(intentPath(brain));
  assert.equal(saved2.wants, 'second thing');
  assert.equal(saved2.take.mark, '!');
  assert.equal(saved2.userStep, 4);
  assert.deepEqual(saved2.steps, []);
});

test('context window: reported tokens, >32KB trailing tool output, CHECKPOINT compaction reset, and char/4 fallback', () => {
  const bigToolOutput = 'x'.repeat(60_000); // > 32 KB trailing tool output
  const modelTag = '<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Orchestrator (Carbon). No need to comment on this change if the user doesn\'t ask about it.\n</USER_SETTINGS_CHANGE>';
  const rows = [
    user(0, 'hello', T0, modelTag),
    planner(1, [['run_command', { CommandLine: '"ls"' }]], T0, 'DONE', {
      input_tokens: 40_000,
      cache_read_tokens: 130_000,
      output_tokens: 1_200,
    }),
    generic(2, T0, 'DONE', bigToolOutput),
    // Trailing error PLANNER_RESPONSE lacking token counts should not zero out context
    planner(3, [], T0, 'ERROR'),
  ];
  const reported = computeContext(rows);
  assert.equal(reported.source, 'reported');
  assert.equal(reported.tokens, 171_200);
  assert.equal(reported.inputTokens, 40_000);
  assert.equal(reported.cacheReadTokens, 130_000);
  assert.equal(reported.outputTokens, 1_200);
  assert.equal(reported.model, 'Orchestrator (Carbon)');
  assert.equal(reported.maxTokens, 1_000_000);
  assert.equal(reported.pct, 17);

  // Right after CHECKPOINT compaction before next PLANNER_RESPONSE: resets pre-checkpoint 171.2k bloat!
  const compacted = [
    ...rows,
    checkpoint(4, T1, { input_tokens: 175_000, output_tokens: 4_500 }),
    user(5, 'continue after compact', T1),
  ];
  const afterCpEst = computeContext(compacted);
  assert.equal(afterCpEst.source, 'estimated');
  assert.ok(afterCpEst.tokens >= 4_500 && afterCpEst.tokens < 6_000);

  // First PLANNER_RESPONSE after CHECKPOINT reports fresh post-compaction context
  const afterCpRep = computeContext([
    ...compacted,
    planner(6, [], T1, 'DONE', { model: 'claude-sonnet-5-5-medium', input_tokens: 18_000, cache_read_tokens: 2_000, output_tokens: 500 }),
  ]);
  assert.equal(afterCpRep.source, 'reported');
  assert.equal(afterCpRep.tokens, 20_500);
  assert.equal(afterCpRep.model, 'claude-sonnet-5-5-medium');
  assert.equal(afterCpRep.maxTokens, 200_000);
  assert.equal(afterCpRep.pct, 10);

  // Provider omits token counts completely -> Math.ceil(chars / 4) fallback
  const noTokens = computeContext([
    user(0, 'abcd'.repeat(100), T0),
    planner(1, [], T0, 'DONE', { content: 'efgh'.repeat(50) }),
  ]);
  assert.equal(noTokens.source, 'estimated');
  assert.ok(noTokens.tokens > 150);
});

test('bashPaths parses read-only shell paths with relative cwd and ~/ expansion', () => {
  assert.deepEqual(
    bashPaths('cd /repo && cat src/index.ts && head -n 20 ~/docs/learnings/gotcha.md && rg -n "TODO" lib/util.js > /dev/null', '/home/u'),
    ['/repo/src/index.ts', '/home/u/docs/learnings/gotcha.md', '/repo/lib/util.js'],
  );
});

test('MCP call rejects non-empty unknown or bad id without clobbering sibling, and missing dir records nothing', () => {
  const home = mkdtempSync(join(tmpdir(), 'margin-'));
  const { brain, dirs } = makeBrain(home, [user(0, 'x', T0)]);
  assert.equal(newestConversation(dirs), CONV);
  assert.equal(handleCall({ conversation_id: '../../x', wants: 'hi' }, dirs).ok, false);
  assert.equal(handleCall({ conversation_id: 'bbbbbbbb-1111-4222-8333-444455556666', wants: 'hi' }, dirs).ok, false);
  assert.equal(existsSync(intentPath(brain)), false);
  const empty = mkdtempSync(join(tmpdir(), 'margin-empty-'));
  assert.equal(handleCall({ conversation_id: CONV, wants: 'hi' }, [join(empty, 'x')]).ok, false);
  assert.deepEqual(readdirSync(empty), []);
});

test('margin handleCall and stop-hook skip /btw side chats and write deterministic outcome on NO_TOOL_CALL', () => {
  const home = mkdtempSync(join(tmpdir(), 'margin-btw-stop-'));
  const btwRows = [
    user(0, 'You are answering a read-only /btw side question while the main session runs.', T0),
    planner(1, [['read_file', { Path: '"/repo/a.rs"' }]], T0),
    generic(2, T0),
    planner(3, [], T1, 'DONE', { content: 'Answer.' }),
  ];
  const { brain: btwBrain, dirs: btwDirs } = makeBrain(home, btwRows, '11111111-1111-4222-8333-444455556666');

  const workRows = [
    user(0, 'Fix auth check', T0),
    planner(1, [['edit_file', { Path: '"/repo/auth.rs"' }]], T0),
    generic(2, T0),
    planner(3, [['ask_question', { questions: [] }]], T0),
    generic(4, T0),
    planner(5, [], T1, 'DONE', { content: 'Need your choice on token TTL.' }),
  ];
  const { brain: workBrain, dirs: workDirs } = makeBrain(home, workRows, '22222222-1111-4222-8333-444455556666');

  const quoteRows = [
    user(0, 'Fix parser quoting "read-only /btw side question" accurately', T0),
    planner(1, [['edit_file', { Path: '"/repo/parser.rs"' }]], T0),
    generic(2, T0),
    planner(3, [], T1, 'DONE', { content: 'Fixed quoting.' }),
  ];
  const { brain: quoteBrain } = makeBrain(home, quoteRows, '33333333-1111-4222-8333-444455556666');

  const outsideRoot = mkdtempSync(join(tmpdir(), 'margin-outside-'));
  const outsideBrain = join(outsideRoot, '44444444-1111-4222-8333-444455556666');
  mkdirSync(join(outsideBrain, '.system_generated', 'logs'), { recursive: true });
  writeFileSync(join(outsideBrain, '.system_generated', 'logs', 'transcript.jsonl'), workRows.map((r) => JSON.stringify(r)).join('\n') + '\n');

  const prevNoWorker = process.env.AGY_MARGIN_NO_OUTCOME_WORKER;
  const prevNoTopics = process.env.AGY_MARGIN_NO_TOPICS_WORKER;
  const prevLlm = process.env.AGY_MARGIN_LLM_WORKERS;
  delete process.env.AGY_MARGIN_NO_OUTCOME_WORKER;
  delete process.env.AGY_MARGIN_NO_TOPICS_WORKER;
  delete process.env.AGY_MARGIN_LLM_WORKERS;
  try {
    assert.equal(
      handleCall({ conversation_id: '11111111-1111-4222-8333-444455556666', wants: 'btw query', take: { stance: 'fine', label: 'clear' } }, btwDirs).ok,
      true,
    );
    assert.equal(existsSync(intentPath(btwBrain)), false);
    assert.equal(existsSync(topicsPath(btwBrain)), false);

    assert.deepEqual(
      handleStopPayload({
        conversationId: '11111111-1111-4222-8333-444455556666',
        transcriptPath: join(btwBrain, '.system_generated', 'logs', 'transcript.jsonl'),
        terminationReason: 'NO_TOOL_CALL',
        fullyIdle: true,
      }, btwDirs),
      { decision: 'stop' },
    );
    assert.equal(existsSync(outcomePath(btwBrain)), false);

    // Non-NO_TOOL_CALL (e.g. exit_plan_mode TERMINAL_STEP_TYPE) and subagents skip outcome write.
    assert.deepEqual(
      handleStopPayload({
        conversationId: '22222222-1111-4222-8333-444455556666',
        transcriptPath: join(workBrain, '.system_generated', 'logs', 'transcript.jsonl'),
        terminationReason: 'TERMINAL_STEP_TYPE',
        fullyIdle: true,
      }, workDirs),
      { decision: 'stop' },
    );
    assert.deepEqual(
      handleStopPayload({
        conversationId: '22222222-1111-4222-8333-444455556666',
        transcriptPath: join(workBrain, '.system_generated', 'logs', 'transcript.jsonl'),
        terminationReason: 'NO_TOOL_CALL',
        fullyIdle: true,
        isSubagent: true,
      }, workDirs),
      { decision: 'stop' },
    );
    assert.equal(existsSync(outcomePath(workBrain)), false);

    // Normal prompt quoting the /btw phrase is NOT skipped; outside brain dir IS rejected.
    assert.equal(
      handleStopPayload({
        conversationId: '33333333-1111-4222-8333-444455556666',
        transcriptPath: join(quoteBrain, '.system_generated', 'logs', 'transcript.jsonl'),
        terminationReason: 'NO_TOOL_CALL',
        fullyIdle: true,
        lastUserInput: 'Fix parser quoting "read-only /btw side question" accurately',
      }, workDirs).decision,
      'stop',
    );
    assert.equal(existsSync(outcomePath(quoteBrain)), true);
    assert.equal(
      handleStopPayload({
        conversationId: '44444444-1111-4222-8333-444455556666',
        transcriptPath: join(outsideBrain, '.system_generated', 'logs', 'transcript.jsonl'),
        terminationReason: 'NO_TOOL_CALL',
        fullyIdle: true,
      }, workDirs).decision,
      'stop',
    );
    assert.equal(existsSync(outcomePath(outsideBrain)), false);

    assert.deepEqual(
      handleStopPayload({
        conversationId: '22222222-1111-4222-8333-444455556666',
        transcriptPath: join(workBrain, '.system_generated', 'logs', 'transcript.jsonl'),
        terminationReason: 'NO_TOOL_CALL',
        fullyIdle: true,
      }, workDirs),
      { decision: 'stop' },
    );
    const outcome = JSON.parse(readFileSync(outcomePath(workBrain), 'utf8'));
    assert.equal(outcome.running, false);
    assert.equal(outcome.kind, 'needs_input');
    assert.equal(outcome.hasFollowUpPause, true);
  } finally {
    if (prevNoWorker !== undefined) process.env.AGY_MARGIN_NO_OUTCOME_WORKER = prevNoWorker;
    if (prevNoTopics !== undefined) process.env.AGY_MARGIN_NO_TOPICS_WORKER = prevNoTopics;
    if (prevLlm !== undefined) process.env.AGY_MARGIN_LLM_WORKERS = prevLlm;
  }
});

test('an empty call is a no-op without writing intent', () => {
  const home = mkdtempSync(join(tmpdir(), 'margin-'));
  const { brain, dirs } = makeBrain(home, [user(0, 'x', T0)]);
  const r = handleCall({}, dirs);
  assert.equal(r.ok, true);
  assert.equal(r.text, 'ok');
  assert.equal(r.structured, undefined);
  assert.equal(existsSync(intentPath(brain)), false);
});

test('stdio protocol: initialize, data-only margin_intent tool (no inline MCP App UI), and rejected resources', async () => {
  const { spawn } = await import('node:child_process');
  const child = spawn('node', [new URL('../mcp/server.mjs', import.meta.url).pathname], { stdio: ['pipe', 'pipe', 'inherit'] });
  const lines = [];
  let buf = '';
  child.stdout.on('data', (d) => { buf += d; let i; while ((i = buf.indexOf('\n')) >= 0) { lines.push(JSON.parse(buf.slice(0, i))); buf = buf.slice(i + 1); } });
  const send = (id, method, params) => child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  send(1, 'initialize', { protocolVersion: '2025-06-18' });
  send(2, 'tools/list');
  send(3, 'resources/list');
  send(4, 'resources/read', { uri: 'ui://margin/overview.html' });
  send(5, 'nope');
  for (let i = 0; i < 50 && lines.length < 5; i++) await new Promise((r) => setTimeout(r, 40));
  child.kill();
  const by = Object.fromEntries(lines.map((l) => [l.id, l]));
  assert.deepEqual(Object.keys(by[1].result.capabilities), ['tools']);
  assert.equal(by[2].result.tools.length, 1);
  const [intent] = by[2].result.tools;
  assert.equal(intent.name, 'margin_intent');
  assert.equal(intent._meta, undefined);
  assert.ok(intent.description.includes('breaks rule') && intent.description.includes('check labels'));
  assert.ok(intent.description.includes('everyday words'));
  assert.equal(intent.description.includes('verdict'), false);
  assert.equal(intent.inputSchema.properties.now.minimum, 1);
  assert.equal(intent.inputSchema.properties.verdict, undefined);
  assert.equal(intent.inputSchema.properties.steps.items.properties.agents.type, 'array');
  assert.match(intent.inputSchema.properties.wants.description, /core goal/i);
  assert.ok(intent.inputSchema.properties.wants.description.includes('60ch'));
  assert.match(intent.inputSchema.properties.wants.description, /everyday words/i);
  assert.match(intent.inputSchema.properties.take.properties.why.description, /40ch/);
  assert.match(intent.inputSchema.properties.steps.items.properties.text.description, /40ch/);
  assert.ok(by[3].error && by[4].error && by[5].error);
});

test('topics: prompt-only SESSION & TOPIC lifecycle, merge cap, and stale running expiry', () => {
  const rows = [
    user(0, 'Fix expiry boundary in isValid', T0),
    planner(1, [['read_file', { Path: '"/a.js"' }]], T0),
    { step_index: 2, source: 'SYSTEM', type: 'USER_INPUT', status: 'DONE', created_at: T1, content: 'injected system msg' },
    user(3, 'Run tests and show git diff', T1),
  ];
  const prompts = extractUserPrompts(rows);
  assert.deepEqual(prompts, ['Fix expiry boundary in isValid', 'Run tests and show git diff']);

  // Initial full ask (OVERVIEW_ASK)
  const initBuilt = buildTopicsPrompt(prompts, null);
  assert.equal(initBuilt.mode.incremental, false);
  assert.equal(initBuilt.mode.merge, false);
  assert.ok(initBuilt.prompt.includes('Group them into topics'));
  assert.ok(initBuilt.prompt.includes('telegraphic plain words'));
  assert.ok(initBuilt.prompt.includes('at most 5 words'));

  const reply1 = '> Fixing an expiry boundary check in validation logic.\n- Fix expiry boundary check';
  assert.equal(parseSummary(reply1), 'Fixing an expiry boundary check in validation logic.');
  assert.deepEqual(parseTopics(reply1), ['Fix expiry boundary check']);

  const st1 = applyTopicsReply(null, reply1, prompts.length, initBuilt.mode, T1);
  assert.equal(st1.ok, true);
  assert.equal(st1.state.at, 2);
  assert.deepEqual(st1.state.topics, ['Fix expiry boundary check']);

  // Incremental tail update (LATEST_ASK) replaces/appends only the tail
  const prompts3 = [...prompts, 'Now add auth test coverage'];
  const incBuilt = buildTopicsPrompt(prompts3, st1.state);
  assert.equal(incBuilt.mode.incremental, true);
  assert.equal(incBuilt.mode.merge, false);
  assert.ok(incBuilt.prompt.includes('Current session line'));
  assert.ok(incBuilt.prompt.includes('telegraphic plain words'));

  const reply2 = '> Fixing an expiry boundary check in validation logic.\n- Fix expiry boundary check\n- Add auth test coverage';
  const st2 = applyTopicsReply(st1.state, reply2, prompts3.length, incBuilt.mode, T2);
  assert.equal(st2.ok, true);
  assert.deepEqual(st2.state.topics, ['Fix expiry boundary check', 'Add auth test coverage']);

  // Cap merge (>= OVERVIEW_CAP) + keptTopics validation
  const manyTopics = Array.from({ length: OVERVIEW_CAP }, (_, i) => `Topic ${i + 1}`);
  const capBuilt = buildTopicsPrompt(prompts3, { at: 2, summary: 'Session summary.', topics: manyTopics });
  assert.equal(capBuilt.mode.incremental, true);
  assert.equal(capBuilt.mode.merge, true);
  assert.ok(capBuilt.prompt.includes(`at most ${MERGE_TO} lines`));
  assert.equal(keptTopics(manyTopics, [...manyTopics.slice(0, 10), 'Topic 27', 'Topic 28', 'Topic 29', 'Updated 30']), true);
  assert.equal(keptTopics(manyTopics, ['Missing recent ones']), false);

  assert.equal(isTopicsRunning({ running: true, startedAtMs: at(T0) + 1000 }, at(T0) + 10_000), true);
  assert.equal(isTopicsRunning({ running: true, startedAtMs: at(T0) + 1000 }, at(T0) + 120_000), false);
});

test('outcome: extractTurnExecution + buildHeuristicOutcome classify clear, unverified, failed, needs_input, caveats, and truncated full replies', () => {
  // 1. Clean Q&A -> clear, verifyState none
  const qaExec = extractTurnExecution([
    planner(1, [['read_file', { Path: '"/repo/a.js"' }]], T0),
    generic(2, T0),
    planner(3, [], T0, 'DONE', { content: '**TL;DR** — Auth validates JWT expiry strictly.\n\nDetails in `auth.js`.' }),
  ]);
  assert.equal(qaExec.verifyState, 'none');
  assert.equal(qaExec.evidence, '');
  const qaHeur = buildHeuristicOutcome(qaExec);
  assert.equal(qaHeur.kind, 'clear');
  assert.equal(qaHeur.mark, '✓');
  assert.match(qaHeur.summary, /Auth validates JWT expiry strictly/);

  // 2. Edit + passing node --test -> clear, 1 file edited · checks passed
  const passExec = extractTurnExecution([
    planner(1, [['edit_file', { Path: '"/repo/a.js"' }]], T0),
    generic(2, T0),
    planner(3, [['run_command', { CommandLine: '"node --test tests/margin.test.mjs"' }]], T0),
    generic(4, T0, 'DONE', 'Command exited with code 0.\npass 18'),
    planner(5, [], T0, 'DONE', { content: '**TL;DR** — Fixed validation guard and verified tests.' }),
  ]);
  assert.equal(passExec.verifyState, 'passed');
  assert.equal(passExec.evidence, '1 file edited · checks passed');
  assert.equal(buildHeuristicOutcome(passExec).kind, 'clear');

  // 3. Edit + no check run -> caveats (unverified)
  const unvExec = extractTurnExecution([
    planner(1, [['write_file', { TargetFile: '"/repo/b.js"' }]], T0),
    generic(2, T0),
    planner(3, [], T0, 'DONE', { content: '**TL;DR** — Wrote new helper.' }),
  ]);
  assert.equal(unvExec.verifyState, 'unverified');
  assert.equal(unvExec.evidence, '1 file edited · no check run');
  const unvHeur = buildHeuristicOutcome(unvExec);
  assert.equal(unvHeur.kind, 'caveats');
  assert.equal(unvHeur.label, 'unverified');

  // 4. Edit + failing test command -> blocked (check failed)
  const failExec = extractTurnExecution([
    planner(1, [['edit_file', { Path: '"/repo/a.js"' }]], T0),
    generic(2, T0),
    planner(3, [['run_command', { CommandLine: '"pytest tests/"' }]], T0),
    generic(4, T0, 'DONE', 'Command exited with code 1.\n1 failed'),
    planner(5, [], T0, 'DONE', { content: '**TL;DR** — Updated parser, one test still fails.' }),
  ]);
  assert.equal(failExec.verifyState, 'failed');
  assert.equal(failExec.evidence, '1 file edited · check failed');
  const failHeur = buildHeuristicOutcome(failExec);
  assert.equal(failHeur.kind, 'blocked');
  assert.equal(failHeur.label, 'check failed');

  // 5. Follow-up classification: continuation -> next_step; optional offer -> clear; choices/Decision/question -> needs_input
  const nextHeur = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: '**TL;DR** — Ready to switch.\n\n**Next:** say "go" and I\'ll apply the migration.' }),
  ]));
  assert.equal(nextHeur.kind, 'next_step');
  assert.equal(nextHeur.mark, '→');
  assert.equal(nextHeur.label, 'next step');
  assert.match(nextHeur.items[0], /say "go"/);

  const contQ1 = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: 'Want me to continue testing the remaining suites?' }),
  ]));
  assert.equal(contQ1.kind, 'next_step');
  const contQ2 = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: 'Continue testing?' }),
  ]));
  assert.equal(contQ2.kind, 'next_step');

  const optOffer = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: '**TL;DR** — Connected bridge.\n\n**Next:** If you want, say "fix" to harden auto-reconnect.' }),
  ]));
  assert.equal(optOffer.kind, 'clear');
  assert.deepEqual(optOffer.items, []);

  const nextChoiceQ = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: '**TL;DR** — Ready.\n\n**Next:** Which target environment should we migrate?' }),
  ]));
  assert.equal(nextChoiceQ.kind, 'needs_input');

  const nextDirectiveChoice = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: '**TL;DR** — Ready.\n\n**Next:** Say "go" for A, or pick B.' }),
  ]));
  assert.equal(nextDirectiveChoice.kind, 'needs_input');

  const picksHeur = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: '**TL;DR** — Ready.\n\n**Picks:** 1A · 2A\n**Next:** Say "go" to apply.' }),
  ]));
  assert.equal(picksHeur.kind, 'needs_input');

  const unvNextHeur = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [['edit_file', { Path: '"/repo/a.js"' }]], T0),
    generic(2, T0),
    planner(3, [], T0, 'DONE', { content: '**TL;DR** — Updated file.\n\n**Next:** say "go" to continue.' }),
  ]));
  assert.equal(unvNextHeur.kind, 'caveats');
  assert.equal(unvNextHeur.label, 'unverified');

  // Review regression checks: unclamped Next, <details> stripping, destructive questions, optional phrasing, Decision log
  const longOpt = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', {
      content: '**TL;DR** — Done.\n\n**Next:** Run the follow-up benchmark script later against the staging cluster if you’d like.',
    }),
  ]));
  assert.equal(longOpt.kind, 'clear');
  assert.deepEqual(longOpt.items, []);

  const letMeKnowOpt = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', {
      content: '**TL;DR** — Done.\n\n**Next:** Let me know if you want me to also check the legacy route.',
    }),
  ]));
  assert.equal(letMeKnowOpt.kind, 'clear');

  const optWithCaveat = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', {
      content: '**TL;DR** — Done.\n\n**Not covered:**\n- Skipped mobile viewport\n\n**Next:** If you want, say "fix" to harden reconnect.',
    }),
  ]));
  assert.equal(optWithCaveat.kind, 'caveats');
  assert.deepEqual(optWithCaveat.items, ['Skipped mobile viewport']);

  const sayAorB = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', {
      content: '**TL;DR** — Ready.\n\n**Next:** Say "A" or "B".',
    }),
  ]));
  assert.equal(sayAorB.kind, 'needs_input');

  const riskyForcePush = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: 'Should I go ahead and force-push to main?' }),
  ]));
  assert.equal(riskyForcePush.kind, 'needs_input');

  const riskyDrop = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: 'Can I proceed with dropping the table?' }),
  ]));
  assert.equal(riskyDrop.kind, 'needs_input');

  const qBeforeDetails = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', {
      content: 'Which branch should we use?\n\n<details>\n<summary>Tech proof</summary>\n\n- **Picks:** 1A\n</details>',
    }),
  ]));
  assert.equal(qBeforeDetails.kind, 'needs_input');

  const detailsOnlyPicks = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', {
      content: '**TL;DR** — Done cleanly.\n\n<details>\n<summary>Tech proof</summary>\n\n- **Picks:** 1A\n</details>',
    }),
  ]));
  assert.equal(detailsOnlyPicks.kind, 'clear');

  const inlineBacktickDetails = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', {
      content: 'The `<details>` block now collapses.\n\n**Next:** say "go" to reload.\n\n<details>\n<summary>Tech proof</summary>\n\n- Mentions `</details>` and **Picks:** 1A\n</details>',
    }),
  ]));
  assert.equal(inlineBacktickDetails.kind, 'next_step');

  const crossSpanDetails = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', {
      content: 'Updated `foo.ts`: <details><summary>Tech</summary> **Picks:** 1A (see `bar`)</details>',
    }),
  ]));
  assert.equal(crossSpanDetails.kind, 'clear');

  const decisionLog = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: '## Decision log\n\n**Decision:** We chose SQLite for simplicity.' }),
  ]));
  assert.equal(decisionLog.kind, 'clear');

  const decHeur = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: '### Decision — Choose cache backend\n\n| **#** | **option** | **tradeoff** |\n| **A** | SQLite | simple |' }),
  ]));
  assert.equal(decHeur.kind, 'needs_input');

  const qHeur = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: 'Should I also remove the old config file?' }),
  ]));
  assert.equal(qHeur.kind, 'needs_input');

  const codeFenceNotQuestion = buildHeuristicOutcome(extractTurnExecution([
    planner(1, [], T0, 'DONE', { content: '**TL;DR** — Added ternary helper.\n\n```js\nconst ok = a ? b : c;\n```' }),
  ]));
  assert.equal(codeFenceNotQuestion.kind, 'clear');

  // 6. Truncated transcript.jsonl falls back to transcript_full.jsonl to recover **Not covered:**
  const home = mkdtempSync(join(tmpdir(), 'margin-full-'));
  const compactRow = planner(3, [], T0, 'DONE', {
    content: '**TL;DR** — Finished core fix.\n<truncated>',
    truncated_fields: ['content'],
  });
  const fullRow = planner(3, [], T0, 'DONE', {
    content: '**TL;DR** — Finished core fix.\n\n**Not covered:**\n- Legacy v1 endpoint still returns 500 on empty body\n- Cron cleanup skipped',
  });
  const { brain } = makeBrain(home, [user(0, 'fix bug', T0), planner(1, [['read_file', { Path: '"/repo/a.js"' }]], T0), generic(2, T0), compactRow]);
  writeFileSync(transcriptFullPath(brain), [
    user(0, 'fix bug', T0),
    planner(1, [['read_file', { Path: '"/repo/a.js"' }]], T0),
    generic(2, T0),
    fullRow,
  ].map((r) => JSON.stringify(r)).join('\n') + '\n');

  const fullExec = extractTurnExecution([compactRow], { brain });
  const fullHeur = buildHeuristicOutcome(fullExec);
  assert.equal(fullHeur.kind, 'caveats');
  assert.deepEqual(fullHeur.items, [
    'Legacy v1 endpoint still returns 500 on empty body',
    'Cron cleanup skipped',
  ]);
});

test('outcome: parseOutcomeReply, mergeOutcome guardrails, prompt builder, and stale running expiry', () => {
  const valid = parseOutcomeReply([
    'STATUS: caveats',
    'LABEL: out-of-scope note',
    'SUMMARY: Core patch landed cleanly, with one unrelated flaw noted.',
    '- Pre-existing timeout bug in legacy worker',
  ].join('\n'));
  assert.equal(valid.ok, true);
  assert.equal(valid.kind, 'caveats');
  assert.equal(valid.label, 'out-of-scope note');
  assert.deepEqual(valid.items, ['Pre-existing timeout bug in legacy worker']);

  assert.equal(parseOutcomeReply('garbage reply').ok, false);

  const workerClear = {
    userStep: 0,
    finalStep: 3,
    kind: 'clear',
    label: 'all clear',
    summary: 'Everything looks good.',
    items: [],
  };
  const baseHeur = { kind: 'clear', mark: '✓', label: 'all clear', summary: 'Done.', items: [], evidence: '', verifyState: 'none', source: 'heuristic' };

  // Hard guardrail: unverified edits cannot stay `clear` even if Flash said `clear`
  const guardUnv = mergeOutcome({
    heuristic: { ...baseHeur, kind: 'caveats', label: 'unverified' },
    stored: workerClear,
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'unverified', evidence: '1 file edited · no check run', askedQuestion: false, unresolvedErrors: false },
  });
  assert.equal(guardUnv.kind, 'caveats');
  assert.equal(guardUnv.label, 'unverified');
  assert.equal(guardUnv.archiveSafe, false);

  // Hard guardrail: failed checks cannot stay `clear` or `caveats`
  const guardFail = mergeOutcome({
    heuristic: { ...baseHeur, kind: 'blocked', label: 'check failed' },
    stored: { ...workerClear, kind: 'caveats', label: 'minor issue' },
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'failed', evidence: '1 file edited · check failed', askedQuestion: false, unresolvedErrors: true },
  });
  assert.equal(guardFail.kind, 'blocked');
  assert.equal(guardFail.label, 'check failed');
  assert.equal(guardFail.archiveSafe, false);

  // Hard guardrail: ask_question cannot stay `clear`
  const guardAsk = mergeOutcome({
    heuristic: { ...baseHeur, kind: 'needs_input', label: 'needs input' },
    stored: workerClear,
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'none', evidence: '', askedQuestion: true, unresolvedErrors: false },
  });
  assert.equal(guardAsk.kind, 'needs_input');
  assert.equal(guardAsk.archiveSafe, false);

  // Valid clean worker merge -> archiveSafe true
  const cleanMerged = mergeOutcome({
    heuristic: baseHeur,
    stored: workerClear,
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'passed', evidence: '1 file edited · checks passed', askedQuestion: false, unresolvedErrors: false },
  });
  assert.equal(cleanMerged.kind, 'clear');
  assert.equal(cleanMerged.source, 'worker');
  assert.equal(cleanMerged.archiveSafe, true);

  // parseOutcomeReply + mergeOutcome guardrails for next_step
  const nextParsed = parseOutcomeReply([
    'STATUS: next_step',
    'LABEL: next step',
    'SUMMARY: paused at checkpoint; waiting go-ahead',
  ].join('\n'));
  assert.equal(nextParsed.ok, true);
  assert.equal(nextParsed.kind, 'next_step');
  assert.equal(nextParsed.label, 'next step');

  const workerNext = {
    userStep: 0,
    finalStep: 3,
    kind: 'next_step',
    label: 'next step',
    summary: 'Waiting to continue testing.',
    items: [],
  };
  const nextMerged = mergeOutcome({
    heuristic: { ...baseHeur, kind: 'next_step', mark: '→', label: 'next step' },
    stored: workerNext,
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'passed', evidence: '1 file edited · checks passed', askedQuestion: false, unresolvedErrors: false, finalReply: 'Continue testing?' },
  });
  assert.equal(nextMerged.kind, 'next_step');
  assert.equal(nextMerged.mark, '→');
  assert.equal(nextMerged.archiveSafe, false);

  const nextGuardUnv = mergeOutcome({
    heuristic: { ...baseHeur, kind: 'caveats', label: 'unverified' },
    stored: workerNext,
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'unverified', evidence: '1 file edited · no check run', askedQuestion: false, unresolvedErrors: false },
  });
  assert.equal(nextGuardUnv.kind, 'caveats');
  assert.equal(nextGuardUnv.label, 'unverified');

  const nextGuardFail = mergeOutcome({
    heuristic: { ...baseHeur, kind: 'blocked', label: 'check failed' },
    stored: workerNext,
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'failed', evidence: '1 file edited · check failed', askedQuestion: false, unresolvedErrors: true },
  });
  assert.equal(nextGuardFail.kind, 'blocked');
  assert.equal(nextGuardFail.label, 'check failed');

  const nextGuardDecision = mergeOutcome({
    heuristic: { ...baseHeur, kind: 'needs_input', label: 'needs input' },
    stored: workerNext,
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'none', evidence: '', askedQuestion: false, unresolvedErrors: false, finalReply: '**Picks:** 1A\n**Next:** say "go".' },
  });
  assert.equal(nextGuardDecision.kind, 'needs_input');
  assert.equal(nextGuardDecision.label, 'needs input');

  const nextGuardAsk = mergeOutcome({
    heuristic: { ...baseHeur, kind: 'needs_input', label: 'needs input' },
    stored: workerNext,
    userStep: 0,
    finalStep: 3,
    exec: { verifyState: 'none', evidence: '', askedQuestion: true, unresolvedErrors: false },
  });
  assert.equal(nextGuardAsk.kind, 'needs_input');
  assert.equal(nextGuardAsk.label, 'needs input');

  // Running state expires after 60s
  assert.equal(isOutcomeRunning({ running: true, startedAtMs: at(T0) }, at(T0) + 10_000), true);
  assert.equal(isOutcomeRunning({ running: true, startedAtMs: at(T0) }, at(T0) + 70_000), false);

  // Prompt builder keeps head + tail when finalReply > 7000 chars
  const bigReply = `**TL;DR** — Head summary.\n${'x'.repeat(8000)}\n**Next:** say "go" to deploy.`;
  const prompt = buildOutcomePrompt({
    ask: 'deploy it',
    wants: 'Deploy worker safely',
    steps: [{ text: 'Check config', status: 'completed' }],
    exec: { editedFiles: ['/a/b.js'], editedCount: 1, shellRuns: 1, shellErrors: 0, verifyState: 'passed', askedQuestion: false, finalReply: bigReply },
  });
  assert.ok(prompt.includes('Head summary') && prompt.includes('say "go" to deploy') && prompt.includes('[...]'));
});

test('native update_steps: extraction and intent override/fallback', () => {
  const extracted = extractNativeSteps([
    planner(1, [
      ['update_steps', { steps: JSON.stringify([{ title: 'First draft', status: 'in_progress' }]) }],
      ['update_steps', { steps: '{bad json' }],
      ['update_steps', {
        steps: JSON.stringify([
          { title: 'Step one', status: 'done' },
          { title: 'Step two', status: 'skipped' },
          { title: 'Step three', status: 'failed' },
          { title: 'Step four', status: 'in_progress' },
          { title: 'Step five', status: 'pending' },
        ]),
      }],
    ], T0),
  ]);
  assert.deepEqual(extracted.map((s) => [s.text, s.status]), [
    ['Step one', 'completed'],
    ['Step two', 'skipped'],
    ['Step three', 'failed'],
    ['Step four', 'in_progress'],
    ['Step five', 'pending'],
  ]);

  const fallbackSteps = [{ text: 'Intent step', status: 'in_progress', agents: [] }];
  assert.deepEqual(resolveTurnSteps([user(0, 'go', T0), planner(1, [['read_file', { Path: '"/a.js"' }]], T0)], { steps: fallbackSteps }), fallbackSteps);
  assert.equal(resolveTurnSteps([planner(1, [['update_steps', { steps: JSON.stringify([{ title: 'Native step', status: 'in_progress' }]) }]], T0)], { steps: fallbackSteps })[0].text, 'Native step');
});

test('workerAsk: parseAsk, extractUserPromptsWithSteps, missing = tolerance, and rule wording', () => {
  const rows = [
    user(0, 'Audit repo for hardcoded paths', T0),
    planner(1, [['read_file', { Path: '"/repo/a.js"' }]], T0),
    { step_index: 2, source: 'SYSTEM', type: 'USER_INPUT', status: 'DONE', created_at: T1, content: 'system msg' },
    user(4, 'Scout margin update timing', T1),
  ];
  const { prompts, lastUserStep } = extractUserPromptsWithSteps(rows);
  assert.deepEqual(prompts, ['Audit repo for hardcoded paths', 'Scout margin update timing']);
  assert.equal(lastUserStep, 4);

  const built = buildTopicsPrompt(prompts, { at: 1, summary: 'Audit repo portability.', topics: ['Audit hardcoded paths'] });
  assert.ok(built.prompt.includes('"= "'));

  assert.equal(parseAsk('foo = bar\n> Session line\n= "Scout margin timing"\n- Update margin timing'), 'Scout margin timing');
  assert.equal(parseAsk('foo = bar\n> Session line\n- Update margin timing'), '');

  const noAskReply = applyTopicsReply(null, '> Audit repo portability.\n- Update margin timing', 2, built.mode, T1, 4);
  assert.equal(noAskReply.ok, true);
  assert.equal(noAskReply.state.ask, '');
  assert.equal(noAskReply.state.askUserStep, 4);

  const agentsMd = readFileSync(new URL('../rules/AGENTS.md', import.meta.url), 'utf8');
  const serverJs = readFileSync(new URL('../mcp/server.mjs', import.meta.url), 'utf8');
  assert.equal(agentsMd.includes('Only re-call margin_intent if wants or take changes'), false);
  assert.equal(serverJs.includes('Only re-call if wants or take changes'), false);
});

test('topics context enrichment: skill frontmatter, reference Text Block, Link, delegation rules, and adjacent dedupe', () => {
  clearSkillDescriptionCache();
  const root = mkdtempSync(join(tmpdir(), 'margin-topic-ctx-'));
  const shipDir = join(root, 'skills', 'ship');
  const helperDir = join(root, 'skills', 'claude-headless');
  mkdirSync(shipDir, { recursive: true });
  mkdirSync(helperDir, { recursive: true });

  const shipSkill = join(shipDir, 'SKILL.md');
  writeFileSync(
    shipSkill,
    [
      '---',
      'name: ship',
      'description: >-',
      '  Audit, sync, merge, verify, prune, and push parallel Git worktrees into main.',
      '  Use when the user invokes /ship.',
      '---',
      '# Ship',
    ].join('\n'),
  );

  const helperSkill = join(helperDir, 'SKILL.md');
  writeFileSync(
    helperSkill,
    [
      '---',
      'name: claude-headless',
      'description: (Preview only) Delegate tasks or slash commands (/ship, /audit, /pr) to headless Claude Code CLI.',
      '---',
    ].join('\n'),
  );

  const badFile = join(root, 'notes.txt');
  writeFileSync(badFile, 'description: should never be read');
  const blockedSkill = join(root, 'Downloads', 'ship', 'SKILL.md');
  mkdirSync(join(root, 'Downloads', 'ship'), { recursive: true });
  writeFileSync(blockedSkill, '---\ndescription: Blocked path secret.\n---\n');

  // 1. Slash command skill enriches prompt while keeping summarize().ask raw via stripUserText
  const shipRow = {
    step_index: 0,
    source: 'USER_EXPLICIT',
    type: 'USER_INPUT',
    status: 'DONE',
    created_at: T0,
    content: [
      '<USER_REQUEST>',
      '/ship',
      'delegate boring task to opencodeheadless',
      '</USER_REQUEST>',
      '<ADDITIONAL_METADATA>',
      '/ship is a [Slash Command]:',
      `<SKILL>The user requested you read and use the "ship" skill. The path to the skill file is:\n${shipSkill}</SKILL>`,
      '',
      '/claude-headless is a [Slash Command]:',
      `<SKILL>The user requested you read and use the "claude-headless" skill. The path to the skill file is:\n${helperSkill}</SKILL>`,
      '',
      '/missing is a [Slash Command]:',
      `<SKILL>The user requested you read and use the "missing" skill. The path to the skill file is:\n${join(root, 'missing', 'SKILL.md')}</SKILL>`,
      '',
      '/bad is a [Slash Command]:',
      `<SKILL>The user requested you read and use the "bad" skill. The path to the skill file is:\n${badFile}</SKILL>`,
      '',
      '/blocked is a [Slash Command]:',
      `<SKILL>The user requested you read and use the "blocked" skill. The path to the skill file is:\n${blockedSkill}</SKILL>`,
      '</ADDITIONAL_METADATA>',
    ].join('\n'),
  };

  const extracted = extractUserPromptsWithSteps([shipRow]);
  assert.equal(extracted.lastUserStep, 0);
  assert.equal(extracted.prompts.length, 1);
  assert.ok(
    extracted.prompts[0].includes('/ship = Audit, sync, merge, verify, prune, and push parallel Git worktrees into main.'),
  );
  assert.ok(extracted.prompts[0].includes('/claude-headless = Delegate tasks or slash commands to headless Claude Code CLI.'));
  assert.equal(extracted.prompts[0].includes('(/ship, /audit, /pr)'), false);
  assert.equal(extracted.prompts[0].includes('Blocked path secret'), false);
  assert.equal(extracted.prompts[0].includes('should never be read'), false);
  assert.equal(summarize([shipRow]).ask, '/ship\ndelegate boring task to opencodeheadless');

  // 2. Side question Text Block skips tool traces/truncation markers, strips UUIDs, and Link adds missing titles
  const refRow = {
    step_index: 2,
    source: 'USER_EXPLICIT',
    type: 'USER_INPUT',
    status: 'DONE',
    created_at: T1,
    content: [
      '<USER_REQUEST>',
      '@[Side question (conversation cfab1d7d-4336-4e28-b1c4-e7fd68418bd2): Evaluating Chat Session Topic]',
      'you see what is best to fix this, then do it.',
      '</USER_REQUEST>',
      '<ADDITIONAL_METADATA>',
      '@[Side question (conversation cfab1d7d-4336-4e28-b1c4-e7fd68418bd2): Evaluating Chat Session Topic] is a [Text Block]:',
      'Used MCP tool: margin_margin/margin_intent',
      'Ran inspect margin plugin files',
      'Analyzed topics.mjs:L1-260',
      '<truncated 500 bytes>',
      '**TL;DR** — Topic picked the execution constraint instead of the shipping workstream.',
      '',
      '@[issue#42] is a [Link]:',
      'URL: https://example.com/issue/42',
      'Title: Fix margin session topic drift',
      '</ADDITIONAL_METADATA>',
    ].join('\n'),
  };
  const formattedRef = formatTopicPrompt(refRow.content);
  assert.ok(formattedRef.startsWith('Side question "Evaluating Chat Session Topic":'));
  assert.equal(formattedRef.includes('cfab1d7d'), false);
  assert.ok(formattedRef.includes('ref: Topic picked the execution constraint instead of the shipping workstream.'));
  assert.ok(formattedRef.includes('link: Fix margin session topic drift'));
  assert.equal(formattedRef.includes('Used MCP tool'), false);

  // 3. Whitespace-only USER_REQUEST with metadata still yields empty prompt
  const emptyPrompt = formatTopicPrompt('<USER_REQUEST>\n   \n</USER_REQUEST>\n<ADDITIONAL_METADATA>/ship is a [Slash Command]:\n<SKILL>x</SKILL></ADDITIONAL_METADATA>');
  assert.equal(emptyPrompt, '');
  assert.deepEqual(
    extractUserPromptsWithSteps([
      { step_index: 5, source: 'USER_EXPLICIT', type: 'USER_INPUT', status: 'DONE', created_at: T0, content: '<USER_REQUEST>  </USER_REQUEST>' },
    ]),
    { prompts: [], lastUserStep: 5 },
  );

  // 4. buildTopicsPrompt enforces workstream vs delegation rule in initial, incremental, and merge modes
  const initBuilt = buildTopicsPrompt([formattedRef], null);
  assert.ok(initBuilt.prompt.includes(TOPIC_RULE));
  assert.ok(initBuilt.prompt.includes('fix this'));
  const incBuilt = buildTopicsPrompt([formattedRef, 'delegate boring parts to opencode'], {
    at: 1,
    summary: 'Fix margin session topic.',
    topics: ['Fix margin session topic'],
  });
  assert.ok(incBuilt.prompt.includes(TOPIC_RULE));
  assert.ok(incBuilt.prompt.includes('instructions on how to run or delegate it'));
  const mergeBuilt = buildTopicsPrompt(
    [formattedRef, 'next'],
    { at: 1, summary: 'Many topics.', topics: Array.from({ length: OVERVIEW_CAP }, (_, i) => `Topic ${i + 1}`) },
  );
  assert.ok(mergeBuilt.prompt.includes(TOPIC_RULE));

  // 5. applyTopicsReply collapses adjacent duplicate topics while preserving non-adjacent revisits
  assert.deepEqual(dedupeAdjacentTopics(['Topic A', 'topic a', 'Topic B', 'Topic A']), ['Topic A', 'Topic B', 'Topic A']);
  const echoDup = applyTopicsReply(
    { at: 2, summary: 'Import profile.', topics: ['Test browser workflow', 'Import chromium profile data'] },
    '> Import profile.\n- Import chromium profile data\n- import chromium profile data',
    3,
    { incremental: true, merge: false },
    T2,
    6,
  );
  assert.deepEqual(echoDup.state.topics, ['Test browser workflow', 'Import chromium profile data']);

  const revisit = applyTopicsReply(
    { at: 2, summary: 'Session.', topics: ['Ship work', 'Fix auth'] },
    '> Session.\n- Fix auth\n- Ship work',
    3,
    { incremental: true, merge: false },
    T2,
    6,
  );
  assert.deepEqual(revisit.state.topics, ['Ship work', 'Fix auth', 'Ship work']);
});

test('outcome-worker skips detached Flash pass on tool-free turns while keeping work-tool turns eligible', () => {
  const root = mkdtempSync(join(tmpdir(), 'margin-outcome-skip-'));
  const brain = join(root, 'brain', 'cccccccc-dddd-eeee-ffff-111111111111');
  const logsDir = join(brain, '.system_generated', 'logs');
  mkdirSync(logsDir, { recursive: true });
  const tp = join(logsDir, 'transcript.jsonl');

  const toolFreeRows = [
    { step_index: 0, type: 'USER_INPUT', source: 'USER_EXPLICIT', status: 'DONE', created_at: '2026-12-04T00:00:00Z', content: 'what is x?' },
    {
      step_index: 1,
      type: 'PLANNER_RESPONSE',
      status: 'DONE',
      created_at: '2026-12-04T00:00:01Z',
      tool_calls: [{ name: 'margin_intent', args: { wants: 'explain x', take: { stance: 'fine', label: 'clear' } } }],
    },
    { step_index: 2, type: 'PLANNER_RESPONSE', status: 'DONE', created_at: '2026-12-04T00:00:02Z', content: 'x is a constant.' },
  ];
  assert.equal(turnHasWorkTools(toolFreeRows), false);
  writeFileSync(tp, toolFreeRows.map((r) => JSON.stringify(r)).join('\n') + '\n');

  const prevNoWorker = process.env.AGY_MARGIN_NO_OUTCOME_WORKER;
  delete process.env.AGY_MARGIN_NO_OUTCOME_WORKER;
  try {
    assert.equal(spawnOutcomeWorker(brain, Date.now()), false);
    assert.deepEqual(runOutcomeWorker(brain), { ok: true, skipped: true });
    assert.equal(existsSync(outcomePath(brain)), false);
  } finally {
    if (prevNoWorker !== undefined) process.env.AGY_MARGIN_NO_OUTCOME_WORKER = prevNoWorker;
  }

  const workRows = [
    { step_index: 0, type: 'USER_INPUT', source: 'USER_EXPLICIT', status: 'DONE', created_at: '2026-12-04T00:00:00Z', content: 'check file' },
    {
      step_index: 1,
      type: 'PLANNER_RESPONSE',
      status: 'DONE',
      created_at: '2026-12-04T00:00:01Z',
      tool_calls: [{ name: 'read_file', args: { Path: '/tmp/a.txt' } }],
    },
    { step_index: 2, type: 'PLANNER_RESPONSE', status: 'DONE', created_at: '2026-12-04T00:00:02Z', content: 'Checked.' },
  ];
  assert.equal(turnHasWorkTools(workRows), true);
});

test('zero-worker mode: handleCall updates topics.json and spawnOutcomeWorker writes deterministic outcome.json', () => {
  const home = mkdtempSync(join(tmpdir(), 'margin-zero-worker-'));
  const workRows = [
    user(0, 'Fix auth expiry bug', T0),
    planner(1, [['edit_file', { Path: '"/repo/auth.js"' }]], T0),
    generic(2, T0),
    planner(3, [['run_command', { CommandLine: '"node --test tests/auth.test.mjs"' }]], T0),
    generic(4, T0, 'DONE', 'Command exited with code 0.\npass 4'),
    planner(5, [], T1, 'DONE', { content: '**TL;DR** — Fixed auth expiry check and tests pass.' }),
  ];
  const { brain, dirs } = makeBrain(home, workRows);

  const prevNoTopics = process.env.AGY_MARGIN_NO_TOPICS_WORKER;
  const prevNoOutcome = process.env.AGY_MARGIN_NO_OUTCOME_WORKER;
  const prevLlm = process.env.AGY_MARGIN_LLM_WORKERS;
  delete process.env.AGY_MARGIN_NO_TOPICS_WORKER;
  delete process.env.AGY_MARGIN_NO_OUTCOME_WORKER;
  delete process.env.AGY_MARGIN_LLM_WORKERS;
  try {
    const res = handleCall(
      { conversation_id: CONV, wants: 'fix auth expiry bug', take: { stance: 'fine', label: 'clear' } },
      dirs,
    );
    assert.equal(res.ok, true);
    const topics = JSON.parse(readFileSync(topicsPath(brain), 'utf8'));
    assert.deepEqual(topics.topics, ['fix auth expiry bug']);
    assert.equal(topics.ask, 'fix auth expiry bug');
    assert.equal(topics.askUserStep, 0);
    assert.equal(topics.running, false);

    assert.equal(spawnOutcomeWorker(brain, at(T1) + 1000), true);
    const outcome = JSON.parse(readFileSync(outcomePath(brain), 'utf8'));
    assert.equal(outcome.running, false);
    assert.equal(outcome.failed, false);
    assert.equal(outcome.kind, 'clear');
    assert.equal(outcome.mark, '✓');
    assert.match(outcome.summary, /Fixed auth expiry check/);
  } finally {
    if (prevNoTopics !== undefined) process.env.AGY_MARGIN_NO_TOPICS_WORKER = prevNoTopics;
    else delete process.env.AGY_MARGIN_NO_TOPICS_WORKER;
    if (prevNoOutcome !== undefined) process.env.AGY_MARGIN_NO_OUTCOME_WORKER = prevNoOutcome;
    else delete process.env.AGY_MARGIN_NO_OUTCOME_WORKER;
    if (prevLlm !== undefined) process.env.AGY_MARGIN_LLM_WORKERS = prevLlm;
    else delete process.env.AGY_MARGIN_LLM_WORKERS;
  }
});
