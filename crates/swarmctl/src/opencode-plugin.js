// swarmctl agent-hook opencode: written by `swarmctl agents install`, which replaces it.
// Tells Swarm (https://swarm-term.com) when OpenCode is working, waiting for you or done.
// Outside a Swarm session it does nothing.
import { spawn } from "node:child_process"

const SWARMCTL = "@SWARMCTL@"

export const Swarm = async ({ client, directory }) => {
  if (!process.env.SWARM_SESSION_ID) return {}

  // One report at a time, so that they arrive in order.
  let last = Promise.resolve()
  const report = (event) => {
    last = last.then(
      () =>
        new Promise((done) => {
          const hook = spawn(SWARMCTL, ["agent-hook", "opencode"], { stdio: ["pipe", "ignore", "ignore"] })
          hook.on("error", done)
          hook.on("close", done)
          hook.stdin.on("error", () => {})
          hook.stdin.end(JSON.stringify({ cwd: directory, ...event }))
        }),
    )
    return last
  }

  // Sessions that helper agents work in: their end isn't the end of the work.
  const helpers = new Map()
  const isHelper = async (id) => {
    if (!helpers.has(id)) {
      const found = await client.session.get({ path: { id } }).catch(() => undefined)
      helpers.set(id, Boolean(found?.data?.parentID))
    }
    return helpers.get(id)
  }

  // What waits for the user, by request.
  const asked = new Map()
  let shown = ""
  const show = (event, session_id) => {
    const now = JSON.stringify(event)
    if (now === shown) return
    shown = now
    report({ session_id, ...event })
  }
  const working = (session_id) => {
    const waiting = [...asked.values()].at(-1)
    show(waiting ?? { event: "working" }, session_id)
  }

  const oneLine = (text) => String(text ?? "").replace(/\s+/g, " ").trim()

  const finished = async (session_id) => {
    const found = await client.session.messages({ path: { id: session_id } }).catch(() => undefined)
    const answers = (found?.data ?? []).filter((m) => m.info.role === "assistant")
    const newest = answers.at(-1)
    const reply = newest?.parts.filter((p) => p.type === "text" && !p.synthetic).map((p) => p.text).join("\n")
    const usage = { model: newest?.info.modelID, context: 0, input: 0, cached: 0, output: 0 }
    for (const { info } of answers) {
      const t = info.tokens
      if (!t) continue
      const [read, wrote] = [t.cache?.read ?? 0, t.cache?.write ?? 0]
      const output = (t.output ?? 0) + (t.reasoning ?? 0)
      usage.input += (t.input ?? 0) + wrote
      usage.cached += read
      usage.output += output
      if (output > 0) usage.context = (t.input ?? 0) + wrote + read + output
    }
    return { reply, usage: usage.output > 0 ? usage : undefined }
  }

  // Sessions whose turn failed or was stopped. They may still turn busy and idle after that, which
  // says nothing new until the next message.
  const ended = new Set()

  const handle = async ({ type, properties: p }) => {
    switch (type) {
      case "session.created":
      case "session.updated":
        if (p.info?.id) helpers.set(p.info.id, Boolean(p.info.parentID))
        return
      case "session.status":
        if (p.status?.type === "idle" || ended.has(p.sessionID) || (await isHelper(p.sessionID))) return
        return working(p.sessionID)
      case "permission.asked": {
        const what = oneLine(p.metadata?.command ?? p.metadata?.filepath ?? p.patterns?.join(", "))
        const message = what ? `${p.permission}: ${what}` : p.permission
        asked.set(p.id, { event: "waiting", kind: "permission", message })
        return working(p.sessionID)
      }
      case "question.asked":
        asked.set(p.id, { event: "waiting", kind: "question", message: oneLine(p.questions?.[0]?.question) })
        return working(p.sessionID)
      case "permission.replied":
      case "question.replied":
      case "question.rejected":
        asked.delete(p.requestID ?? p.permissionID)
        return working(p.sessionID)
      case "session.error":
        if (!p.sessionID || (await isHelper(p.sessionID))) return
        asked.clear()
        ended.add(p.sessionID)
        if (p.error?.name === "MessageAbortedError") return show({ event: "idle" }, p.sessionID)
        return show({ event: "error", message: oneLine(p.error?.data?.message ?? p.error?.name) }, p.sessionID)
      case "session.idle":
        if (await isHelper(p.sessionID)) return
        asked.clear()
        if (ended.has(p.sessionID)) return
        return show({ event: "done", ...(await finished(p.sessionID)) }, p.sessionID)
    }
  }

  // Events are handled in order too: some have to ask OpenCode something first.
  let queue = Promise.resolve()
  return {
    "chat.message": async ({ sessionID }) => {
      queue = queue.then(() => ended.delete(sessionID))
    },
    event: async ({ event }) => {
      queue = queue.then(() => handle(event)).catch(() => {})
    },
    dispose: async () => {
      await queue
      await report({ event: "exit" })
    },
  }
}
