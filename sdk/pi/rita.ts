// rita for pi (https://pi.dev): hands pi's tool calls to rita through the `raw` hook adapter.
//
//   pi -e sdk/pi/rita.ts            or copy it to ~/.pi/agent/extensions/rita.ts
//
// Each tool call goes to `rita hook pre_tool --adapter raw` before it runs; rita's warnings are
// appended to the tool's result so the agent reads them, and a deny or ask (only possible with
// blocking switched on, never in a 0.x release) blocks the call with rita's reason. If rita cannot
// be reached the call goes ahead: rita failing never stops the agent. RITA_BIN names the binary.
import { spawnSync } from "node:child_process";

// pi's tool names and inputs, in the shapes rita's rules are written for (Claude Code's).
const TOOLS: Record<string, string> = { bash: "Bash", read: "Read", write: "Write", edit: "Edit", grep: "Grep", find: "Glob", ls: "LS" };

function toolInput(name: string, input: any): any {
  if (input && typeof input.path === "string" && ["read", "write", "edit"].includes(name)) {
    return { ...input, file_path: input.path };
  }
  return input ?? {};
}

export default function (pi: any) {
  const session = `pi-${process.pid}-${Date.now()}`;
  const warnings = new Map<string, string>();

  function hook(event: string, input: Record<string, unknown>): { code: number | null; out: any } {
    const body = JSON.stringify({ session, input: { agent: "pi", cwd: process.cwd(), ...input } });
    const p = spawnSync(process.env.RITA_BIN || "rita", ["hook", event, "--adapter", "raw"], {
      input: body, encoding: "utf8", timeout: 15000,
    });
    try {
      return { code: p.status, out: JSON.parse(p.stdout || "{}") };
    } catch {
      return { code: p.status, out: {} };
    }
  }

  pi.on("session_start", async () => {
    hook("session_start", { source: "startup" });
  });

  pi.on("tool_call", async (event: any) => {
    const tool_name = TOOLS[event.toolName] ?? event.toolName;
    const { out } = hook("pre_tool", { tool_name, tool_input: toolInput(event.toolName, event.input) });
    if (out.decision === "deny" || out.decision === "ask") {
      return { block: true, reason: out.reason || "[rita] This call is held for the operator." };
    }
    const context = Array.isArray(out.context) ? out.context.filter(Boolean) : [];
    if (context.length) warnings.set(event.toolCallId, context.join("\n"));
  });

  pi.on("tool_result", async (event: any) => {
    const tool_name = TOOLS[event.toolName] ?? event.toolName;
    hook("post_tool", { tool_name, tool_input: toolInput(event.toolName, event.input) });
    const note = warnings.get(event.toolCallId);
    if (!note) return;
    warnings.delete(event.toolCallId);
    return { content: [...(event.content ?? []), { type: "text", text: note }] };
  });

  pi.on("agent_end", async () => {
    hook("turn_end", {});
  });
}
