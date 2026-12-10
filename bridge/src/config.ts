/**
 * Bridge config loading: ~/.config/pitether/bridge.json (or
 * PITETHER_BRIDGE_CONFIG), written by `pir setup`.
 *
 * Room resolution: an explicit `room` in the config wins (back-compat with
 * installs written before multi-room support); otherwise the room is
 * derived from the machine + working directory so two Pi instances in
 * different project dirs auto-separate into different rooms with zero
 * config.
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

/**
 * Derived default room: `sanitize(hostname + "/" + basename(cwd))`.
 * Two Pi instances in different project directories on the same machine
 * land in different rooms automatically.
 */
export function deriveRoom(cwd: string = process.cwd()): string {
  const base = basename(cwd) || "root";
  return sanitizeRoom(`${hostname()}/${base}`);
}

export function loadConfig(path?: string): BridgeConfig | null {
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
    const explicit = typeof raw.room === "string" && raw.room.length > 0;
    return {
      relayUrl,
      room: explicit ? (raw.room as string) : deriveRoom(),
      roomExplicit: explicit,
      ed25519SecretB64: ed,
      x25519SecretB64: x,
    };
  } catch {
    return null;
  }
}