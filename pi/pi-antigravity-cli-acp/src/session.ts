import type {
	AvailableCommand,
	ContentBlock,
	CreateElicitationRequest,
	CreateElicitationResponse,
	PermissionOption,
	PromptResponse,
	RequestPermissionRequest,
	RequestPermissionResponse,
	SessionConfigOption,
	SessionUpdate,
	ToolCallContent,
	ToolCallStatus,
	ToolCallUpdate,
	ToolKind,
} from "@agentclientprotocol/sdk/unstable";

import { isRecord } from "./guards.ts";
import { isPlanUpdate, nextPlan, type Plan } from "./plan.ts";

const CANCEL_GRACE_MS = 5000;

type OptionCategory = "model" | "thought_level" | "mode";

export interface AgentCommand {
	name: string;
	description: string;
	hint: string | undefined;
}

const COMMAND_LIMIT = 200;
const TEXT_LIMIT = 500;
const TITLE_LIMIT = 200;

function agentCommand(command: AvailableCommand): AgentCommand {
	const hint = command.input?.hint.slice(0, TEXT_LIMIT);
	return { name: command.name, description: command.description.slice(0, TEXT_LIMIT), hint };
}

export interface Choice {
	value: string;
	name: string;
	description: string | undefined;
}

export interface ToolView {
	readonly id: string;
	readonly kind: ToolKind;
	readonly title: string;
	readonly paths: readonly string[];
	readonly status: ToolCallStatus;
	readonly content: readonly ToolCallContent[];
	readonly rawInput: unknown;
	readonly rawOutput: unknown;
	readonly terminalOutput: string;
	readonly decision: "allowed" | "declined" | undefined;
	readonly settled: boolean;
}

export type TurnEvent =
	| { type: "text"; text: string }
	| { type: "thought"; text: string }
	| { type: "tool"; tool: ToolView }
	| { type: "end"; stopReason: PromptResponse["stopReason"]; usage: PromptResponse["usage"] }
	| { type: "failed"; message: string };

export interface AgentPort {
	prompt(sessionId: string, prompt: ContentBlock[]): Promise<PromptResponse>;
	cancel(sessionId: string): Promise<void>;
	setConfigOption(sessionId: string, configId: string, value: string): Promise<SessionConfigOption[]>;
}

export type SessionChange = "catalog" | "plan" | "status" | "title";

export interface SessionHooks {
	askPermission(
		tool: ToolView,
		options: PermissionOption[],
		signal: AbortSignal,
	): Promise<PermissionOption | undefined>;
	elicit(request: CreateElicitationRequest, signal: AbortSignal): Promise<CreateElicitationResponse>;
	changed(kind: SessionChange, sessionId: string): void;
}

type Stack<T> = { readonly head: T; readonly tail: Stack<T> } | undefined;

function reversed<T>(stack: Stack<T>): Stack<T> {
	let result: Stack<T>;
	for (let rest = stack; rest; rest = rest.tail) result = { head: rest.head, tail: result };
	return result;
}

export class Turn {
	#front: Stack<TurnEvent>;
	#back: Stack<TurnEvent>;
	#waiting: readonly (() => void)[] = [];

	push(event: TurnEvent) {
		this.#back = { head: event, tail: this.#back };
		for (const wake of this.#waiting) wake();
	}

	#peek(): TurnEvent | undefined {
		if (!this.#front) {
			this.#front = reversed(this.#back);
			this.#back = undefined;
		}
		return this.#front?.head;
	}

	#shift(): TurnEvent | undefined {
		const head = this.#peek();
		this.#front = this.#front?.tail;
		return head;
	}

	next(): Promise<TurnEvent>;
	next(signal: AbortSignal | undefined): Promise<TurnEvent | undefined>;
	async next(signal?: AbortSignal): Promise<TurnEvent | undefined> {
		for (;;) {
			const event = this.#shift();
			if (event || signal?.aborted) return event;
			await new Promise<void>((resolve) => {
				const wake = () => {
					this.#waiting = this.#waiting.filter((waiting) => waiting !== wake);
					signal?.removeEventListener("abort", wake);
					resolve();
				};
				this.#waiting = [...this.#waiting, wake];
				signal?.addEventListener("abort", wake, { once: true });
			});
		}
	}

	takeTool(): ToolView | undefined {
		const head = this.#peek();
		if (head?.type !== "tool") return undefined;
		this.#front = this.#front?.tail;
		return head.tool;
	}
}

type SelectOption = Extract<SessionConfigOption, { type: "select" }>;

function describeFailure(error: unknown): string {
	const text = error instanceof Error ? error.message : "The agent ended the request.";
	const data = error instanceof Error && "data" in error ? error.data : undefined;
	const { details } = isRecord(data) ? data : { details: undefined };
	return [text, typeof details === "string" ? details : ""].filter(Boolean).join(": ").slice(0, TEXT_LIMIT);
}

export class AcpSession {
	readonly id: string;
	readonly tier: string | undefined;
	readonly cwd: string;
	readonly workspaces: readonly string[];
	readonly variants: readonly string[];
	#title: string | undefined;
	#turns = 0;
	#options: SessionConfigOption[];
	#usage: { used: number; size: number } | undefined;
	#commands: readonly AgentCommand[] | undefined;
	#terminals = new Map<string, string>();
	#released = new Set<string>();
	#plan: Plan | undefined;
	#tools = new Map<string, ToolView>();
	#endedTools = new Set<string>();
	#watchers = new Map<string, ((tool: ToolView) => void)[]>();
	#turn: Turn | undefined;
	#halting: Promise<boolean> | undefined;
	#dialogs = new AbortController();
	#disposed = false;
	#port: AgentPort;
	#hooks: SessionHooks;

	constructor(
		id: string,
		initial: {
			options: SessionConfigOption[];
			tier: string | undefined;
			variants: string[];
			cwd: string;
			directories: readonly string[];
			turns: number;
		},
		port: AgentPort,
		hooks: SessionHooks,
	) {
		this.id = id;
		this.tier = initial.tier;
		this.variants = initial.variants;
		this.cwd = initial.cwd;
		this.workspaces = [initial.cwd, ...initial.directories];
		this.#turns = initial.turns;
		this.#options = initial.options;
		this.#port = port;
		this.#hooks = hooks;
	}

	get usage() {
		return this.#usage;
	}

	get turn() {
		return this.#turn;
	}

	get commands() {
		return this.#commands;
	}

	get plan() {
		return this.#plan;
	}

	get title() {
		return this.#title;
	}

	get turns() {
		return this.#turns;
	}

	#option(category: OptionCategory): SelectOption | undefined {
		return this.#options.find((o): o is SelectOption => o.type === "select" && (o.category ?? o.id) === category);
	}

	current(category: OptionCategory): string | undefined {
		return this.#option(category)?.currentValue;
	}

	choices(category: OptionCategory): Choice[] {
		const option = this.#option(category);
		if (!option) return [];
		return option.options
			.flatMap((entry) => ("options" in entry ? entry.options : [entry]))
			.map((o) => ({ value: o.value, name: o.name, description: o.description ?? undefined }));
	}

	async select(category: OptionCategory, value: string): Promise<"set" | "unchanged" | "unavailable"> {
		const option = this.#option(category);
		if (!option || !this.choices(category).some((c) => c.value === value)) return "unavailable";
		if (option.currentValue === value) return "unchanged";
		this.#options = await this.#port.setConfigOption(this.id, option.id, value);
		this.#hooks.changed("catalog", this.id);
		return this.current(category) === value ? "set" : "unavailable";
	}

	startTurn(prompt: ContentBlock[]): Turn {
		this.#dialogs.abort();
		const turn = new Turn();
		this.#turns += 1;
		this.#turn = turn;
		this.#halting = undefined;
		this.#settleTools();
		this.#endedTools = new Set(this.#tools.keys());
		this.#tools.clear();
		for (const id of this.#released) this.#terminals.delete(id);
		this.#released.clear();
		const dialogs = new AbortController();
		this.#dialogs = dialogs;
		const finish = (event: TurnEvent) => {
			dialogs.abort();
			if (this.#turn === turn || this.#turn === undefined) this.#settleTools();
			turn.push(event);
		};
		this.#port.prompt(this.id, prompt).then(
			(reply) => finish({ type: "end", stopReason: reply.stopReason, usage: reply.usage }),
			(error: unknown) => finish({ type: "failed", message: describeFailure(error) }),
		);
		return turn;
	}

	dispose() {
		if (this.#disposed) return;
		this.#disposed = true;
		this.#dialogs.abort();
		this.#settleTools();
		this.#terminals.clear();
		this.#tools.clear();
		this.#endedTools.clear();
		this.#watchers.clear();
		this.#released.clear();
	}

	async cancelTurn(): Promise<void> {
		if (!this.#turn) return;
		this.#dialogs.abort();
		await this.#port.cancel(this.id);
	}

	halt(graceMs = CANCEL_GRACE_MS): Promise<boolean> {
		const turn = this.#turn;
		if (!turn) return Promise.resolve(true);
		this.#halting ??= (async () => {
			const giveUp = new AbortController();
			const ended = (async () => {
				await this.cancelTurn();
				for (;;) {
					const event = await turn.next(giveUp.signal);
					if (!event) return false;
					if (event.type === "end" || event.type === "failed") return true;
				}
			})().catch(() => false);
			let timer: NodeJS.Timeout | undefined;
			const grace = new Promise<false>((resolve) => {
				timer = setTimeout(resolve, graceMs, false);
			});
			const confirmed = await Promise.race([ended, grace]);
			clearTimeout(timer);
			giveUp.abort();
			this.endTurn(turn);
			return confirmed;
		})();
		return this.#halting;
	}

	endTurn(turn: Turn | undefined) {
		if (this.#turn === turn) {
			this.#turn = undefined;
			this.#halting = undefined;
		}
	}

	watchTool(
		id: string,
		signal: AbortSignal | undefined,
		onChange: (tool: ToolView) => void,
	): Promise<ToolView | undefined> {
		const current = this.#tools.get(id);
		if (!current || current.settled || signal?.aborted) return Promise.resolve(current);
		return new Promise((resolve) => {
			const done = (tool: ToolView | undefined) => {
				this.#unwatch(id, watch);
				signal?.removeEventListener("abort", abort);
				resolve(tool);
			};
			const watch = (tool: ToolView) => {
				if (tool.settled) done(tool);
				else onChange(tool);
			};
			const abort = () => done(this.#tools.get(id));
			const list = this.#watchers.get(id);
			if (list) list.push(watch);
			else this.#watchers.set(id, [watch]);
			signal?.addEventListener("abort", abort, { once: true });
		});
	}

	#unwatch(id: string, watch: (tool: ToolView) => void) {
		const list = this.#watchers.get(id);
		if (!list) return;
		const left = list.filter((other) => other !== watch);
		if (left.length) this.#watchers.set(id, left);
		else this.#watchers.delete(id);
	}

	receive(update: SessionUpdate) {
		if (this.#disposed) return;
		if (update.sessionUpdate === "agent_message_chunk" || update.sessionUpdate === "agent_thought_chunk") {
			if (update.content.type !== "text") return;
			const type = update.sessionUpdate === "agent_message_chunk" ? "text" : "thought";
			this.#turn?.push({ type, text: update.content.text });
		} else if (update.sessionUpdate === "tool_call" || update.sessionUpdate === "tool_call_update") {
			if (!this.#tools.has(update.toolCallId) && this.#endedTools.has(update.toolCallId)) return;
			this.#mergeTool(update);
		} else if (update.sessionUpdate === "usage_update") {
			this.#usage = { used: update.used, size: update.size };
			this.#hooks.changed("status", this.id);
		} else if (update.sessionUpdate === "config_option_update") {
			this.#options = update.configOptions;
			this.#hooks.changed("catalog", this.id);
		} else if (update.sessionUpdate === "current_mode_update") {
			const mode = this.#option("mode");
			this.#options = this.#options.map((option) =>
				option === mode ? { ...mode, currentValue: update.currentModeId } : option,
			);
			this.#hooks.changed("catalog", this.id);
		} else if (isPlanUpdate(update)) {
			this.#plan = nextPlan(this.#plan, update);
			this.#hooks.changed("plan", this.id);
		} else if (update.sessionUpdate === "available_commands_update") {
			this.#commands = update.availableCommands.slice(0, COMMAND_LIMIT).map(agentCommand);
			this.#hooks.changed("catalog", this.id);
		} else if (update.sessionUpdate === "session_info_update") {
			if (update.title !== undefined) {
				this.#title =
					update.title
						?.replace(/[\r\n]+/g, " ")
						.trim()
						.slice(0, TITLE_LIMIT)
						.trim() || undefined;
				this.#hooks.changed("title", this.id);
			} else {
				this.#hooks.changed("status", this.id);
			}
		}
	}

	async permission(request: RequestPermissionRequest): Promise<RequestPermissionResponse> {
		const status = this.#tools.get(request.toolCall.toolCallId)?.status ?? "pending";
		const tool = this.#upsertTool(request.toolCall, status);
		const { signal } = this.#dialogs;
		const choice = await this.#hooks.askPermission(tool, request.options, signal).catch(() => undefined);
		if (signal.aborted) return { outcome: { outcome: "cancelled" } };
		const picked =
			request.options.find((o) => o.optionId === choice?.optionId) ??
			request.options.find((o) => o.kind === "reject_once");
		const latest = this.#tools.get(tool.id) ?? tool;
		this.#publish({
			...latest,
			decision: picked?.kind.startsWith("allow") ? "allowed" : "declined",
		});
		return picked
			? { outcome: { outcome: "selected", optionId: picked.optionId } }
			: { outcome: { outcome: "cancelled" } };
	}

	async elicit(request: CreateElicitationRequest): Promise<CreateElicitationResponse> {
		const { signal } = this.#dialogs;
		const cancel: CreateElicitationResponse = { action: "cancel" };
		const reply = await this.#hooks.elicit(request, signal).catch(() => cancel);
		return signal.aborted ? cancel : reply;
	}

	#mergeTool(patch: ToolCallUpdate): ToolView {
		const status = patch.status ?? this.#tools.get(patch.toolCallId)?.status ?? "pending";
		return this.#upsertTool(patch, status);
	}

	#upsertTool(patch: ToolCallUpdate, status: ToolCallStatus): ToolView {
		const previous = this.#tools.get(patch.toolCallId);
		const content = patch.content ?? previous?.content ?? [];
		const tool: ToolView = {
			id: patch.toolCallId,
			kind: patch.kind ?? previous?.kind ?? "other",
			title: patch.title ?? previous?.title ?? "",
			paths: patch.locations?.map((l) => l.path) ?? previous?.paths ?? [],
			status,
			content,
			rawInput: patch.rawInput ?? previous?.rawInput,
			rawOutput: patch.rawOutput ?? previous?.rawOutput,
			terminalOutput: this.#terminalOutputOf(content),
			decision: previous?.decision,
			settled: previous?.settled === true || status === "completed" || status === "failed",
		};
		this.#publish(tool);
		if (!previous) this.#turn?.push({ type: "tool", tool });
		return tool;
	}

	#terminalOutputOf(content: readonly ToolCallContent[]): string {
		return content
			.flatMap((item) => (item.type === "terminal" ? [this.#terminals.get(item.terminalId) ?? ""] : []))
			.join("\n");
	}

	terminalOutput(terminalId: string, output: string) {
		if (this.#disposed) return;
		this.#terminals.set(terminalId, output);
		for (const tool of this.#tools.values()) {
			const shows = tool.content.some((item) => item.type === "terminal" && item.terminalId === terminalId);
			if (shows) this.#publish({ ...tool, terminalOutput: this.#terminalOutputOf(tool.content) });
		}
	}

	releaseTerminal(terminalId: string) {
		if (this.#disposed) return;
		this.#released.add(terminalId);
	}

	#settleTools() {
		for (const tool of this.#tools.values()) {
			if (!tool.settled) this.#publish({ ...tool, settled: true });
		}
	}

	#publish(tool: ToolView) {
		this.#tools.set(tool.id, tool);
		for (const watch of [...(this.#watchers.get(tool.id) ?? [])]) watch(tool);
	}
}
