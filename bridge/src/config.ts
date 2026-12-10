/**
 * Bridge config loading: ~/.config/pitether/bridge.json (or
 * PITETHER_BRIDGE_CONFIG), written by `pir setup`.
 *
 * Room resolution: an explicit `room` in the config wins (back-compat with
 * installs written before multi-room support); otherwise the room is
 * derived from the machine + working directory + session identity so two
 * Pi instances — even in the *same* directory — auto-separate into
 * different rooms with zero config. The discriminator is the session name
 * when the session has one, otherwise the first 8 chars of the session id
 * (UUIDv7), which is unique by construction — no collision handling.
 */
import { readFileSync, existsSync } from "node:fs";
import { homedir, hostname } from "node:os";
import { basename, join } from "node:path";

export interface BridgeConfig {
  relayUrl: string;
  /** Resolved room: explicit config value or the derived default. */
  room: string;
  /** True when `room` came from the config file rather than derivation. */
  roomExplicit: boolean;
  ed25519SecretB64: string;
  x25519SecretB64: string;
}

export function defaultConfigPath(): string {
  return process.env.PITETHER_BRIDGE_CONFIG ?? join(homedir(), ".config", "pitether", "bridge.json");
}

/** Lowercase and replace every character outside [a-z0-9._-] with '-'. */
export function sanitizeRoom(value: string): string {
  return value
    .toLowerCase()
    .split("")
    .map((ch) => (/[a-z0-9._-]/.test(ch) ? ch : "-"))
    .join("");
}

/** How much of the session id becomes the discriminator when unnamed. */
export const SESSION_ID_PREFIX_LEN = 8;

/**
 * Base room without the session discriminator:
 * `sanitize(hostname + "/" + basename(cwd))`.
 */
export function deriveRoom(cwd: string = process.cwd(), host: string = hostname()): string {
  const base = basename(cwd) || "root";
  return sanitizeRoom(`${host}/${base}`);
}

export interface RoomResolution {
  room: string;
  /** True when the room was explicitly pinned in the config file. */
  explicit: boolean;
}

/**
 * The ONE place room naming lives (pure: no sockets, no Pi imports, no
 * Node APIs — host/dir/session identity are passed in).
 *
 * Precedence: explicit config pin > base room + session discriminator.
 * The discriminator is the session NAME when present, else the first
 * `SESSION_ID_PREFIX_LEN` chars of the session id (short ids used as-is),
 * flattened through the same sanitizer as the base (slashes → '-').
 * Session ids are UUIDv7 — unique by construction, so no collision
 * handling is needed. If BOTH name and id are missing (shouldn't happen)
 * the plain base room is used (today's pre-1.1 behavior).
 */
export function resolveRoom(input: {
  /** Explicit `room` from bridge.json; absolute precedence when set. */
  pinned?: string | null;
  host: string;
  dir: string;
  sessionName?: string | null;
  sessionId?: string | null;
}): RoomResolution {
  const pinned = typeof input.pinned === "string" ? input.pinned.trim() : "";
  if (pinned) return { room: pinned, explicit: true };
  const base = deriveRoom(input.dir, input.host);
  const name = typeof input.sessionName === "string" ? input.sessionName.trim() : "";
  if (name) return { room: sanitizeRoom(`${base}/${name}`), explicit: false };
  const id = typeof input.sessionId === "string" ? input.sessionId.trim() : "";
  if (id) {
    const discriminator =
      id.length >= SESSION_ID_PREFIX_LEN ? id.slice(0, SESSION_ID_PREFIX_LEN) : id;
    return { room: sanitizeRoom(`${base}/${discriminator}`), explicit: false };
  }
  return { room: base, explicit: false };
}

export function loadConfig(
  path?: string,
  session?: { name?: string | null; sessionId?: string | null },
): BridgeConfig | null {
  const p = path ?? defaultConfigPath();
  if (!existsSync(p)) return null;
  try {
    const raw = JSON.parse(readFileSync(p, "utf8")) as Record<string, unknown>;
    const relayUrl = raw.relay_url;
    const ed = raw.ed25519_secret_b64;
    const x = raw.x25519_secret_b64;
    if (typeof relayUrl !== "string" || typeof ed !== "string" || typeof x !== "string") {
      return null;
    }
    const pinned = typeof raw.room === "string" && raw.room.length > 0 ? (raw.room as string) : null;
    const resolved = resolveRoom({
      pinned,
      host: hostname(),
      dir: process.cwd(),
      sessionName: session?.name,
      sessionId: session?.sessionId,
    });
    return {
      relayUrl,
      room: resolved.room,
      roomExplicit: resolved.explicit,
      ed25519SecretB64: ed,
      x25519SecretB64: x,
    };
  } catch {
    return null;
  }
}