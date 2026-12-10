#!/usr/bin/env node
/**
 * Dependency-free fake PiTether bridge for the E2E suite: performs the real
 * Ed25519 hello/challenge/auth handshake against a running relay using the
 * keys from a bridge.json config — no Pi required.
 *
 * Usage:
 *   node fake-bridge.mjs --config <bridge.json> [--room <name>] [--relay <ws-url>]
 *                        [--timeout <s>]
 *
 * `--room` / `--relay` override the config (the container lab's config
 * points at its internal ws://localhost:3075, but E2E reaches the relay
 * through an exposed port).
 *
 * stdout markers (the Playwright suite waits for these):
 *   AUTH_OK                      handshake accepted; room slot taken
 *   ERROR <code> <message>       relay rejected us (e.g. room_already_open)
 *
 * Exit codes:
 *   0  connected, then --timeout elapsed (default 15s) with the room held
 *   2  room_already_open (regression guard: one bridge per room, still true)
 *   1  any other failure
 */
import { readFileSync } from "node:fs";
import {
  createPrivateKey,
  createPublicKey,
  sign as nodeSign,
} from "node:crypto";

const ED25519_PKCS8_PREFIX = Buffer.from("302e020100300506032b657004220420", "hex");
const X25519_PKCS8_PREFIX = Buffer.from("302e020100300506032b656e04220420", "hex");
const B64 = (b) => Buffer.from(b).toString("base64");

function privateKey(secretB64, prefix) {
  const raw = Buffer.from(secretB64, "base64");
  if (raw.length !== 32) throw new Error("secret must be 32 bytes");
  return createPrivateKey({
    key: Buffer.concat([prefix, raw]),
    format: "der",
    type: "pkcs8",
  });
}

function publicKeyB64(keyObj) {
  const der = createPublicKey(keyObj).export({ format: "der", type: "spki" });
  return B64(Buffer.from(der).subarray(der.length - 32));
}

function parseArgs(argv) {
  const args = { timeout: 15 };
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    const value = argv[i + 1];
    switch (key) {
      case "--config":
        args.config = value;
        i += 1;
        break;
      case "--relay":
        args.relay = value;
        i += 1;
        break;
      case "--room":
        args.room = value;
        i += 1;
        break;
      case "--timeout":
        args.timeout = Number(value);
        i += 1;
        break;
      default:
        console.error(`unknown argument: ${key}`);
        process.exit(1);
    }
  }
  return args;
}

const args = parseArgs(process.argv.slice(2));
if (!args.config) {
  console.error("usage: fake-bridge.mjs --config <bridge.json> [--room <name>] [--timeout <s>]");
  process.exit(1);
}

const cfg = JSON.parse(readFileSync(args.config, "utf8"));
const relayUrl = args.relay ?? cfg.relay_url;
const room = args.room ?? cfg.room;
if (!room) {
  console.error("no room: pass --room or set \"room\" in the config");
  process.exit(1);
}

const edPriv = privateKey(cfg.ed25519_secret_b64, ED25519_PKCS8_PREFIX);
const pubkey = publicKeyB64(edPriv);
const x25519pub = publicKeyB64(privateKey(cfg.x25519_secret_b64, X25519_PKCS8_PREFIX));

const ws = new WebSocket(relayUrl);
let done = false;

const finish = (code) => {
  if (done) return;
  done = true;
  try {
    ws.close();
  } catch {
    /* already gone */
  }
  process.exit(code);
};

setTimeout(() => finish(1), (args.timeout + 5) * 1000).unref();

ws.onopen = () => {
  ws.send(
    JSON.stringify({
      type: "control",
      body: { kind: "hello", pubkey, room, x25519: x25519pub, e2ee: true },
    }),
  );
};

ws.onmessage = (ev) => {
  let frame;
  try {
    frame = JSON.parse(typeof ev.data === "string" ? ev.data : Buffer.from(ev.data).toString("utf8"));
  } catch {
    return;
  }
  const body = frame.body ?? {};
  if (frame.type !== "control") return;
  switch (body.kind) {
    case "challenge": {
      const sig = B64(nodeSign(null, Buffer.from(body.nonce, "utf8"), edPriv));
      ws.send(JSON.stringify({ type: "control", body: { kind: "auth", sig } }));
      return;
    }
    case "auth_ok":
      console.log("AUTH_OK");
      // Hold the room slot until the timeout so the suite can observe a
      // concurrent second instance, then exit cleanly.
      setTimeout(() => finish(0), args.timeout * 1000);
      return;
    case "error":
      console.log(`ERROR ${body.code} ${body.message ?? ""}`.trimEnd());
      finish(body.code === "room_already_open" ? 2 : 1);
      return;
    default:
      return;
  }
};

ws.onerror = () => finish(1);
ws.onclose = () => finish(done ? 0 : 1);