import type { ExtensionUIContext } from "@earendil-works/pi-coding-agent";

export function uniqueLabels(
	labels: readonly string[],
	numbered: (label: string, n: number) => string = (label, n) => `${label} (${n})`,
): string[] {
	const used = new Set<string>();
	return labels.map((label, index) => {
		let shown = label;
		if (used.has(label)) {
			let n = index + 1;
			while (used.has(numbered(label, n))) n++;
			shown = numbered(label, n);
		}
		used.add(shown);
		return shown;
	});
}

export async function pick<T>(
	ui: Pick<ExtensionUIContext, "select">,
	title: string,
	items: readonly T[],
	labelsFor: readonly string[] | ((item: T) => string),
	signal?: AbortSignal,
	numbered?: (label: string, n: number) => string,
): Promise<T | undefined> {
	const raw = typeof labelsFor === "function" ? items.map(labelsFor) : labelsFor;
	const labels = uniqueLabels(raw, numbered);
	const picked = await ui.select(title, labels, signal && { signal });
	return picked === undefined ? undefined : items[labels.indexOf(picked)];
}
