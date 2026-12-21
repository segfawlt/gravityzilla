export class AcpError extends Error {}

export class SignInRequired extends AcpError {}

const REASON_LIMIT = 300;

interface RequestErrorLike {
	code: number;
	message: string;
}

function isRequestErrorLike(error: unknown): error is RequestErrorLike {
	if (typeof error !== "object" || error === null) return false;
	const { code, message } = error as Record<string, unknown>;
	return typeof code === "number" && typeof message === "string";
}

export function reasonOf(error: unknown, fallback: string): string {
	if (error instanceof AcpError || error instanceof Error) return error.message.slice(0, REASON_LIMIT);
	if (isRequestErrorLike(error)) return error.message.slice(0, REASON_LIMIT);
	return fallback;
}
