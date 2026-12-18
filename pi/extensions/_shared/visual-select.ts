/**
 * Contiguous Vim-style visual range selection anchored by stable item key.
 * Keys keep selections pinned across background refreshes without shifting targets.
 */
export class VisualRangeSelection {
	#anchorKey: string | null = null;

	get active(): boolean {
		return this.#anchorKey !== null;
	}

	get anchorKey(): string | null {
		return this.#anchorKey;
	}

	enter(anchorKey: string): void {
		this.#anchorKey = anchorKey;
	}

	toggle(anchorKey: string): boolean {
		if (this.active) {
			this.clear();
			return false;
		}
		this.enter(anchorKey);
		return true;
	}

	clear(): void {
		this.#anchorKey = null;
	}

	resolveIndices(keys: readonly string[], cursorIndex: number): Set<number> {
		if (!this.active || keys.length === 0) return new Set();
		const clampedCursor = Math.max(0, Math.min(keys.length - 1, cursorIndex));
		const anchorIdx = this.#anchorKey !== null ? keys.indexOf(this.#anchorKey) : -1;
		if (anchorIdx < 0) {
			// Anchor vanished during a live refresh; re-anchor on the cursor so range never drifts.
			this.#anchorKey = keys[clampedCursor] ?? null;
			return new Set([clampedCursor]);
		}
		const start = Math.min(anchorIdx, clampedCursor);
		const end = Math.max(anchorIdx, clampedCursor);
		const out = new Set<number>();
		for (let i = start; i <= end; i++) {
			out.add(i);
		}
		return out;
	}

	resolveItems<T>(items: readonly T[], getKey: (item: T) => string, cursorIndex: number): T[] {
		if (!this.active || items.length === 0) return [];
		const indices = this.resolveIndices(
			items.map((item) => getKey(item)),
			cursorIndex,
		);
		return items.filter((_item, idx) => indices.has(idx));
	}
}
