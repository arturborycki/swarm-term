// swarmctl agent-hook pi: written by `swarmctl agents install`, which replaces it.
// Gives Swarm (https://swarm-term.com) Pi's reply and token use when a run ends. Pi itself tells
// the terminal when it's working, waiting for you or done. Outside a Swarm session this does nothing.
import { spawn } from "node:child_process";

const SWARMCTL = "@SWARMCTL@";

export default function (pi: any) {
	if (!process.env.SWARM_SESSION_ID) return;

	pi.on("agent_settled", (event: any, ctx: any) => {
		// Not for a helper that runs without a screen: its reply isn't the session's.
		if (event.aborted || ctx.mode !== "tui") return;
		const answers = ctx.sessionManager
			.getBranch()
			.filter((e: any) => e.type === "message" && e.message.role === "assistant")
			.map((e: any) => e.message);
		const newest = answers.at(-1);
		if (!newest) return;
		const reply = newest.content
			.filter((c: any) => c.type === "text")
			.map((c: any) => c.text)
			.join("\n");
		const now = ctx.getContextUsage?.();
		const usage = { model: newest.model, context: now?.tokens ?? 0, window: now?.contextWindow, input: 0, cached: 0, output: 0 };
		for (const { usage: u } of answers) {
			usage.input += (u?.input ?? 0) + (u?.cacheWrite ?? 0);
			usage.cached += u?.cacheRead ?? 0;
			usage.output += u?.output ?? 0;
		}
		const hook = spawn(SWARMCTL, ["agent-hook", "pi"], { stdio: ["pipe", "ignore", "ignore"] });
		hook.on("error", () => {});
		hook.stdin.on("error", () => {});
		hook.stdin.end(
			JSON.stringify({ event: "done", session_id: ctx.sessionManager.getSessionId(), cwd: ctx.cwd, reply, usage }),
		);
	});
}
