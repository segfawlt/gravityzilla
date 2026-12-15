import type { ExtensionUIContext } from "@earendil-works/pi-coding-agent";

import type { AcpClient, SignInMethod } from "./client.ts";
import { pick } from "./pick.ts";

export async function signIn(
	client: Pick<AcpClient, "signInMethods" | "signIn">,
	pane: { hasUI: boolean; ui: Pick<ExtensionUIContext, "select"> } | undefined,
	title: string,
	signal?: AbortSignal,
): Promise<SignInMethod | undefined> {
	const methods = client.signInMethods;
	if (!pane?.hasUI || methods.length === 0) return undefined;
	const method = await pick(
		pane.ui,
		title,
		methods,
		(entry) => (entry.description ? `${entry.name} — ${entry.description}` : entry.name),
		signal,
	);
	signal?.throwIfAborted();
	if (method) await client.signIn(method.id);
	return method;
}
