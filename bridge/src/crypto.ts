/**
 * Crypto for the bridge: Ed25519 challenge-response + X25519/HKDF/
 * ChaCha20-Poly1305 sealed boxes. Zero runtime deps — node:crypto only.
 *
 * The sealed-box wire format MUST match the Rust `pitether-protocol` crate:
 *   sealed = base64( salt[16] || nonce[12] || ciphertext || tag[16] )
 *   frame key = HKDF-SHA256(ikm=shared, salt, info="pitether-v2-seal", 32)
 */
import {
  createCipheriv,
  createDecipheriv,
  createPrivateKey,
  createPublicKey,
  diffieHellman,
  hkdfSync,
  randomBytes,
  sign as nodeSign,
  verify as nodeVerify,
  type KeyObject,
} from "node:crypto";

const B64 = (b: Uint8Array | Buffer): string => Buffer.from(b).toString("base64");
const UNB64 = (s: string): Buffer => Buffer.from(s, "base64");

// ---- raw <-> DER wrappers (ed25519 / x25519) ----

const ED25519_PKCS8_PREFIX = Buffer.from("302e020100300506032b657004220420", "hex");
const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");
const X25519_PKCS8_PREFIX = Buffer.from("302e020100300506032b656e04220420", "hex");
const X25519_SPKI_PREFIX = Buffer.from("302a300506032b656e032100", "hex");

export function ed25519PrivateFromSecret(secretB64: string): KeyObject {
  const raw = UNB64(secretB64);
  if (raw.length !== 32) throw new Error("ed25519 secret must be 32 bytes");
  return createPrivateKey({
    key: Buffer.concat([ED25519_PKCS8_PREFIX, raw]),
    format: "der",
    type: "pkcs8",
  });
}

export function ed25519PublicFromPrivate(priv: KeyObject): string {
  const pub = createPublicKey(priv);
  const der = pub.export({ format: "der", type: "spki" }) as Buffer;
  // SPKI = prefix(12) || raw pubkey(32)
  return B64(der.subarray(der.length - 32));
}

export function x25519PrivateFromSecret(secretB64: string): KeyObject {
  const raw = UNB64(secretB64);
  if (raw.length !== 32) throw new Error("x25519 secret must be 32 bytes");
  return createPrivateKey({
    key: Buffer.concat([X25519_PKCS8_PREFIX, raw]),
    format: "der",
    type: "pkcs8",
  });
}

export function x25519PublicFromSecret(secretB64: string): string {
  const priv = x25519PrivateFromSecret(secretB64);
  const pub = createPublicKey(priv);
  const der = pub.export({ format: "der", type: "spki" }) as Buffer;
  return B64(der.subarray(der.length - 32));
}

function x25519PublicFromB64(pubB64: string): KeyObject {
  const raw = UNB64(pubB64);
  if (raw.length !== 32) throw new Error("x25519 public key must be 32 bytes");
  return createPublicKey({
    key: Buffer.concat([X25519_SPKI_PREFIX, raw]),
    format: "der",
    type: "spki",
  });
}

// ---- Ed25519 challenge-response ----

/** Sign the challenge nonce (raw UTF-8 bytes of the base64 nonce string). */
export function signNonce(secretB64: string, nonce: string): string {
  const priv = ed25519PrivateFromSecret(secretB64);
  const sig = nodeSign(null, Buffer.from(nonce, "utf8"), priv);
  return B64(sig);
}

export function verifySig(publicB64: string, nonce: string, sigB64: string): boolean {
  const raw = UNB64(publicB64);
  const pub = createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, raw]),
    format: "der",
    type: "spki",
  });
  try {
    return nodeVerify(null, Buffer.from(nonce, "utf8"), pub, UNB64(sigB64));
  } catch {
    return false;
  }
}

// ---- X25519 shared secret + HKDF ----

const HKDF_INFO = Buffer.from("pitether-v2-seal");

/** Derive the 32-byte shared secret from our static x25519 + peer public. */
export function sharedSecret(ourSecretB64: string, peerPublicB64: string): Buffer {
  const priv = x25519PrivateFromSecret(ourSecretB64);
  const pub = x25519PublicFromB64(peerPublicB64);
  const shared = diffieHellman({ privateKey: priv, publicKey: pub });
  return Buffer.from(shared);
}

function frameKey(shared: Buffer, salt: Buffer): Buffer {
  return Buffer.from(hkdfSync("sha256", shared, salt, HKDF_INFO, 32));
}

// ---- sealed boxes (match Rust protocol::sealed) ----

/** Seal plaintext bytes -> base64(salt||nonce||ciphertext||tag). */
export function seal(shared: Buffer, plaintext: Uint8Array | string): string {
  const salt = randomBytes(16);
  const nonce = randomBytes(12);
  const cipher = createCipheriv("chacha20-poly1305", frameKey(shared, salt), nonce, {
    authTagLength: 16,
  });
  const data = typeof plaintext === "string" ? Buffer.from(plaintext, "utf8") : Buffer.from(plaintext);
  const enc = Buffer.concat([cipher.update(data), cipher.final()]);
  const tag = cipher.getAuthTag();
  return B64(Buffer.concat([salt, nonce, enc, tag]));
}

/** Open base64(salt||nonce||ciphertext||tag) -> plaintext bytes. */
export function open(shared: Buffer, sealedB64: string): Buffer {
  const raw = UNB64(sealedB64);
  if (raw.length < 16 + 12 + 16) throw new Error("sealed box too short");
  const salt = raw.subarray(0, 16);
  const nonce = raw.subarray(16, 28);
  const ciphertext = raw.subarray(28, raw.length - 16);
  const tag = raw.subarray(raw.length - 16);
  const decipher = createDecipheriv("chacha20-poly1305", frameKey(shared, salt), nonce, {
    authTagLength: 16,
  });
  decipher.setAuthTag(tag);
  return Buffer.concat([decipher.update(ciphertext), decipher.final()]);
}

/** Convenience: seal a JSON-serializable payload. */
export function sealJson(shared: Buffer, payload: unknown): string {
  return seal(shared, JSON.stringify(payload));
}

/** Convenience: open + JSON.parse. */
export function openJson(shared: Buffer, sealedB64: string): unknown {
  return JSON.parse(open(shared, sealedB64).toString("utf8"));
}