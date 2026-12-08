// Generate cross-compat vectors with FIXED keys.
import { x25519PublicFromSecret, sharedSecret, seal } from "./src/crypto.ts";

// Fixed 32-byte secrets (deterministic for the test vectors).
const tsSecret = Buffer.from("11111111111111111111111111111111", "hex").toString("base64");
const rustSecret = Buffer.from("22222222222222222222222222222222", "hex").toString("base64");

const tsPub = x25519PublicFromSecret(tsSecret);
const rustPub = x25519PublicFromSecret(rustSecret);

// TS seals, Rust must open:
const sharedTS = sharedSecret(tsSecret, rustPub);
const msg = JSON.stringify({ type: "agent_chunk", delta: "cross-compat ✓" });
const sealedTS = seal(sharedTS, msg);

console.log(JSON.stringify({
  ts_secret: tsSecret, rust_secret: rustSecret,
  ts_pub: tsPub, rust_pub: rustPub,
  msg, sealed_by_ts: sealedTS,
}, null, 2));
