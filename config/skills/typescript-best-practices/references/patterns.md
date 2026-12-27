# TypeScript Patterns Reference

Concrete examples backing `SKILL.md`.

## 1. Branded IDs (Validated Once at Boundary)

```ts
export type SessionId = string & { readonly __brand: "SessionId" };

export function isSessionId(value: string): value is SessionId {
	return /^[0-9a-f-]{36}$/i.test(value);
}

export function parseSessionId(raw: unknown): SessionId {
	if (typeof raw !== "string" || !isSessionId(raw)) {
		throw new TypeError(`Invalid SessionId: ${String(raw)}`);
	}
	return raw;
}
```

## 2. Discriminated Unions + Exhaustive `never`

```ts
export type SyncState =
	| { kind: "idle" }
	| { kind: "ready"; payload: Uint8Array }
	| { kind: "failed"; reason: string };

export function describeSync(state: SyncState): string {
	switch (state.kind) {
		case "idle":
			return "Waiting";
		case "ready":
			return `Loaded ${state.payload.byteLength} bytes`;
		case "failed":
			return `Error: ${state.reason}`;
		default: {
			const _exhaustive: never = state;
			return _exhaustive;
		}
	}
}
```

## 3. Constructive Types vs Total Operations

```ts
export type NonEmpty<T> = [T, ...T[]];

export function isNonEmpty<T>(items: T[]): items is NonEmpty<T> {
	return items.length > 0;
}

// Keep T[] when total (e.g., reduce with initial value); require NonEmpty<T> when partiality would force `!`.
export function firstItem<T>(items: NonEmpty<T>): T {
	return items[0];
}
```

## 4. `satisfies` Without Widening

```ts
const ROUTES = {
	status: "/v1/status",
	sessions: "/v1/sessions",
} satisfies Record<string, `/${string}`>;
```
