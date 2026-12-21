type CharClass = "space" | "word" | "punct";

function isHighSurrogate(code: number): boolean {
	return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
	return code >= 0xdc00 && code <= 0xdfff;
}

function clampCursor(str: string, cursor: number): number {
	const pos = Math.max(0, Math.min(str.length, Math.trunc(cursor)));
	if (pos > 0 && pos < str.length && isLowSurrogate(str.charCodeAt(pos)) && isHighSurrogate(str.charCodeAt(pos - 1))) {
		return pos - 1;
	}
	return pos;
}

function prevCodePoint(str: string, pos: number): number {
	if (pos <= 0) return 0;
	if (pos >= 2 && isLowSurrogate(str.charCodeAt(pos - 1)) && isHighSurrogate(str.charCodeAt(pos - 2))) {
		return pos - 2;
	}
	return pos - 1;
}

function nextCodePoint(str: string, pos: number): number {
	if (pos >= str.length) return str.length;
	if (pos + 1 < str.length && isHighSurrogate(str.charCodeAt(pos)) && isLowSurrogate(str.charCodeAt(pos + 1))) {
		return pos + 2;
	}
	return pos + 1;
}

function classifyChar(ch: string): CharClass {
	if (/^\s$/u.test(ch)) return "space";
	if (/^[\p{L}\p{N}_]$/u.test(ch)) return "word";
	return "punct";
}

export function findWordBoundaryLeft(input: string, cursor: number): number {
	let pos = clampCursor(input, cursor);
	if (pos <= 0) return 0;

	while (pos > 0) {
		const prev = prevCodePoint(input, pos);
		if (classifyChar(input.slice(prev, pos)) !== "space") break;
		pos = prev;
	}
	if (pos <= 0) return 0;

	const firstPrev = prevCodePoint(input, pos);
	const targetClass = classifyChar(input.slice(firstPrev, pos));
	pos = firstPrev;

	while (pos > 0) {
		const prev = prevCodePoint(input, pos);
		if (classifyChar(input.slice(prev, pos)) !== targetClass) break;
		pos = prev;
	}
	return pos;
}

export function findWordBoundaryRight(input: string, cursor: number): number {
	let pos = clampCursor(input, cursor);
	if (pos >= input.length) return input.length;

	while (pos < input.length) {
		const next = nextCodePoint(input, pos);
		if (classifyChar(input.slice(pos, next)) !== "space") break;
		pos = next;
	}
	if (pos >= input.length) return input.length;

	const firstNext = nextCodePoint(input, pos);
	const targetClass = classifyChar(input.slice(pos, firstNext));
	pos = firstNext;

	while (pos < input.length) {
		const next = nextCodePoint(input, pos);
		if (classifyChar(input.slice(pos, next)) !== targetClass) break;
		pos = next;
	}
	return pos;
}

export function deleteWordBackward(input: string, cursor = input.length): { input: string; cursor: number } {
	const pos = clampCursor(input, cursor);
	if (pos <= 0) return { input, cursor: 0 };
	const start = findWordBoundaryLeft(input, pos);
	return {
		input: input.slice(0, start) + input.slice(pos),
		cursor: start,
	};
}

export function deleteWordForward(input: string, cursor: number): { input: string; cursor: number } {
	const pos = clampCursor(input, cursor);
	if (pos >= input.length) return { input, cursor: input.length };
	const end = findWordBoundaryRight(input, pos);
	return {
		input: input.slice(0, pos) + input.slice(end),
		cursor: pos,
	};
}
