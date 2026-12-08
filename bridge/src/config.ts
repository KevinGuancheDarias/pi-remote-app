/**
 * Bridge config loading: ~/.config/pitether/bridge.json (or
 * PITETHER_BRIDGE_CONFIG), written by `pir setup`.
 */
import { readFileSync, existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

export interface BridgeConfig {
  relayUrl: string;
  room: string;
  ed25519SecretB64: string;
  x25519SecretB64: string;
}

export function defaultConfigPath(): string {
  return process.env.PITETHER_BRIDGE_CONFIG ?? join(homedir(), ".config", "pitether", "bridge.json");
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
    return {
      relayUrl,
      room: typeof raw.room === "string" ? raw.room : "default",
      ed25519SecretB64: ed,
      x25519SecretB64: x,
    };
  } catch {
    return null;
  }
}