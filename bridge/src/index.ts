/**
 * PiTether bridge — a minimal pipe between a live Pi session and the
 * PiTether relay. Runs inside Pi as an extension (Node/jiti); no runtime
 * deps beyond Node 22 globals (WebSocket, node:crypto, node:fs) and
 * typebox for the send_image tool schema (resolved from the extension's
 * node_modules, exactly like Pi's own bundled extensions).
 *
 * Inbound:  user_message (steer when busy, queue-drained at agent_settled),
 *           cancel, actions (compact/new/model_set/thinking_set/list_models/
 *           list_commands/run_command/list_subagents/get_subagent).
 * Outbound: message_update → agent_chunk, message_end → history buffer,
 *           tool_execution_start/end → tool_request/tool_result,
 *           agent_settled → agent_done + idle state,
 *           pi-subagents lifecycle → subagents_list/subagent_transcript.
 * E2EE:     per-client X25519 sealed boxes (v2) once key exchange completes.
 *
 * NOTE: all connection/session state lives at MODULE scope, not inside the
 * factory. Pi may re-invoke the extension factory on session replacement
 * (e.g. the `new` action); a factory-local connection would then be
 * orphaned — still registered at the relay — while the new instance fights
 * it for the single bridge slot ("room_already_open" forever).
 */
import type {
  ContextEvent,
  ExtensionAPI,
  ExtensionContext,
} from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { readFile } from "node:fs/promises";
import { extname, resolve as resolvePath } from "node:path";

import { loadConfig, type BridgeConfig } from "./config.ts";
import { RelayConnection } from "./connection.ts";
import { SessionOwnership } from "./ownership.ts";
import { MessageQueue, type Delivery } from "./queue.ts";
import {
  HistoryBuffer,
  extractImages,
  extractText,
  extractThinking,
  isInternalMessage,
  isNoticeMessage,
  filterContext,
  seedHistory,
  truncate,
} from "./history.ts";
import { validateImage, validateImages, IMAGE_MIME_BY_EXT, extractToolResultImages } from "./images.ts";
import { SubagentViewer } from "./subagents.ts";
import { openJson, sealJson, sharedSecret } from "./crypto.ts";
import {
  asEnvelope,
  decodeFrame,
  encodeMsg,
  newId,
  resolveCommand,
  type AgentMsg,
  type ClientMsg,
  type Envelope,
  type To,
  type WireCommand,
  type WireModel,
} from "./wire.ts";

interface ClientSession {
  sealed: boolean;
  shared?: Buffer;
}

const THINKING_LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

// ---- module-scoped state (survives factory re-invocation) ----

let config: BridgeConfig | null = null;
let conn: RelayConnection | null = null;
let ctxRef: ExtensionContext | null = null;
/** A prompt queued for the session: user text OR a slash-command line. */
interface PromptItem {
  env: Envelope;
  /** Ready-to-send `sendUserMessage` content (plain string or image array). */
  content: unknown;
  /** Slash-command lines go through Pi with expandPromptTemplates: true. */
  expandTemplates: boolean;
}
const queue = new MessageQueue<PromptItem>();
/**
 * Prompts accepted while a session replacement is in flight
 * (session_shutdown already tore the outgoing session down, but the fresh
 * session's session_start has not re-claimed yet): piRef still points at
 * the outgoing session, whose sendUserMessage silently drops into a dead
 * queue — the message would vanish without even an error frame. Hold them
 * here and emit once the new session claims (the flush in session_start).
 * Realistically at most one prompt (the user's first message after the
 * `new` action, which races ctx.newSession()), but the list keeps ordering
 * for the rare burst.
 */
const pendingReplacement: PromptItem[] = [];
const history = new HistoryBuffer();
/**
 * Subagents viewer (roster + transcripts over pi-subagents' `pi.events`
 * bus). Module-scoped like the rest of the bridge state; attached ONLY
 * after the ownership claim (child sessions never attach) and reset on
 * session replacement.
 */
const viewer = new SubagentViewer();
/**
 * Default expansion state for the client's thinking blocks: `!
 * getSettings().hideThinkingBlock`. Read at session_start; the owner
 * flipping it mid-session is rare, and connecting clients always get the
 * value current at connect time (thinking_config is sent per client).
 */
let thinkingDefaultExpanded = false;
/** client id -> sealed session state (connection-scoped, not session-scoped) */
const clients = new Map<string, ClientSession>();
/** Current turn correlation id (seeded from the user_message envelope). */
let currentTurnId: string | undefined;
/**
 * True once the current turn has streamed assistant text. When a later
 * `text_start` arrives while this is set, the bridge broadcasts a
 * "\n\n" separator chunk first: clients accumulate a turn's assistant
 * text into one flat string, so without the marker consecutive text
 * blocks / assistant messages of the same turn (the normal case around
 * tool calls) would run together mid-sentence. Reset whenever the turn
 * id rotates or the session is replaced.
 */
let turnStreamedText = false;
/**
 * Turn-origin flag for the send_image gate: true only when the turn's user
 * input arrived via `pi.sendUserMessage` (input event `source: "extension"`),
 * i.e. the PiTether remote client (or a bridge-driven command). Terminal
 * typing (`"interactive"`) and RPC injection (`"rpc"`) mark a local turn,
 * where send_image refuses — the owner sits at the Pi terminal and inline
 * images are the better channel there. Set on every `input` event (which
 * fires before agent processing), reset on session (re)start so a fresh or
 * reloaded session begins conservative.
 */
let remoteTurn = false;
let started = false;

/**
 * Session-ownership guard: pi-subagents (and any multi-session SDK usage)
 * runs child AgentSessions in THIS process, each loading this extension —
 * so the factory runs inside subagents too. Invariant: the first session
 * to connect owns the relay mirror; every other pi instance stays silent
 * (no ctxRef hijack, no broadcast/history recording, no connection
 * teardown). On session replacement (new/resume/fork) the owner marks a
 * pending replacement so the fresh pi instance may re-claim while the
 * relay connection survives. See ownership.ts for the full rationale.
 */
const ownership = new SessionOwnership();

/**
 * Coalesced `subagents_list` broadcast: roster lifecycle events are
 * low-frequency but can burst (a workflow starting five agents fires five
 * `created`s), so at most one push per ~250ms.
 */
let rosterTimer: ReturnType<typeof setTimeout> | null = null;
const scheduleRosterBroadcast = (): void => {
  if (rosterTimer) return;
  rosterTimer = setTimeout(() => {
    rosterTimer = null;
    broadcast({
      type: "subagents_list",
      supported: viewer.isSupported,
      agents: viewer.agents(),
    });
  }, 250);
};

const log = (level: "info" | "warn" | "error", msg: string): void => {
  const prefix = "[pitether]";
  if (level === "error") console.error(prefix, msg);
  else if (level === "warn") console.warn(prefix, msg);
  else console.log(prefix, msg);
};

// ---- outbound helpers ----

const sendEnvelope = (to: To, ct: unknown, inReplyTo?: string): void => {
  conn?.send(
    encodeMsg({
      to,
      id: newId(),
      in_reply_to: inReplyTo,
      ct,
    }),
  );
};

const sendToClient = (clientId: string, msg: AgentMsg, inReplyTo?: string): void => {
  const session = clients.get(clientId);
  if (session?.sealed && session.shared) {
    sendEnvelope({ client: clientId }, sealJson(session.shared, msg), inReplyTo);
  } else {
    sendEnvelope({ client: clientId }, msg, inReplyTo);
  }
};

const broadcast = (msg: AgentMsg, inReplyTo?: string): void => {
  for (const clientId of clients.keys()) {
    sendToClient(clientId, msg, inReplyTo);
  }
};

const setStatus = (text: string): void => {
  try {
    ctxRef?.ui.setStatus("pitether", text);
  } catch {
    /* rpc/print mode: ignore */
  }
};

// ---- inbound dispatch ----

const buildContent = (msg: Extract<ClientMsg, { type: "user_message" }>): unknown => {
  const validated = msg.images ? validateImages(msg.images) : { ok: true as const, images: [] };
  if (!validated.ok || validated.images.length === 0) return msg.text;
  return [
    ...validated.images.map((img) => ({ type: "image", data: img.data, mimeType: img.mime })),
    { type: "text", text: msg.text },
  ];
};

/** Indirection so module-scope code can reach the live ExtensionAPI. */
let piRef: ExtensionAPI | null = null;

/**
 * Queue emit callback shared by user messages and slash commands: steer
 * when busy, send directly otherwise (correlating the turn with the
 * originating envelope). Returns true when a run started/joined.
 */
const emitPrompt = (item: PromptItem, delivery: Delivery): boolean => {
  // Replacement window (see pendingReplacement): the outgoing session is
  // gone but the fresh one has not claimed yet — hold the prompt for the
  // new session's session_start instead of emitting into a dead session.
  // Holds regardless of the planned delivery: there is no running turn to
  // steer into; the held prompt starts the new session's first turn.
  if (ownership.isReplacementPending()) {
    pendingReplacement.push(item);
    return false;
  }
  if (delivery === "steer") {
    try {
      const options = item.expandTemplates
        ? { deliverAs: "steer" as const, expandPromptTemplates: true }
        : { deliverAs: "steer" as const };
      piRef?.sendUserMessage(item.content as never, options);
      return true; // joined the running turn
    } catch (err) {
      log("warn", `steer failed: ${String(err)}`);
      return false;
    }
  }
  currentTurnId = item.env.id;
  // A fresh turn: the paragraph-break marker state starts clean.
  turnStreamedText = false;
  try {
    if (!piRef) throw new Error("extension not attached");
    piRef.sendUserMessage(
      item.content as never,
      item.expandTemplates ? { expandPromptTemplates: true } : undefined,
    );
    return ctxRef ? !ctxRef.isIdle() : false;
  } catch (err) {
    sendToClient(String(item.env.from ?? ""), {
      type: "error",
      code: "send_failed",
      message: String(err),
    });
    return false;
  }
};

const handleClientMsg = (env: Envelope): void => {
  let msg: ClientMsg;
  try {
    const session = env.from ? clients.get(env.from) : undefined;
    const ct =
      session?.sealed && session.shared && typeof env.ct === "string"
        ? (openJson(session.shared, env.ct) as ClientMsg)
        : (env.ct as ClientMsg);
    msg = ct;
  } catch (err) {
    log("warn", `failed to decode client message: ${String(err)}`);
    return;
  }

  switch (msg.type) {
    case "user_message": {
      const validated = msg.images ? validateImages(msg.images) : { ok: true as const, images: [] };
      if (!validated.ok) {
        sendToClient(String(env.from ?? ""), {
          type: "error",
          code: "bad_image",
          message: validated.error,
        });
        return;
      }
      queue.push({ env, content: buildContent(msg), expandTemplates: false }, emitPrompt);
      broadcastBusy();
      return;
    }
    case "cancel": {
      try {
        ctxRef?.abort();
      } catch (err) {
        log("warn", `cancel failed: ${String(err)}`);
      }
      return;
    }
    case "action": {
      void handleAction(msg, env);
      return;
    }
    default: {
      log("warn", `unknown client message type: ${JSON.stringify(msg)}`);
    }
  }
};

const broadcastBusy = (): void => {
  broadcast({ type: "busy_state", busy: queue.busy, queued: queue.queued });
};

const handleAction = async (
  action: Extract<ClientMsg, { type: "action" }>,
  env: Envelope,
): Promise<void> => {
  const ctx = ctxRef;
  const fromClient = env.from ?? "";
  const reply = (msg: AgentMsg): void => {
    if (fromClient) sendToClient(fromClient, msg);
    else broadcast(msg);
  };
  try {
    switch (action.action) {
      case "compact": {
        if (!ctx) return reply({ type: "action_error", action: "compact", message: "no session context" });
        ctx.compact({
          onComplete: () => reply({ type: "action_ok", action: "compact" }),
          onError: (err) =>
            reply({ type: "action_error", action: "compact", message: String(err?.message ?? err) }),
        });
        return;
      }
      case "new": {
        reply({ type: "action_ok", action: "new" });
        // Session replacement goes through the registered command (its ctx
        // is the only safe place for newSession()).
        piRef?.sendUserMessage("/pitether-new-session", { expandPromptTemplates: true });
        return;
      }
      case "model_set": {
        if (!ctx) return reply({ type: "action_error", action: "model_set", message: "no session context" });
        const model = ctx.modelRegistry.find(action.provider, action.model_id);
        if (!model) {
          return reply({
            type: "action_error",
            action: "model_set",
            message: `model not found: ${action.provider}/${action.model_id}`,
          });
        }
        const ok = await piRef?.setModel(model);
        return reply(
          ok
            ? { type: "action_ok", action: "model_set" }
            : { type: "action_error", action: "model_set", message: "model not available (auth?)" },
        );
      }
      case "thinking_set": {
        if (!THINKING_LEVELS.includes(action.level)) {
          return reply({
            type: "action_error",
            action: "thinking_set",
            message: `invalid thinking level: ${action.level}`,
          });
        }
        piRef?.setThinkingLevel(action.level as never);
        // Pi clamps the level to the model's capabilities; report the
        // effective one, both in the reply and to every other client.
        const effective = piRef?.getThinkingLevel() ?? action.level;
        broadcast({ type: "thinking_level", level: effective });
        return reply({ type: "action_ok", action: "thinking_set", data: { level: effective } });
      }
      case "list_models": {
        if (!ctx) return reply({ type: "action_error", action: "list_models", message: "no session context" });
        const models: WireModel[] = ctx.modelRegistry.getAvailable().map((m) => ({
          id: m.id,
          name: m.name,
          provider: m.provider,
          reasoning: m.reasoning,
          context_window: m.contextWindow,
        }));
        const current = ctx.model ? `${ctx.model.provider}/${ctx.model.id}` : undefined;
        return reply({ type: "models_list", models, current });
      }
      case "list_commands": {
        if (!piRef) return reply({ type: "action_error", action: "list_commands", message: "extension not attached" });
        const commands: WireCommand[] = piRef.getCommands().map((c) => ({
          name: c.name,
          description: c.description,
          source: c.source,
        }));
        return reply({ type: "commands_list", commands });
      }
      case "list_subagents": {
        // Authoritative roster (rpc:list snapshot merged over the
        // event-built one); unsupported sessions answer supported:false.
        const { supported, agents } = await viewer.list();
        return reply({ type: "subagents_list", supported, agents });
      }
      case "get_subagent": {
        const transcript = viewer.transcript(action.id);
        if (!transcript) {
          return reply({
            type: "action_error",
            action: "get_subagent",
            message: `unknown subagent: ${action.id}`,
          });
        }
        return reply({ type: "subagent_transcript", ...transcript });
      }
      case "run_command": {
        if (!piRef) return reply({ type: "action_error", action: "run_command", message: "extension not attached" });
        // Strict validation: the first token must name a known command.
        // Unknown -> action_error, never a plain-text fallback (that is
        // exactly the bug this feature exists to fix).
        const resolution = resolveCommand(action.text, piRef.getCommands());
        if (!resolution.ok) {
          return reply({
            type: "action_error",
            action: "run_command",
            message: resolution.error,
          });
        }
        queue.push({ env, content: resolution.text, expandTemplates: true }, emitPrompt);
        broadcastBusy();
        return reply({ type: "action_ok", action: "run_command" });
      }
      default: {
        return reply({ type: "action_error", action: "unknown", message: "unsupported action" });
      }
    }
  } catch (err) {
    reply({
      type: "action_error",
      action: String(action.action),
      message: String(err),
    });
  }
};

// ---- lifecycle wiring (factory) ----

export default function (pi: ExtensionAPI) {
  // NOTE: piRef is deliberately NOT assigned here — Pi invokes this factory
  // for every child AgentSession too (pi-subagents), and a child must never
  // hijack the API used to emit prompts. It is bound after the ownership
  // claim in session_start.

  pi.registerCommand("pitether-new-session", {
    description: "Internal: start a fresh PiTether session",
    handler: async (_args, ctx) => {
      // Child sessions never run bridge commands.
      if (!ownership.isOwner(pi)) return;
      history.clear();
      await ctx.newSession();
    },
  });

  pi.registerCommand("pitether-reload", {
    description:
      "Internal: reload Pi resources (extensions, skills, templates, themes, settings)",
    handler: async (_args, ctx) => {
      // Child sessions (pi-subagents) must never reload the parent's
      // resource set — same guard as the new-session command.
      if (!ownership.isOwner(pi)) return;
      // Pi's built-in `/reload` lives in the interactive-mode command
      // layer and is NOT part of `pi.getCommands()` (extension commands
      // only), so the remote UI cannot drive it through the run_command
      // path (resolveCommand rejects it as unknown). This command is the
      // extension-API route to the same `AgentSession.reload()`; the
      // bridge's session_shutdown(reason:"reload") teardown releases the
      // relay room slot and the fresh instance re-seeds + reconnects.
      await ctx.reload();
    },
  });

  // The agent's route to the phone: an out-of-band image push. Only the
  // path + caption enter the LLM context — the tool result stays text-only
  // and the pixels ride a dedicated `agent_image` frame, validated with the
  // same strict rules as inbound attachments (size cap + mime whitelist).
  pi.registerTool({
    name: "send_image",
    label: "Send Image",
    description:
      "Send an image file to the remote PiTether user (phone/web). The file must already exist on " +
      "disk — create it first (write/bash/codemode). The path and caption are all the conversation " +
      "sees; the image itself is delivered out-of-band to the connected clients. Accepted: jpeg, " +
      "png, webp, gif up to 10 MB. Only works on turns initiated from the PiTether remote client; " +
      "on terminal-initiated turns it refuses (the user is at the Pi terminal — show or describe " +
      "the image inline instead).",
    promptSnippet:
      "send_image {path, caption?} — push an existing image file to the remote PiTether user; remote-initiated turns only.",
    promptGuidelines: [
      "Use send_image when showing an image serves the user better than describing it (a plot, screenshot, or generated picture they asked to see, or one that clarifies your answer). Pass an existing file path; PiTether validates it (≤10 MB, jpeg/png/webp/gif) and delivers it to the remote clients. It only works on turns initiated from the PiTether remote client — on terminal-initiated turns it refuses; show or describe the image inline instead.",
    ],
    parameters: Type.Object({
      path: Type.String({
        description: "Path to an existing image file (absolute, or relative to the session cwd).",
      }),
      caption: Type.Optional(
        Type.String({ description: "Optional caption shown with the image on the remote client." }),
      ),
    }),
    async execute(toolCallId, params, _signal, _onUpdate, ctx) {
      // Child sessions (pi-subagents) never push to the owner's clients.
      if (!ownership.isOwner(pi)) {
        return {
          content: [{ type: "text", text: "send_image: not available in this session" }],
          details: {},
        };
      }
      // Remote-turn gate: the tool stays always-active (no tools-array churn,
      // cache-safe on providers that re-send the whole tool list), and the
      // rule is enforced deterministically here from the turn origin tracked
      // by the `input` handler below. Local turns (terminal/RPC) refuse: the
      // user is at the Pi terminal, so an inline image or a description is
      // the right channel.
      if (!remoteTurn) {
        return {
          content: [
            {
              type: "text",
              text: "send_image: only available on PiTether remote turns — the user is at the Pi terminal. Show or describe the image inline instead.",
            },
          ],
          details: {},
        };
      }
      const abs = resolvePath(ctx.cwd, params.path);
      let buf: Buffer;
      try {
        buf = await readFile(abs);
      } catch {
        return {
          content: [{ type: "text", text: `send_image failed: cannot read ${params.path}` }],
          details: {},
        };
      }
      const ext = extname(abs).toLowerCase();
      const mime = IMAGE_MIME_BY_EXT[ext];
      if (!mime) {
        return {
          content: [
            {
              type: "text",
              text: `send_image failed: unsupported file type ${ext || "(none)"}; expected .png/.jpg/.jpeg/.webp/.gif`,
            },
          ],
          details: {},
        };
      }
      const validated = validateImage({ data: buf.toString("base64"), mime });
      if (!validated.ok) {
        return {
          content: [{ type: "text", text: `send_image failed: ${validated.error}` }],
          details: {},
        };
      }
      const msg: AgentMsg = {
        type: "agent_image",
        tool_call_id: toolCallId,
        images: [validated.image],
        ...(params.caption ? { caption: params.caption } : {}),
      };
      broadcast(msg, currentTurnId);
      // agent_image frames are bridge-generated, so a resumed session's
      // file seed cannot re-emit them — record them in the replay buffer
      // like any other mirrored event.
      history.recordEvent({ type: "agent_image", in_reply_to: currentTurnId, payload: msg });
      return {
        content: [{ type: "text", text: `Image sent to the remote user: ${params.path}` }],
        details: {},
      };
    },
  });

  pi.on("session_start", async (_event, ctx) => {
    // Child detection FIRST, before touching any state: a subagent
    // session never claims ownership and never updates ctxRef /
    // thinkingDefaultExpanded.
    if (!ownership.claim(pi)) return;
    // New/replaced/reloaded session: start conservative — the first turn's
    // origin is decided by its own `input` event, never by a stale flag.
    remoteTurn = false;
    piRef = pi;
    ctxRef = ctx;
    // Subagents wiring sits behind the ownership claim: child AgentSessions
    // (pi-subagents) never attach and never broadcast their own events.
    // Re-attach on every (re)start — a session replacement brings a fresh
    // pi instance with its own event bus.
    viewer.attach(pi.events, { onRosterChange: scheduleRosterBroadcast, log });
    // Refresh the thinking-display default on every (re)start: the owner
    // may have toggled hideThinkingBlock in Pi's settings since.
    thinkingDefaultExpanded = pi.getSettings().hideThinkingBlock !== true;
    // The replacement window is closed (this session claimed): deliver the
    // prompts held while the outgoing session was being torn down
    // (see pendingReplacement). The first starts the new session's turn;
    // any later ones join it as steering, because sendUserMessage requires
    // deliverAs once a run is in flight.
    if (pendingReplacement.length > 0) {
      const held = pendingReplacement.splice(0, pendingReplacement.length);
      let startedRun = false;
      for (const item of held) {
        startedRun = emitPrompt(item, startedRun ? "steer" : "direct");
      }
    }
    if (started) return;
    started = true;

    // Room identity is resolved at CONNECT time from the session manager:
    // session NAME when present, else the first 8 chars of the session id —
    // so several Pi instances in the same directory each get their own
    // room. Known limitation (cosmetic): renaming the session or the
    // `new` action does NOT rename the live room — rooms are
    // connection-scoped and pick up the new identity on the next connect.
    const sessionName = ctx.sessionManager?.getSessionName?.();
    const sessionId = ctx.sessionManager?.getSessionId?.();
    config = loadConfig(undefined, { name: sessionName, sessionId });
    if (!config) {
      log("info", "no bridge config at ~/.config/pitether/bridge.json; extension idle");
      return;
    }
    // Seed the replay buffer from the (resumed) session's entries BEFORE
    // any client can connect: session_history is a full substitution, so
    // an empty buffer would wipe the client's transcript on reconnect.
    // Fresh sessions have no message entries — the seed is a no-op.
    seedHistory(history, (ctx.sessionManager?.getEntries?.() ?? []) as unknown[], newId);
    log(
      "info",
      `relay ${config.relayUrl} room ${config.room}` +
        (config.roomExplicit ? "" : " (derived)"),
    );

    conn = new RelayConnection(config, {
      log,
      onStatus: (status) => {
        setStatus(
          status === "connected" ? "🟢 relay" : status === "disconnected" ? "🔴 relay" : "🟡 relay",
        );
      },
      onReconnected: () => {
        broadcastBusy();
      },
      onControl: (control) => {
        if (control.kind === "client_connected") {
          clients.set(control.client, { sealed: false });
          // Full substitution replay for the (re)connecting client.
          sendToClient(control.client, history.replay());
          // Subagents roster snapshot (session-scoped; empty +
          // supported:false until pi-subagents announces itself).
          sendToClient(control.client, {
            type: "subagents_list",
            supported: viewer.isSupported,
            agents: viewer.agents(),
          });
          // Mirror the session's active thinking level so the client's
          // picker shows reality instead of defaulting to "off".
          const level = piRef?.getThinkingLevel();
          if (level) sendToClient(control.client, { type: "thinking_level", level });
          // Thinking blocks default open/closed per the owner's Pi setting
          // (display-only; every block stays toggleable client-side).
          sendToClient(control.client, {
            type: "thinking_config",
            default_expanded: thinkingDefaultExpanded,
          });
        } else if (control.kind === "client_left") {
          // The client moved to another room (or vanished): drop its
          // sealed-session state so a later id reuse never inherits a
          // stale shared key.
          clients.delete(control.client);
        } else if (control.kind === "client_key") {
          if (!config) return;
          try {
            const shared = sharedSecret(config.x25519SecretB64, control.pubkey);
            const session = clients.get(control.client) ?? { sealed: false };
            session.shared = shared;
            session.sealed = true;
            clients.set(control.client, session);
            // Sealed ack; everything after this frame is sealed.
            sendToClient(control.client, { type: "key_exchange_ok" });
          } catch (err) {
            log("warn", `key exchange failed for ${control.client}: ${String(err)}`);
          }
        }
      },
      onMsg: (text) => {
        try {
          const frame = decodeFrame(text);
          const env = asEnvelope(frame);
          if (!env.from) return;
          if (!clients.has(env.from)) {
            clients.set(env.from, { sealed: typeof env.ct === "string" });
          }
          handleClientMsg(env);
        } catch (err) {
          log("warn", `bad msg frame: ${String(err)}`);
        }
      },
    });
    conn.start();
  });

  // Turn-origin tracking for the send_image gate: the `input` event fires
  // before agent processing and carries the raw message source. Bridge
  // traffic always arrives via pi.sendUserMessage (source "extension") and
  // marks a remote turn; terminal typing ("interactive") and RPC injection
  // ("rpc") mark local turns. No return value: the default "continue" leaves
  // the input pipeline untouched. The ownership guard keeps child-session
  // (pi-subagents) input from flipping the shared flag out from under the
  // owning session.
  pi.on("input", async (event) => {
    if (!ownership.isOwner(pi)) return;
    remoteTurn = event.source === "extension";
  });

  pi.on("session_shutdown", async (event) => {
    // Child shutdowns are no-ops — a subagent ending its session must
    // never stop the main relay connection.
    if (!ownership.isOwner(pi)) return;
    // Session replacement (new/resume/fork) or full teardown: the flag is
    // per-turn state of the outgoing session and must not leak into the
    // next one (a stale true would prefix the first text block with a
    // stray separator).
    turnStreamedText = false;
    const reason = (event as { reason?: string }).reason;
    if (reason === "new" || reason === "resume" || reason === "fork") {
      // Session replacement (e.g. the pitether "new" action): the relay
      // connection and its sealed client sessions are connection-scoped,
      // not session-scoped — keep them alive and only drop the mirror.
      // Tearing the connection down here would strand connected clients
      // (they keep sealing frames for keys the fresh connection never saw).
      // The replacement session starts with a fresh pi instance, so arm
      // the one-shot rebinding that lets its session_start re-claim.
      ownership.markReplacement();
      history.clear();
      // The subagents roster belongs to the outgoing session: the fresh
      // pi instance re-attaches (and re-discovers) from scratch.
      viewer.reset();
      ctxRef = null;
      return;
    }
    conn?.stop();
    conn = null;
    clients.clear();
    started = false;
    ctxRef = null;
    viewer.reset();
    ownership.release();
  });

  // ---- outbound mirror ----

  pi.on("agent_start", async () => {
    if (!ownership.isOwner(pi)) return;
    queue.markBusy();
    broadcastBusy();
  });

  // Thinking level changed anywhere (Pi terminal UI, keybinding, model
  // switch, our own thinking_set): keep remote pickers in sync.
  pi.on("thinking_level_select", async (event) => {
    if (!ownership.isOwner(pi)) return;
    const level = (event as { level?: string }).level;
    const effective = piRef?.getThinkingLevel() ?? level;
    if (typeof effective === "string") {
      broadcast({ type: "thinking_level", level: effective });
    }
  });

  pi.on("message_update", async (event, _ctx) => {
    if (!ownership.isOwner(pi)) return;
    const update = (event as { assistantMessageEvent?: { type?: string; delta?: string } })
      .assistantMessageEvent;
    if (update?.type === "text_start" && turnStreamedText) {
      // New text block in a turn that already streamed text: mark the
      // boundary BEFORE any content of the new block, so the client's
      // flat accumulator renders paragraphs instead of one blob.
      broadcast({ type: "agent_chunk", delta: "\n\n" }, currentTurnId);
    }
    if (update?.type === "text_delta" && typeof update.delta === "string" && update.delta.length > 0) {
      broadcast({ type: "agent_chunk", delta: update.delta }, currentTurnId);
      turnStreamedText = true;
    }
    // Thinking deltas stream ALWAYS (display-only, never into the LLM
    // context): hideThinkingBlock only picks the client's default expansion.
    if (
      update?.type === "thinking_delta" &&
      typeof update.delta === "string" &&
      update.delta.length > 0
    ) {
      broadcast({ type: "thinking_chunk", delta: update.delta }, currentTurnId);
    }
  });

  pi.on("message_end", async (event, _ctx) => {
    if (!ownership.isOwner(pi)) return;
    const message = (
      event as {
        message?: {
          role?: string;
          customType?: string;
          content?: unknown;
          details?: { level?: string };
        };
      }
    ).message;
    if (!message) return;
    // UI notices (`customType` ending in `-notice`): ephemeral toasts for
    // remote clients — never recorded in history, never sent to the LLM
    // (filterContext strips them from context events too).
    if (isNoticeMessage(message.customType)) {
      const text = extractText(message.content);
      if (!text) return;
      const rawLevel = message.details?.level;
      const level =
        rawLevel === "warning" || rawLevel === "error" ? rawLevel : "info";
      broadcast({ type: "ui_notice", message: text, level });
      return;
    }
    if (isInternalMessage(message.customType)) return;
    if (message.role === "assistant") {
      // Thinking block first, so replay preserves transcript order.
      const thinking = extractThinking(message.content);
      if (thinking) {
        history.recordThinking(thinking, currentTurnId);
      }
      const text = extractText(message.content);
      if (text) {
        history.recordMessage({
          role: "assistant",
          text,
          in_reply_to: currentTurnId,
          timestamp: Date.now(),
        });
      }
    } else if (message.role === "user") {
      const text = extractText(message.content);
      const images = extractImages(message.content);
      // Record text-only AND images-only turns: the seeder keeps
      // images-only entries (turn boundary without text), and skipping
      // them here would make the live mirror and a resumed replay diverge.
      if (text || images.length) {
        history.recordMessage({ role: "user", text, images, timestamp: Date.now() });
      }
    }
  });

  pi.on("tool_execution_start", async (event, _ctx) => {
    if (!ownership.isOwner(pi)) return;
    const e = event as { toolCallId?: string; toolName?: string; args?: unknown };
    const msg: AgentMsg = {
      type: "tool_request",
      tool_call_id: String(e.toolCallId ?? ""),
      tool: String(e.toolName ?? ""),
      args: e.args ?? {},
    };
    broadcast(msg, currentTurnId);
    // Record for replay parity: without this a relay-restart replay carries
    // tool_result/agent_image events with no tool_request to attach them
    // to, and the whole tool card vanishes from the transcript (the seed
    // path re-emits tool_request from the session file, so only the
    // in-memory buffer had this gap).
    history.recordEvent({ type: "tool_request", in_reply_to: currentTurnId, payload: msg });
  });

  pi.on("tool_execution_end", async (event, _ctx) => {
    if (!ownership.isOwner(pi)) return;
    const e = event as {
      toolCallId?: string;
      toolName?: string;
      result?: { content?: Array<{ type?: string; text?: string }> };
      isError?: boolean;
    };
    const text = (e.result?.content ?? [])
      .filter((c) => c.type === "text" && typeof c.text === "string")
      .map((c) => c.text as string)
      .join("\n");
    // Passive mirroring: image blocks in the result (e.g. `read` on a
    // picture, codemode image generation) ride along to the clients; the
    // count/byte budget lives in extractToolResultImages.
    const images = extractToolResultImages(e.result?.content);
    const base = { type: "tool_result" as const, tool_call_id: String(e.toolCallId ?? "") };
    const payload: AgentMsg = e.isError
      ? { ...base, error: text || "tool error", ...(images.length ? { images } : {}) }
      : { ...base, result: truncate(text, 4000), ...(images.length ? { images } : {}) };
    broadcast(payload, currentTurnId);
    history.recordEvent({ type: "tool_result", in_reply_to: currentTurnId, payload });
  });

  pi.on("agent_settled", async (event, _ctx) => {
    if (!ownership.isOwner(pi)) return;
    const aborted = Boolean((event as { aborted?: boolean }).aborted);
    broadcast({ type: "agent_done", aborted });
    queue.markIdleAndDrain(emitPrompt);
    broadcastBusy();
  });

  // Internal/preview messages must never leak to the LLM.
  pi.on("context", (event: ContextEvent) => {
    if (!ownership.isOwner(pi)) return;
    const filtered = filterContext(event.messages as Array<{ customType?: string }>);
    if (filtered.length === event.messages.length) return;
    return { messages: filtered as ContextEvent["messages"] };
  });
}