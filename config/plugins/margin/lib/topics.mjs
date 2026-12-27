// Prompt-only SESSION + TOPIC summarization (1:1 with claudzilla Margin Overview).
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, readSync, renameSync, writeFileSync } from 'node:fs';
import { dirname } from 'node:path';
import { readRows, stripUserText } from './transcript.mjs';

export const MAX_PROMPTS = 250;
export const OVERVIEW_CAP = 30;
export const MERGE_TO = 20;
export const RUNNING_STALE_MS = 90_000;

export const PROMPTS_ARE =
  'These are the prompts a user sent in one coding-assistant chat, oldest first. Trailing "[context: ...]" notes clarify slash commands or attached references; when a prompt says "this", "it", or "fix this" about an attached reference, name that concrete subject rather than generic "apply fix" or "check item".';
export const TOPIC_RULE =
  'Each topic names what deliverable, bug, or domain question is worked on — never how the assistant runs it: ignore delegation to helpers or subagents (e.g. opencode, claude, swarm, browser, playwright), model or mode flags (/goal, /boost, /plan, /swarm), and quick confirmations or side questions unless building or fixing that tool itself.';
export const SESSION_LINE =
  'Reply with one line starting "> ": whole session goal as a telegraphic fragment of at most 8 words (drop articles a/an/the and filler), with no file names, code symbols, branches, PR numbers, or step details,';
export const ASK_LINE =
  'then one line starting "= ": primary goal the newest prompt asks for in 3 to 8 telegraphic plain words (at most 60 chars, lead with what work to do rather than helper or delegation preferences, drop articles a/an/the and filler, no file names or code symbols unless user wrote them),';
export const PLAIN_STYLE =
  'Ultra-terse telegraphic plain words: drop articles (a/an/the) and filler; no code jargon, symbol names, file paths, or acronyms unless user used them.';
export const IN_LANGUAGE = 'Write them in the language the user writes in.';

export const OVERVIEW_ASK = [
  PROMPTS_ARE,
  'Group them into topics: pieces of work covered, oldest first, newest last.',
  TOPIC_RULE,
  SESSION_LINE,
  ASK_LINE,
  'then only topics, one per line, each starting "- ", at most 5 words.',
  PLAIN_STYLE,
  IN_LANGUAGE,
].join(' ');

export const LATEST_ASK = [
  PROMPTS_ARE,
  TOPIC_RULE,
  SESSION_LINE,
  ASK_LINE,
  'then the last topic: reworded to fit newest prompts, or kept word for word when newest prompts continue the same work (including confirmations, side questions, or instructions on how to run or delegate it),',
  'and followed by a new last topic only when they start a different piece of work, so one or two lines each starting "- ", at most 5 words.',
  PLAIN_STYLE,
  IN_LANGUAGE,
].join(' ');

export const OVERVIEW_KEEP = [
  'Topics are pieces of work, not one-off questions, tool checks, or execution/delegation instructions.',
  TOPIC_RULE,
  'Current topics, shown to the user, oldest first; all but the last stay as they are:',
].join(' ');

export const SESSION_KEEP =
  'Current session line, shown to the user: keep it word for word unless the newest prompts change what the whole session is about; then write a new one:';

export const overviewMerge = (count) =>
  [
    'Topics are pieces of work, not one-off questions, tool checks, or execution/delegation instructions.',
    TOPIC_RULE,
    `There are ${count} current topics, shown to the user; the reply must have at most ${MERGE_TO} lines,`,
    'so combine the most closely related topics into fewer lines, keep the newest few lines word for word, in order,',
    'and reword the last to fit the newest prompts or add a new last topic when they start a different piece of work:',
  ].join(' ');

export function flat(text) {
  return String(text ?? '').replace(/\s+/g, ' ').trim();
}

const BLOCKED_SKILL_SEG_RE = /(?:^|\/)(?:Downloads|\.ssh|\.gnupg|\.aws|\.azure|\.kube|\.docker|\.config\/gcloud)(?:\/|$)/i;
const BLOCKED_SKILL_CRED_RE = /\.(?:env|pem|key|p12|jks)\b|credentials/i;
const TOOL_TRACE_RE = /^(?:Used MCP tool:|Ran\b|Analyzed\b|Read\b|Edited\b|Wrote\b|Created\b|Deleted\b|Searched\b|Viewed\b|Listed\b|Thought for\b)/i;
const SKILL_DESC_CACHE_MAX = 128;
const skillDescCache = new Map();

export function clearSkillDescriptionCache() {
  skillDescCache.clear();
}

function clampText(text, max) {
  const s = flat(text);
  if (!s) return '';
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

/** Read and cache the concise first-sentence description from a skill's YAML frontmatter. */
export function readSkillDescription(rawPath) {
  const p = String(rawPath ?? '').trim();
  if (!p) return '';
  const norm = p.replace(/\\/g, '/');
  if (!/(?:^|\/)SKILL\.md$/.test(norm)) return '';
  if (BLOCKED_SKILL_SEG_RE.test(norm) || BLOCKED_SKILL_CRED_RE.test(norm)) return '';
  if (skillDescCache.has(p)) return skillDescCache.get(p);

  let desc = '';
  try {
    if (existsSync(p)) {
      const fd = openSync(p, 'r');
      let head = '';
      try {
        const buf = Buffer.alloc(1536);
        const bytesRead = readSync(fd, buf, 0, buf.length, 0);
        head = buf.toString('utf8', 0, bytesRead);
      } finally {
        closeSync(fd);
      }
      const fm = /^---\r?\n([\s\S]*?)\r?\n---/.exec(head);
      if (fm) {
        const dm = /^description:\s*(?:[>|][-+]?\s*\r?\n)?([\s\S]*?)(?=\r?\n[A-Za-z0-9_-]+:|\s*$)/m.exec(fm[1]);
        if (dm) {
          let raw = dm[1]
            .replace(/\s+/g, ' ')
            .trim()
            .replace(/^["']|["']$/g, '')
            .trim()
            .replace(/^\(Preview[^)]*\)\s*/i, '')
            .replace(/\s*\([^)]*(?:\/[a-z]|e\.g\.|for example|such as|, )[^)]*\)/gi, '')
            .trim();
          const first = raw.split(/(?<=[.!?])\s+(?=[A-Z])/)[0]?.trim() ?? '';
          desc = clampText(first, 120);
        }
      }
    }
  } catch {
    desc = '';
  }

  if (skillDescCache.size >= SKILL_DESC_CACHE_MAX) {
    const oldestKey = skillDescCache.keys().next().value;
    if (oldestKey !== undefined) skillDescCache.delete(oldestKey);
  }
  skillDescCache.set(p, desc);
  return desc;
}

function cleanMdInline(s) {
  return String(s ?? '')
    .replace(/^#+\s*/, '')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\s+/g, ' ')
    .trim();
}

/** Extract the key TL;DR or first substantive line from an attached `[Text Block]`. */
export function summarizeTextBlock(body) {
  const lines = String(body ?? '').split(/\r?\n/).slice(0, 40);
  let fallback = '';
  for (const raw of lines) {
    const t = raw.trim();
    if (!t || /^---+$/.test(t) || /^```/.test(t) || /^<\/?[a-z]/i.test(t) || /^<truncated \d+ bytes>$/i.test(t)) {
      continue;
    }
    if (TOOL_TRACE_RE.test(t) || /^Here is the (?:complete|full)\b/i.test(t)) continue;
    const cleaned = cleanMdInline(t);
    if (!cleaned) continue;
    if (/^TL;DR\b/i.test(cleaned)) {
      const stripped = cleaned.replace(/^TL;DR\s*[—–:-]?\s*/i, '').trim();
      if (stripped) return clampText(stripped, 140);
    }
    if (!fallback) fallback = cleaned;
  }
  return clampText(fallback, 140);
}

/** Format a raw transcript user message with compact slash-skill and attachment context for topic summarization. */
export function formatTopicPrompt(rawContent) {
  const raw = String(rawContent ?? '');
  const base = stripUserText(raw);
  if (!base) return '';

  const normalizedBase = base.replace(
    /@\[Side question\s*\(conversation\s+[0-9a-f-]+\):\s*([^\]]+)\]/gi,
    'Side question "$1":',
  );

  const metaMatch = /<ADDITIONAL_METADATA>([\s\S]*?)<\/ADDITIONAL_METADATA>/.exec(raw);
  if (!metaMatch) return flat(normalizedBase);

  const meta = metaMatch[1];
  const headerRe = /^([^\r\n]+?) is a \[([^\]]+)\]:[ \t]*$/gm;
  const headers = [...meta.matchAll(headerRe)];
  const hints = [];

  for (let i = 0; i < headers.length && hints.length < 3; i++) {
    const h = headers[i];
    const label = h[1].trim();
    const kind = h[2].trim();
    const bodyStart = h.index + h[0].length;
    const bodyEnd = i + 1 < headers.length ? headers[i + 1].index : meta.length;
    const body = meta.slice(bodyStart, bodyEnd).trim();

    if (kind === 'Slash Command') {
      const sk = /<SKILL>[\s\S]*?path to the skill file is:\s*([^\r\n<]+)\s*<\/SKILL>/i.exec(body);
      if (sk) {
        const desc = readSkillDescription(sk[1]);
        if (desc) hints.push(`${label} = ${desc}`);
      }
    } else if (kind === 'Text Block') {
      const sum = summarizeTextBlock(body);
      if (sum) hints.push(`ref: ${sum}`);
    } else if (kind === 'Link') {
      const tm = /^Title:\s*(.+)$/m.exec(body);
      const title = tm ? tm[1].trim() : '';
      if (title && !normalizedBase.includes(title)) {
        hints.push(`link: ${clampText(title, 100)}`);
      }
    }
  }

  const suffix = hints.length ? ` [context: ${hints.join('; ')}]` : '';
  return flat(`${normalizedBase}${suffix}`);
}

/** Collapse consecutive duplicate topics (case-insensitive) while preserving non-adjacent topic revisits. */
export function dedupeAdjacentTopics(topics) {
  if (!Array.isArray(topics)) return [];
  const out = [];
  for (const raw of topics) {
    const t = flat(raw);
    if (!t) continue;
    const prev = out[out.length - 1];
    if (prev && prev.toLowerCase() === t.toLowerCase()) continue;
    out.push(t);
  }
  return out;
}

/** Extract chronological user prompt texts (`USER_INPUT` + `USER_EXPLICIT`) and the last explicit step_index. */
export function extractUserPromptsWithSteps(rows) {
  if (!Array.isArray(rows)) return { prompts: [], lastUserStep: -1 };
  const prompts = [];
  let lastUserStep = -1;
  for (const r of rows) {
    if (r?.type !== 'USER_INPUT' || r?.source !== 'USER_EXPLICIT') continue;
    if (Number.isInteger(r.step_index)) lastUserStep = r.step_index;
    const cleaned = formatTopicPrompt(r.content ?? '');
    if (cleaned) prompts.push(cleaned);
  }
  return { prompts, lastUserStep };
}

/** Extract chronological user prompt texts (`USER_INPUT` + `USER_EXPLICIT`) from transcript rows. */
export function extractUserPrompts(rows) {
  return extractUserPromptsWithSteps(rows).prompts;
}

export function readUserPromptsWithSteps(transcriptFile) {
  return extractUserPromptsWithSteps(readRows(transcriptFile));
}

export function readAllUserPrompts(transcriptFile) {
  return extractUserPrompts(readRows(transcriptFile));
}

export const parseTopics = (text) =>
  String(text ?? '')
    .split('\n')
    .flatMap((line) => {
      const m = /^\s*[-•*]\s+(.+)$/.exec(line);
      return m ? [m[1].trim()] : [];
    });

export const parseSummary = (text) =>
  /^[ \t]*>[ \t]+(\S.*)$/m.exec(String(text ?? ''))?.[1]?.trim() ?? '';

const MAX_ASK_CHARS = 160;
export function parseAsk(text) {
  const m = /^[ \t]*=[ \t]+(\S.*)$/m.exec(String(text ?? ''));
  if (!m) return '';
  const cleaned = flat(m[1]).replace(/^["']|["']$/g, '').trim();
  if (!cleaned) return '';
  return cleaned.length > MAX_ASK_CHARS ? `${cleaned.slice(0, MAX_ASK_CHARS - 1)}…` : cleaned;
}

export const keptTopics = (shown, topics) =>
  Array.isArray(topics) &&
  topics.length <= MERGE_TO &&
  (Array.isArray(shown) ? shown : []).slice(-4, -1).every((topic) => topics.includes(topic));

export function isTopicsRunning(state, nowMs = Date.now()) {
  if (!state?.running) return false;
  if (!state.startedAtMs || typeof state.startedAtMs !== 'number') return false;
  return nowMs - state.startedAtMs >= 0 && nowMs - state.startedAtMs < RUNNING_STALE_MS;
}

/**
 * Build the summarization/incremental/merge prompt matching claudzilla's Overview rules.
 * Returns `{ prompt, mode: { incremental, merge } }`, or `null` if no prompts exist.
 */
export function buildTopicsPrompt(prompts, prevState = null) {
  if (!Array.isArray(prompts) || !prompts.length) return null;
  const total = prompts.length;
  const prevAt = Number.isInteger(prevState?.at) ? prevState.at : 0;
  const prevTopics = Array.isArray(prevState?.topics) ? prevState.topics.filter(Boolean) : [];
  const prevSummary = typeof prevState?.summary === 'string' ? prevState.summary.trim() : '';

  const isIncremental = prevTopics.length > 0 && prevAt > 0 && prevAt < total;
  if (isIncremental) {
    const newPrompts = prompts.slice(prevAt).slice(-MAX_PROMPTS);
    const needMerge = prevTopics.length >= OVERVIEW_CAP;
    const parts = [
      LATEST_ASK,
      '',
      SESSION_KEEP,
      prevSummary ? `> ${prevSummary}` : '> (none yet)',
      '',
      needMerge ? overviewMerge(prevTopics.length) : OVERVIEW_KEEP,
      ...prevTopics.map((t) => `- ${t}`),
      '',
      'Newest prompts:',
      ...newPrompts.map((p, i) => `${prevAt + i + 1}. ${flat(p)}`),
    ];
    return {
      prompt: parts.join('\n'),
      mode: { incremental: true, merge: needMerge },
    };
  }

  const windowed = prompts.slice(-MAX_PROMPTS);
  const startIdx = total - windowed.length;
  const parts = [
    OVERVIEW_ASK,
    '',
    ...windowed.map((p, i) => `${startIdx + i + 1}. ${flat(p)}`),
  ];
  return {
    prompt: parts.join('\n'),
    mode: { incremental: false, merge: false },
  };
}

/**
 * Merge a model reply into persistent topics state.
 * Mirrors claudzilla's incremental tail replacement vs full/merged topic list.
 */
export function applyTopicsReply(
  prevState,
  rawText,
  promptCount,
  mode = {},
  nowIso = new Date().toISOString(),
  lastUserStep = undefined,
) {
  const prev = prevState && typeof prevState === 'object' ? prevState : {};
  const prevTopics = Array.isArray(prev.topics) ? prev.topics.filter(Boolean) : [];
  const resolvedUserStep = Number.isInteger(lastUserStep)
    ? lastUserStep
    : (Number.isInteger(mode?.lastUserStep) ? mode.lastUserStep : -1);
  const parsedSummary = parseSummary(rawText);
  const parsedAsk = parseAsk(rawText);
  const parsedTopics = parseTopics(rawText).map((t) => flat(t)).filter(Boolean);
  const prevAsk = typeof prev.ask === 'string' ? prev.ask : '';
  const prevAskUserStep = Number.isInteger(prev.askUserStep) ? prev.askUserStep : -1;

  if (!parsedTopics.length) {
    return {
      ok: false,
      state: {
        at: Number.isInteger(prev.at) ? prev.at : 0,
        summary: typeof prev.summary === 'string' ? prev.summary : '',
        topics: prevTopics,
        ask: parsedAsk || prevAsk,
        askUserStep: parsedAsk && resolvedUserStep >= 0 ? resolvedUserStep : prevAskUserStep,
        running: false,
        failed: true,
        updatedAt: nowIso,
      },
    };
  }

  let nextTopics = parsedTopics;
  if (mode.incremental && !mode.merge && prevTopics.length) {
    // LATEST_ASK asks for 1-2 lines (replacing the last topic or adding a new one).
    // If the model still echoed the full history verbatim at the head, use it directly.
    const echoedAll =
      parsedTopics.length >= prevTopics.length &&
      prevTopics.length >= 2 &&
      parsedTopics[0] === prevTopics[0];
    if (!echoedAll) {
      nextTopics = [...prevTopics.slice(0, -1), ...parsedTopics];
    }
  }

  nextTopics = dedupeAdjacentTopics(nextTopics);

  const nextSummary = parsedSummary || (typeof prev.summary === 'string' ? prev.summary : '');
  return {
    ok: true,
    state: {
      at: Number.isInteger(promptCount) && promptCount >= 0 ? promptCount : 0,
      summary: nextSummary,
      topics: nextTopics,
      ask: resolvedUserStep >= 0 ? parsedAsk : (parsedAsk || prevAsk),
      askUserStep: resolvedUserStep >= 0 ? resolvedUserStep : prevAskUserStep,
      running: false,
      failed: false,
      updatedAt: nowIso,
    },
  };
}

export function readTopicsState(filePath) {
  try {
    const raw = JSON.parse(readFileSync(filePath, 'utf8'));
    if (!raw || typeof raw !== 'object') return null;
    return {
      at: Number.isInteger(raw.at) ? raw.at : 0,
      summary: typeof raw.summary === 'string' ? raw.summary : '',
      topics: Array.isArray(raw.topics) ? raw.topics.filter((t) => typeof t === 'string' && t.trim()) : [],
      ask: typeof raw.ask === 'string' ? raw.ask : '',
      askUserStep: Number.isInteger(raw.askUserStep) ? raw.askUserStep : -1,
      running: Boolean(raw.running),
      failed: Boolean(raw.failed),
      targetAt: Number.isInteger(raw.targetAt) ? raw.targetAt : 0,
      targetUserStep: Number.isInteger(raw.targetUserStep) ? raw.targetUserStep : -1,
      startedAtMs: typeof raw.startedAtMs === 'number' ? raw.startedAtMs : 0,
      updatedAt: typeof raw.updatedAt === 'string' ? raw.updatedAt : '',
    };
  } catch {
    return null;
  }
}

export function writeTopicsState(filePath, data) {
  mkdirSync(dirname(filePath), { recursive: true });
  const tmp = `${filePath}.${process.pid}.tmp`;
  writeFileSync(tmp, JSON.stringify(data, null, 2), { mode: 0o600 });
  renameSync(tmp, filePath);
}

/** Flatten and clamp a topic/ask string identically to `upsertDeterministicTopics`. */
export function normalizeTopicText(text) {
  return clampText(flat(text), 60);
}

/**
 * Deterministically update `topics.json` from `wants` (or the latest user prompt)
 * without spawning an LLM subprocess.
 */
export function upsertDeterministicTopics(
  prevState,
  rows,
  { wants = '', prevAnswered = false, nowIso = new Date().toISOString() } = {},
) {
  const { prompts, lastUserStep } = extractUserPromptsWithSteps(rows);
  const wantsStr = flat(wants);
  const fallbackPrompt = prompts.length
    ? prompts[prompts.length - 1].replace(/\s*\[context:[\s\S]*$/, '')
    : '';
  const cleanTopic = clampText(wantsStr || fallbackPrompt, 60);
  if (!cleanTopic) return null;

  const prev = prevState && typeof prevState === 'object' ? prevState : {};
  const prevTopics = Array.isArray(prev.topics) ? prev.topics.filter(Boolean) : [];
  const prevAskUserStep = Number.isInteger(prev.askUserStep) ? prev.askUserStep : -1;

  const rawNext =
    !prevAnswered && prevTopics.length > 0 && lastUserStep >= 0 && prevAskUserStep === lastUserStep
      ? [...prevTopics.slice(0, -1), cleanTopic]
      : [...prevTopics, cleanTopic];
  const nextTopics = dedupeAdjacentTopics(rawNext).slice(-OVERVIEW_CAP);
  const summary =
    typeof prev.summary === 'string' && prev.summary.trim()
      ? prev.summary.trim()
      : cleanTopic;

  return {
    at: prompts.length,
    summary,
    topics: nextTopics,
    ask: cleanTopic,
    askUserStep: lastUserStep,
    running: false,
    failed: false,
    targetAt: 0,
    targetUserStep: -1,
    startedAtMs: 0,
    updatedAt: nowIso,
  };
}
