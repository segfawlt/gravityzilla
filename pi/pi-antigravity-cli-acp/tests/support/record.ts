export function recorder<T>() {
	let items: readonly T[] = [];
	return {
		record(item: T) {
			items = [...items, item];
		},
		all: () => items,
	};
}

export function answering<T>(answers: readonly T[]) {
	let left = answers;
	return () => {
		const [next, ...rest] = left;
		if (left.length === 0) throw new Error(`asked more than the ${answers.length} scripted answers`);
		left = rest;
		return next;
	};
}
