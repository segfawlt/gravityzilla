import type {
	CreateElicitationRequest,
	CreateElicitationResponse,
	ElicitationContentValue,
} from "@agentclientprotocol/sdk/unstable";
import type { ExtensionUIContext } from "@earendil-works/pi-coding-agent";
import { z } from "zod";

import { isRecord } from "./guards.ts";
import { pick, uniqueLabels } from "./pick.ts";

export type Dialogs = Pick<ExtensionUIContext, "select" | "input">;

const FIELD_LIMIT = 20;
const TRIES = 3;
const PATTERN_LIMIT = 256;

const NO_ANSWER = "No answer";
const CANCEL: CreateElicitationResponse = { action: "cancel" };
const DECLINE: CreateElicitationResponse = { action: "decline" };

type Answer = { value: ElicitationContentValue } | "skip" | "cancel";
type Parsed = { value: ElicitationContentValue } | { problem: string };
type Choice = { readonly value: string; readonly label: string };
type Candidate = { readonly name: string; readonly value: string; readonly isLabel: boolean };

type FieldKind =
	| { readonly type: "boolean" }
	| { readonly type: "select"; readonly listed: readonly Choice[] }
	| {
			readonly type: "multiSelect";
			readonly hint: string;
			readonly candidates: readonly Candidate[];
			readonly schema: z.ZodType<string[]>;
	  }
	| { readonly type: "number"; readonly hint: string; readonly schema: z.ZodType<number> }
	| { readonly type: "text"; readonly schema: z.ZodType<string> };

interface Field {
	readonly key: string;
	readonly title: string;
	readonly required: boolean;
	readonly kind: FieldKind;
}

const FORMATS: Readonly<Record<string, z.ZodType<string, string>>> = {
	email: z.email({ error: "an email address" }),
	uri: z.url({ error: "a URL" }),
	date: z.iso.date({ error: "a date such as 2026-11-25" }),
	"date-time": z.iso.datetime({
		offset: true,
		error: "a date and time such as 2026-11-25T10:00:00Z",
	}),
};

const boundOf = (value: unknown) => (typeof value === "number" ? value : undefined);

function describe(key: string, property: Record<string, unknown>): string {
	const { title, description } = property;
	const heading = typeof title === "string" ? title : key;
	const detail = typeof description === "string" ? `: ${description}` : "";
	return `${heading}${detail}`;
}

function extractChoices(schema: Record<string, unknown>): Choice[] | undefined {
	const { items } = schema;
	const { oneOf, anyOf, enum: enumerated } = isRecord(items) ? items : schema;
	const titled = oneOf ?? anyOf;
	const found = Array.isArray(titled)
		? titled.flatMap((option: unknown) => {
				if (!isRecord(option)) return [];
				const { const: value, title } = option;
				return typeof value === "string" ? [{ value, label: typeof title === "string" ? title : value }] : [];
			})
		: Array.isArray(enumerated)
			? enumerated.flatMap((value: unknown) => (typeof value === "string" ? [{ value, label: value }] : []))
			: undefined;
	if (!found) return undefined;
	const labels = uniqueLabels(found.map(({ label }) => label));
	return found.map(({ value, label }, index) => ({ value, label: labels[index] ?? label }));
}

function compileNumber(schema: Record<string, unknown>, integer: boolean): FieldKind {
	const kind = integer ? "a whole number" : "a number";
	const base = z.coerce.number({ error: kind });
	const whole = integer ? base.int({ error: kind }) : base;
	const { minimum: rawMinimum, maximum: rawMaximum } = schema;
	const minimum = boundOf(rawMinimum);
	const maximum = boundOf(rawMaximum);
	const atLeast = minimum === undefined ? whole : whole.min(minimum, { error: `at least ${minimum}` });
	const atMost = maximum === undefined ? atLeast : atLeast.max(maximum, { error: `at most ${maximum}` });
	const hint = minimum !== undefined && maximum !== undefined ? `from ${minimum} to ${maximum}` : "";
	return { type: "number", hint, schema: atMost };
}

function parseQuantifier(
	pattern: string,
	index: number,
): { end: number; repeatsMultiple: boolean; isVariable: boolean } | undefined {
	const ch = pattern[index];
	if (ch === "+" || ch === "*") return { end: index + 1, repeatsMultiple: true, isVariable: true };
	if (ch === "?") return { end: index + 1, repeatsMultiple: false, isVariable: true };
	if (ch !== "{") return undefined;
	const match = /^\{(\d+)(?:,(\d*))?\}/.exec(pattern.slice(index));
	if (!match) return undefined;
	const min = Number(match[1]);
	const maxText = match[2];
	const repeatsMultiple = maxText === undefined ? min > 1 : maxText === "" || Number(maxText) > 1;
	const isVariable = maxText !== undefined ? maxText === "" || Number(maxText) !== min : false;
	return { end: index + match[0].length, repeatsMultiple, isVariable };
}

function hasNestedQuantifier(pattern: string): boolean {
	type GroupState = { hasQuantifier: boolean; hasAlternation: boolean; hasVariableQuantifier: boolean };
	const stack: GroupState[] = [];
	let inCharClass = false;
	let justClosed: GroupState | undefined;
	for (let i = 0; i < pattern.length; i++) {
		const ch = pattern[i];
		if (ch === "\\") {
			i += 1;
			justClosed = undefined;
			continue;
		}
		if (inCharClass) {
			if (ch === "]") inCharClass = false;
			justClosed = undefined;
			continue;
		}
		if (ch === "[") {
			inCharClass = true;
			justClosed = undefined;
			continue;
		}
		if (ch === "(") {
			stack.push({ hasQuantifier: false, hasAlternation: false, hasVariableQuantifier: false });
			justClosed = undefined;
			continue;
		}
		if (ch === ")") {
			const closed = stack.pop();
			if (closed) {
				const parent = stack.at(-1);
				if (parent) {
					if (closed.hasQuantifier) parent.hasQuantifier = true;
					if (closed.hasVariableQuantifier) parent.hasVariableQuantifier = true;
				}
			}
			justClosed = closed;
			continue;
		}
		if (ch === "|") {
			const top = stack.at(-1);
			if (top) top.hasAlternation = true;
			justClosed = undefined;
			continue;
		}
		const quantifier = parseQuantifier(pattern, i);
		if (quantifier) {
			const top = stack.at(-1);
			if (quantifier.repeatsMultiple) {
				if (
					justClosed &&
					(justClosed.hasQuantifier || justClosed.hasAlternation || justClosed.hasVariableQuantifier)
				) {
					return true;
				}
				if (top) top.hasQuantifier = true;
			}
			if (quantifier.isVariable && top) top.hasVariableQuantifier = true;
			i = quantifier.end - 1;
			justClosed = undefined;
			continue;
		}
		justClosed = undefined;
	}
	return false;
}

function safeRegex(rawPattern: string): RegExp | undefined {
	if (rawPattern.length > PATTERN_LIMIT || hasNestedQuantifier(rawPattern)) return undefined;
	try {
		return new RegExp(rawPattern, "u");
	} catch {
		return undefined;
	}
}

function compileText(schema: Record<string, unknown>): FieldKind {
	const { minLength: rawMinLength, maxLength: rawMaxLength, pattern: rawPattern, format: rawFormat } = schema;
	const minLength = boundOf(rawMinLength);
	const maxLength = boundOf(rawMaxLength);
	const base = z.string();
	const atLeast = minLength === undefined ? base : base.min(minLength, { error: `at least ${minLength} characters` });
	const atMost =
		maxLength === undefined ? atLeast : atLeast.max(maxLength, { error: `at most ${maxLength} characters` });
	const pattern = typeof rawPattern === "string" ? safeRegex(rawPattern) : undefined;
	const shaped =
		pattern === undefined ? atMost : atMost.regex(pattern, { error: `in the form ${String(rawPattern)}` });
	const format = typeof rawFormat === "string" ? rawFormat : "";
	const known = Object.hasOwn(FORMATS, format) ? FORMATS[format] : undefined;
	return { type: "text", schema: known ? shaped.pipe(known) : shaped };
}

function compileMultiSelect(schema: Record<string, unknown>, listed: readonly Choice[]): FieldKind {
	const { minItems: rawMinItems, maxItems: rawMaxItems, uniqueItems } = schema;
	const minItems = boundOf(rawMinItems);
	const maxItems = boundOf(rawMaxItems);
	const base =
		uniqueItems === true
			? z.array(z.string()).refine((chosen) => new Set(chosen).size === chosen.length, { error: "each choice once" })
			: z.array(z.string());
	const atLeast = minItems === undefined ? base : base.min(minItems, { error: `at least ${minItems}` });
	const atMost = maxItems === undefined ? atLeast : atLeast.max(maxItems, { error: `at most ${maxItems}` });
	const candidates: Candidate[] = [
		...listed.map(({ value, label }) => ({ name: label, value, isLabel: true })),
		...listed.map(({ value }) => ({ name: value, value, isLabel: false })),
	]
		.filter(({ name }) => name !== "")
		.toSorted((a, b) => b.name.length - a.name.length || Number(b.isLabel) - Number(a.isLabel));
	return {
		type: "multiSelect",
		hint: `comma-separated: ${listed.map((choice) => choice.label).join(", ")}`,
		candidates,
		schema: atMost,
	};
}

function compileField(key: string, property: unknown, required: boolean): Field | undefined {
	if (!isRecord(property)) return undefined;
	const { type } = property;
	const title = describe(key, property);
	if (type === "boolean") return { key, title, required, kind: { type: "boolean" } };
	if (type === "integer" || type === "number")
		return { key, title, required, kind: compileNumber(property, type === "integer") };
	if (type === "string") {
		const listed = extractChoices(property);
		return { key, title, required, kind: listed ? { type: "select", listed } : compileText(property) };
	}
	if (type === "array") {
		const listed = extractChoices(property);
		return listed ? { key, title, required, kind: compileMultiSelect(property, listed) } : undefined;
	}
	return undefined;
}

function compileForm(properties: Record<string, unknown>, listedRequired: unknown): Field[] | undefined {
	const required = Array.isArray(listedRequired) ? listedRequired : [];
	const fields: Field[] = [];
	for (const [key, property] of Object.entries(properties)) {
		const field = compileField(key, property, required.includes(key));
		if (!field) return undefined;
		fields.push(field);
	}
	return fields;
}

export async function answerElicitation(
	request: CreateElicitationRequest,
	dialogs: Dialogs,
	signal: AbortSignal,
): Promise<CreateElicitationResponse> {
	if (signal.aborted) return CANCEL;
	const options = { signal };
	if (request.mode === "url" && "url" in request && typeof request.url === "string") {
		const picked = await dialogs.select(`${request.message}\n${request.url}`, ["Continue", "Decline"], options);
		if (picked === undefined) return CANCEL;
		return picked === "Continue" ? { action: "accept" } : DECLINE;
	}
	const schema = "requestedSchema" in request ? request.requestedSchema : undefined;
	if (!isRecord(schema)) return DECLINE;
	const { properties: rawProperties, required } = schema;
	const properties = isRecord(rawProperties) ? rawProperties : {};
	if (Object.keys(properties).length > FIELD_LIMIT) return DECLINE;
	const fields = compileForm(properties, required);
	if (!fields) return DECLINE;
	const picked = await dialogs.select(request.message, ["Answer", "Decline"], options);
	if (picked === undefined) return CANCEL;
	if (picked === "Decline") return DECLINE;
	const answers: [string, ElicitationContentValue][] = [];
	for (const field of fields) {
		const answer = await ask(field, dialogs, signal);
		if (answer === "cancel") return CANCEL;
		if (answer !== "skip") answers.push([field.key, answer.value]);
	}
	return { action: "accept", content: Object.fromEntries(answers) };
}

function parsedWith(schema: z.ZodType<ElicitationContentValue>, answer: unknown): Parsed {
	const parsed = schema.safeParse(answer);
	return parsed.success
		? { value: parsed.data }
		: { problem: parsed.error.issues[0]?.message ?? "not a valid answer" };
}

function readChoices(text: string, candidates: readonly Candidate[]): (string | undefined)[] {
	const values: (string | undefined)[] = [];
	let rest = text.trim();
	while (rest !== "") {
		const matched = candidates.find(
			({ name }) => rest.startsWith(name) && /^(,|$)/.test(rest.slice(name.length).trimStart()),
		);
		if (matched) {
			values.push(matched.value);
			rest = rest.slice(matched.name.length).trimStart();
		} else if (rest.startsWith(",")) {
			rest = rest.replace(/^[\s,]+/, "");
		} else {
			values.push(undefined);
			const nextComma = rest.indexOf(",");
			rest = nextComma < 0 ? "" : rest.slice(nextComma);
		}
	}
	return values;
}

async function selectOne(
	field: Field,
	listed: readonly { value: ElicitationContentValue; label: string }[],
	dialogs: Dialogs,
	signal: AbortSignal,
): Promise<Answer> {
	const offered: ({ value: ElicitationContentValue; label: string } | { skip: true; label: string })[] = field.required
		? [...listed]
		: [...listed, { skip: true, label: NO_ANSWER }];
	const chosen = await pick(dialogs, field.title, offered, ({ label }) => label, signal);
	if (!chosen) return "cancel";
	return "skip" in chosen ? "skip" : { value: chosen.value };
}

async function typed(
	field: Field,
	hint: string,
	dialogs: Dialogs,
	signal: AbortSignal,
	parse: (text: string) => Parsed,
): Promise<Answer> {
	let problem: string | undefined;
	for (let attempt = 0; attempt < TRIES; attempt++) {
		const notes = [hint, problem && `try again: ${problem}`].filter(Boolean).join("; ");
		const title = notes ? `${field.title} (${notes})` : field.title;
		const text = await dialogs.input(title, undefined, { signal });
		if (text === undefined) return "cancel";
		const answer = text.trim();
		if (answer === "" && !field.required) return "skip";
		const parsed = answer === "" ? { problem: "an answer is required" } : parse(answer);
		if ("value" in parsed) return parsed;
		problem = parsed.problem;
	}
	return "cancel";
}

async function ask(field: Field, dialogs: Dialogs, signal: AbortSignal): Promise<Answer> {
	const { kind } = field;
	if (kind.type === "boolean") {
		return selectOne(
			field,
			[
				{ value: true, label: "Yes" },
				{ value: false, label: "No" },
			],
			dialogs,
			signal,
		);
	}
	if (kind.type === "select") return selectOne(field, kind.listed, dialogs, signal);
	if (kind.type === "multiSelect") {
		return typed(field, kind.hint, dialogs, signal, (text) => {
			const values = readChoices(text, kind.candidates);
			if (values.some((value) => value === undefined)) return { problem: "choose from the list" };
			return parsedWith(kind.schema, values);
		});
	}
	if (kind.type === "number") return typed(field, kind.hint, dialogs, signal, (text) => parsedWith(kind.schema, text));
	return typed(field, "", dialogs, signal, (text) => parsedWith(kind.schema, text));
}
