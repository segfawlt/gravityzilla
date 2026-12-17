export const MAX_BALLOT_ROWS = 8;

export interface BallotRow {
	id: string;
	text: string;
	picked: boolean;
}

export interface BallotOffer {
	title: string;
	rows: BallotRow[];
	why: string;
	go: string;
	overridePrefix: string;
	suggestion: string | null;
}

export interface BallotActionItem {
	keyDigit: string;
	kind: "send" | "prefill";
	label: string;
	picked: boolean;
	payload: string;
}

const SWAP: Readonly<Record<string, string>> = {
	i: "you",
	me: "you",
	my: "your",
	mine: "yours",
	myself: "yourself",
	"i am": "you are",
	"i was": "you were",
	"i'm": "you're",
	"i've": "you've",
	"i'll": "you'll",
	"i'd": "you'd",
	your: "my",
	yours: "mine",
	yourself: "myself",
	"you are": "I am",
	"you were": "I was",
	"you're": "I'm",
	"you've": "I've",
	"you'll": "I'll",
	"you'd": "I'd",
};

const VOICE_RE =
	/(`[^`]*`|"[^"]*"|“[^”]*”)|(?<![\w/-])(?:I(?:\s+(?:am|was)|['’](?:m|ve|ll|d))?|[Yy]ou(?:\s+(?:are|were)|['’](?:re|ve|ll|d))?|[Mm](?:e|y|ine|yself)|[Yy]our(?:s|self)?)(?![\w/-]|\.\w)/g;

const SUBJECT_RE =
	/(?:^|[,;:—–(]|\b(?:and|or|then|so|if|when|once|until|unless|before|after|while|because|since|but|that|whether|what|how|where|why|who|which)\s)\s*$/i;

const TAKEN_RE =
	/\b(?:(?:to|for|with|from|at|by|about|of|into|on|between|let|lets|help|make|have|see|watch|hear|tell|ask|show|give|send|get|want|need|remind|thank|ping|notify|update|tag|email|message|brief|assign|keep|leave|walk|guide|bring|hand|owe|wish)|I(?:['’](?:ll|d)|\s+(?:will|can|could))\s+\w+)\s+$/i;

const ENDS_RE =
	/^(?:\s*(?:$|[.,;:!?)\]—–])|\s+(?:the|a|an|this|that|these|those|to|for|when|if|which|what|how|it|them|my|our|about|with|in|on|at|now|here|there|back|again|first|too|both|all|around|through|up|down|out|once|after|before|until|as|later|soon|today|tomorrow|by|via|while|since|because)\b)/i;

const NUMERAL_RE = /\b(?:Phase|Type|Part|Section|Option|Step|Stage|Level|Tier|Class|Chapter|Round|Wave|Milestone)\s+$/;

function resolveBareYou(before: string, after: string): string {
	if (SUBJECT_RE.test(before)) return "I";
	if (TAKEN_RE.test(before) || ENDS_RE.test(after)) return "me";
	return "I";
}

/** Swap assistant first/second person pronouns into the user's voice without touching code, quotes, or Roman numerals. */
export function swapVoice(input: string): string {
	return input.replace(VOICE_RE, (word, quoted: string | undefined, offset: number) => {
		if (quoted) return word;
		if (word === "I" && NUMERAL_RE.test(input.slice(0, offset))) return word;
		const key = word.toLowerCase().replace(/\s+/, " ").replace("’", "'");
		const before = input.slice(0, offset);
		let replacement = key === "you" ? resolveBareYou(before, input.slice(offset + word.length)) : (SWAP[key] ?? word);
		if (/^[A-HJ-Z]/.test(word) || (word.startsWith("I") && (offset === 0 || /[.!?]\s+$/.test(before)))) {
			replacement = `${replacement.charAt(0).toUpperCase()}${replacement.slice(1)}`;
		}
		return word.includes("’") ? replacement.replace("'", "’") : replacement;
	});
}

function toQuestionTitle(raw: string): string {
	const trimmed = raw.trim().replace(/[.:]$/, "");
	if (!trimmed) return "Pick an option?";
	return `${trimmed.charAt(0).toUpperCase()}${trimmed.slice(1)}${trimmed.endsWith("?") ? "" : "?"}`;
}

const DOES_SRC = /(?:→\s*I|\band\s+I(?:['’]ll|\s+will|(?=\s+run\b)))\s+/.source;
const SAY_RE = new RegExp(String.raw`\bsay\s+[\x60"]?(?:go\b|\w+[\x60"]?,?\s+${DOES_SRC})`, "i");
const JOIN_RE = /(\bsay\s+(?!so\b)(?:"[^"]{1,30}"|\x60[^\x60]{1,30}\x60|\w+))\.\s+(I['’]ll)\b/i;
const WORD_SRC = String.raw`(?:["\x60]([^"\x60]{1,30})["\x60]|\*\*([^*]{1,30})\*\*|(?!(?:which|what|whether|when|if|so|how|where|who)\b)(\w+))`;
const VERB_SRC = "(?:say|reply)";
const CHOICE_RE = new RegExp(
	String.raw`\b${VERB_SRC}\s+${WORD_SRC}(?:(?:\s+to\b[^,]*)?,?\s+or\s+(?!(?:tell|give|name|send|paste|I|leave|let|run|drop)\b)|\s*,\s*${WORD_SRC}\s*(?:,|\s+or\b)|\s*\(or\s+["\x60*]*\w+["\x60*]*\))`,
	"i",
);

const REC_WORD_RE = new RegExp(String.raw`\b${VERB_SRC}\s+${WORD_SRC}\s*\(recommended\)`, "i");
const SAY_DOES_RE = new RegExp(
	String.raw`\b${VERB_SRC}\s+(?:the word|${WORD_SRC})(?:\s+when\b[^,]*)?\s*(?:\([^)]*\))?,?\s+${DOES_SRC}(.+)`,
	"i",
);
const APPROVE_DOES_RE = new RegExp(
	String.raw`^approve\b(?!\s+(?:Read|Bash|Write|Edit)\b)([^,(]*?)\s*(?:\([^)]*\))?,?(?:\s+or\s+[^,]+,)?\s+${DOES_SRC}(.+)`,
	"i",
);
const PLAIN_SAY_RE = new RegExp(
	String.raw`^(?:(?:when|once|after|if)\b[^,]*,\s*)?${VERB_SRC}\s+${WORD_SRC}(?:\s+(?:to|when|then)\b|\s*(?:[.,→]|$))`,
	"i",
);
const DOES_TAIL_RE = new RegExp(`${DOES_SRC}(.+)$`);

function cutFirstClause(raw: string): string {
	const first = raw.replace(/`/g, "").split(/(?<=[.?])(?<!\b(?:e\.g|i\.e)\.)\s|,\s+or\b/)[0];
	return first ?? "";
}

function wrapMatchedWord(match: RegExpMatchArray): string {
	return `\`${match[1] ?? match[2] ?? match[3] ?? ""}\``;
}

function extractAskedAction(nextLine: string): string | null {
	const recWord = nextLine.match(REC_WORD_RE);
	if (recWord) return wrapMatchedWord(recWord);

	const recId = nextLine.match(/\bI recommend\s+([A-Z0-9]{1,3})\b/);
	if (recId?.[1]) return recId[1];

	if (CHOICE_RE.test(nextLine) || /\bthen\s+say\b/i.test(nextLine)) return null;

	const questionOffer = nextLine.match(/^(?:want(?: me)? to|should I|shall I)\s+([^?]+)\?/i);
	if (questionOffer?.[1]) return questionOffer[1];

	if (/\bGo\?\s*$/.test(nextLine)) return "go";

	const sayDoes = nextLine.match(SAY_DOES_RE);
	if (sayDoes?.[4]) return sayDoes[4];

	const approveDoes = nextLine.match(APPROVE_DOES_RE);
	if (approveDoes?.[2]) {
		const target = approveDoes[1]?.trim();
		return `approve${target ? ` ${target}` : ""}, then ${approveDoes[2]}`;
	}

	const plainSay = nextLine.match(PLAIN_SAY_RE);
	if (plainSay) return wrapMatchedWord(plainSay);

	return null;
}

interface ParsedDecision {
	topic: string;
	rows: BallotRow[] | null;
	recommend: string;
	why: string;
	afterRecommend: boolean;
	isOptionsHeading: boolean;
}

export function formatBallotRowAnswer(row: BallotRow): string {
	return `${row.id}: ${swapVoice(row.text)}`;
}

function computeOfferSuggestion(rows: readonly BallotRow[], go: string): string | null {
	const directHit = rows.find((row) => row.id === go);
	if (directHit) return formatBallotRowAnswer(directHit);
	const picked = rows.find((row) => row.picked);
	if (rows.length < 2 || (go !== "go" && go !== picked?.id)) return go;
	return picked ? formatBallotRowAnswer(picked) : null;
}

/**
 * Parse a GEMINI.md assistant reply into an interactive BallotOffer.
 * Ignores fenced code blocks and `<details>` Tech proof blocks.
 */
export function parseBallotOffer(answer: string): BallotOffer | null {
	if (!answer.trim()) return null;

	let picks: string | null = null;
	let next: string | null = null;
	let otherAct: string | null = null;
	let fence = "";
	let detailsDepth = 0;
	const decisions: ParsedDecision[] = [];
	let current: ParsedDecision | null = null;
	let inTable = false;

	for (const line of answer.split("\n")) {
		const fenceMark = line.match(/^\s*(```|~~~)/)?.[1];
		if (fenceMark && (!fence || fence === fenceMark)) {
			fence = fence ? "" : fenceMark;
			continue;
		}
		if (fence) continue;

		if (/^\s*<details(?:\s|>)/i.test(line)) {
			detailsDepth += 1;
			continue;
		}
		if (detailsDepth > 0) {
			if (/^\s*<\/details\s*>/i.test(line)) {
				detailsDepth = Math.max(0, detailsDepth - 1);
			}
			continue;
		}

		if (/^#{1,6}\s/.test(line)) {
			if (current && /^#{2,4}\s+Recommendations?\s*$/i.test(line)) {
				inTable = false;
				continue;
			}
			const heading = line.match(
				/^#{2,4}\s+(?:Decision\b(?:\s+\d+)?|(?:\w+\s+)?([Oo]ptions)\b)(?:(?:\s*[—–:]|\s+-)\s*(.*))?\s*$/,
			);
			current = heading
				? {
						topic: heading[2] || (heading[1] ? "pick one" : ""),
						rows: null,
						recommend: "",
						why: "",
						afterRecommend: false,
						isOptionsHeading: Boolean(heading[1]),
					}
				: null;
			if (current) decisions.push(current);
			inTable = false;
			continue;
		}

		const rawCells = line.match(/^\|(.*)\|\s*$/)?.[1];
		if (current && rawCells !== undefined) {
			const cells = rawCells
				.split(/(?<!\\)\|/)
				.map((c) => c.replace(/\\\|/g, "|"))
				.map((c, idx) => (idx === 0 ? c.trim().replace(/^\*\*(.*)\*\*$/, "$1") : c.trim()));
			if (!current.rows) {
				current.rows = [];
				inTable = true;
			} else if (
				inTable &&
				current.rows.length < MAX_BALLOT_ROWS &&
				cells[0] &&
				/^(?:[A-Z]|\d{1,3})$/.test(cells[0]) &&
				cells[1]
			) {
				current.rows.push({ id: cells[0], text: cells[1], picked: false });
			}
			continue;
		}
		inTable = false;

		if (current) {
			const recMatch = line.match(/^\*\*Recommend:\s*(?:\*\*\s*)?([^*\s,]+)/);
			if (recMatch?.[1]) current.recommend = recMatch[1];

			const whyMatch = current.afterRecommend && !current.why ? line.match(/^\s*-\s*\*\*Why:\*\*\s*(.+)$/) : null;
			if (whyMatch?.[1]) {
				current.why = whyMatch[1].replace(/\*\*|`/g, "").trim();
			}
			current.afterRecommend = recMatch ? true : current.afterRecommend && line.trim() !== "";
		}

		const metaMatch = line.replace(JOIN_RE, "$1 and $2").match(/^(\*\*)?(Picks|Next):\1\s*(.+)$/);
		if (metaMatch?.[2] === "Picks" && metaMatch[3]) {
			picks = metaMatch[3].trim();
		} else if (metaMatch?.[3] && SAY_RE.test(metaMatch[3])) {
			next = metaMatch[3].trim();
			otherAct = null;
		} else if (metaMatch?.[3]) {
			const act = extractAskedAction(metaMatch[3].trim());
			if (act) {
				next = metaMatch[3].trim();
				otherAct = act;
			}
		}
	}

	const firstDecision = decisions.length === 1 ? decisions[0] : undefined;
	const lone = firstDecision?.rows?.length ? firstDecision : null;

	if (picks === null && next === null && !(lone?.topic && (!lone.isOptionsHeading || lone.recommend))) {
		return null;
	}

	const firstPickToken = picks?.split(/[\s,]+/)[0];
	const ids = lone?.rows?.map((r) => r.id) ?? [];
	const chosenId = lone && ids.includes(lone.recommend) ? lone.recommend : firstPickToken;
	const baseRows = lone?.rows ? lone.rows.map((r) => ({ ...r, picked: r.id === chosenId })) : [];
	const why = lone?.why ?? "";

	const sayOffset = next ? next.search(SAY_RE) : -1;
	const saidTail = otherAct ? undefined : next && sayOffset >= 0 ? next.slice(sayOffset) : undefined;
	const doesMatch = saidTail?.match(DOES_TAIL_RE);
	const rawAction = otherAct ?? doesMatch?.[1];
	const plainAction = rawAction ? cutFirstClause(rawAction) : "";

	const letterBeforeDoes =
		doesMatch && saidTail && doesMatch.index !== undefined
			? saidTail.slice(0, doesMatch.index).match(/\b[Ss]ay\s+[`"]?([A-Z])[`"]?,?\s*$/)?.[1]
			: undefined;

	const title = lone?.topic
		? toQuestionTitle(lone.topic)
		: plainAction
			? toQuestionTitle(plainAction)
			: picks !== null
				? toQuestionTitle(`go with ${picks}`)
				: next
					? `${next.charAt(0).toUpperCase()}${next.slice(1)}`
					: "Proceed?";

	const todo = rawAction ? cutFirstClause(swapVoice(rawAction)).replace(/[.:]$/, "") : "";
	const firstRow = baseRows[0];

	const go =
		picks !== null
			? todo && /^say\s+[`"]?go\b/i.test(saidTail ?? "")
				? `${picks}, then ${todo}`
				: picks
			: baseRows.length === 1 && firstRow
				? formatBallotRowAnswer(firstRow)
				: todo
					? `${letterBeforeDoes ? `${letterBeforeDoes}: ` : ""}${todo}`
					: "go";

	const namedOverride = [firstPickToken, letterBeforeDoes].find((id) => Boolean(id && ids.includes(id)));
	const conflictingRow =
		namedOverride && lone && ids.includes(lone.recommend) && namedOverride !== lone.recommend
			? baseRows.find((r) => r.id === namedOverride)
			: undefined;

	const finalRows = conflictingRow ? [] : baseRows;
	const finalGo = conflictingRow && go === conflictingRow.id ? formatBallotRowAnswer(conflictingRow) : go;
	const pickedRow = finalRows.find((r) => r.picked);
	const overridePrefix = picks ?? pickedRow?.id ?? "go";
	const suggestion = computeOfferSuggestion(finalRows, finalGo);

	if (finalRows.length < 2 && !suggestion) {
		return null;
	}

	return {
		title,
		rows: finalRows,
		why,
		go: finalGo,
		overridePrefix,
		suggestion,
	};
}

/** Build numbered 1..9 hotkey action items for an active BallotOffer. */
export function buildActionItems(offer: BallotOffer): BallotActionItem[] {
	const items: BallotActionItem[] = [];

	if (offer.rows.length >= 2) {
		const capped = offer.rows.slice(0, MAX_BALLOT_ROWS);
		for (let i = 0; i < capped.length; i++) {
			const row = capped[i];
			if (!row) continue;
			items.push({
				keyDigit: String(i + 1),
				kind: "send",
				label: `${row.id}. ${row.text}`,
				picked: row.picked,
				payload: formatBallotRowAnswer(row),
			});
		}
		if (items.length < 9) {
			items.push({
				keyDigit: String(items.length + 1),
				kind: "prefill",
				label: `${offer.overridePrefix}, but …`,
				picked: false,
				payload: `${offer.overridePrefix}, but `,
			});
		}
		return items;
	}

	const acceptPayload = offer.suggestion ?? offer.go;
	items.push({
		keyDigit: "1",
		kind: "send",
		label: acceptPayload,
		picked: true,
		payload: acceptPayload,
	});
	items.push({
		keyDigit: "2",
		kind: "prefill",
		label: `${offer.overridePrefix}, but …`,
		picked: false,
		payload: `${offer.overridePrefix}, but `,
	});
	return items;
}

/** Extract assistant plain text from a Pi session/agent message, returning "" if tool calls are present. */
export function extractPureAssistantText(msg: unknown): { text: string; hasToolCalls: boolean } {
	if (!msg || typeof msg !== "object") return { text: "", hasToolCalls: false };
	const record = msg as { role?: unknown; content?: unknown };
	if (record.role !== "assistant") return { text: "", hasToolCalls: false };

	if (typeof record.content === "string") {
		return { text: record.content, hasToolCalls: false };
	}
	if (!Array.isArray(record.content)) {
		return { text: "", hasToolCalls: false };
	}

	const parts: string[] = [];
	let hasToolCalls = false;
	for (const block of record.content) {
		if (!block || typeof block !== "object") continue;
		const b = block as { type?: unknown; text?: unknown };
		if (b.type === "toolCall" || b.type === "tool_use") {
			hasToolCalls = true;
		} else if (b.type === "text" && typeof b.text === "string") {
			parts.push(b.text);
		}
	}
	return { text: parts.join("\n"), hasToolCalls };
}
