/**
 * Tells Codenotch when an omp session is working or waiting on you.
 *
 * Install: copy to ~/.omp/agent/extensions/codenotch.ts and restart omp.
 *
 * While busy or waiting, the main session keeps ~/.omp/codenotch/<pid>.json fresh; idle, the file is
 * gone. Only the provider, model and session name leave the session, never a prompt or a reply.
 */
import { mkdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, join } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@oh-my-pi/pi-coding-agent";

const HEARTBEAT_MS = 5_000;

export default function codenotch(pi: ExtensionAPI) {
	const dir = join(homedir(), ".omp", "codenotch");
	const file = join(dir, `${process.pid}.json`);
	/** Open questions and approval prompts */
	const waiting = new Set<string>();
	let since = 0;
	let busy = false;

	const publish = (ctx: ExtensionContext) => {
		// The notch is optional: a failure here must never disturb the session.
		try {
			if (!busy && waiting.size === 0) {
				rmSync(file, { force: true });
				return;
			}
			mkdirSync(dir, { recursive: true });
			const body = JSON.stringify({
				provider: ctx.model?.provider,
				state: waiting.size > 0 ? "waiting" : "busy",
				name: pi.getSessionName() || basename(ctx.cwd),
				detail: ctx.model?.id ?? "",
				since,
			});
			writeFileSync(`${file}.tmp`, body);
			renameSync(`${file}.tmp`, file);
		} catch (error) {
			pi.logger.debug(`codenotch: ${error}`);
		}
	};

	/** Subagents share the process, so only the main session speaks for it. */
	const change = (ctx: ExtensionContext, update: () => void) => {
		if (ctx.agent.kind !== "main") return;
		update();
		publish(ctx);
	};

	pi.on("session_start", (_event, ctx) => {
		if (ctx.agent.kind !== "main") return;
		ctx.setInterval(() => {
			if (busy || waiting.size > 0) publish(ctx);
		}, HEARTBEAT_MS);
	});
	pi.on("agent_start", (_event, ctx) =>
		change(ctx, () => {
			busy = true;
			since = Date.now();
		}),
	);
	const idle = (ctx: ExtensionContext) =>
		change(ctx, () => {
			busy = false;
			waiting.clear();
		});
	pi.on("agent_end", (_event, ctx) => idle(ctx));
	pi.on("session_shutdown", (_event, ctx) => idle(ctx));
	pi.on("tool_execution_start", (event, ctx) => {
		if (event.toolName === "ask") change(ctx, () => waiting.add(event.toolCallId));
	});
	pi.on("tool_execution_end", (event, ctx) => {
		if (event.toolName === "ask") change(ctx, () => waiting.delete(event.toolCallId));
	});
	pi.on("tool_approval_requested", (event, ctx) => change(ctx, () => waiting.add(event.approvalId)));
	pi.on("tool_approval_resolved", (event, ctx) => change(ctx, () => waiting.delete(event.approvalId)));
}
