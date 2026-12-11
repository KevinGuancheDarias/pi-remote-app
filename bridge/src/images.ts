/**
 * Image attachment validation (pure, unit-testable).
 * Strict: size cap + mime whitelist, per AGENTS.md protocol facts.
 */
import type { WireImage } from "./wire.ts";

export const MAX_IMAGE_BYTES = 10 * 1024 * 1024; // 10 MB raw
export const IMAGE_MIME_WHITELIST = ["image/jpeg", "image/png", "image/webp", "image/gif"] as const;

/** File extension → mime for the `send_image` tool's path sniffing (the
 * wire whitelist in mirror; anything not listed is rejected). */
export const IMAGE_MIME_BY_EXT: Record<string, string> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
};

/** Max image blocks mirrored out of a single tool result. The real budget
 * is bytes (below); this caps pathological many-tiny-image results. */
export const MAX_RESULT_IMAGES = 4;

export type ImageValidation =
  | { ok: true; image: WireImage }
  | { ok: false; error: string };

/** Decode base64 length without materializing the buffer twice. */
function decodedSize(b64: string): number {
  const padding = b64.endsWith("==") ? 2 : b64.endsWith("=") ? 1 : 0;
  return Math.floor((b64.length * 3) / 4) - padding;
}

export function validateImage(image: unknown): ImageValidation {
  if (typeof image !== "object" || image === null) {
    return { ok: false, error: "image must be an object" };
  }
  const { data, mime } = image as Record<string, unknown>;
  if (typeof data !== "string" || data.length === 0) {
    return { ok: false, error: "image.data must be a non-empty base64 string" };
  }
  if (typeof mime !== "string" || !IMAGE_MIME_WHITELIST.includes(mime as (typeof IMAGE_MIME_WHITELIST)[number])) {
    return { ok: false, error: `unsupported image mime: ${String(mime)}` };
  }
  const size = decodedSize(data);
  if (size > MAX_IMAGE_BYTES) {
    return { ok: false, error: `image exceeds ${MAX_IMAGE_BYTES} bytes` };
  }
  // Reject data URLs smuggled as base64.
  if (data.startsWith("data:")) {
    return { ok: false, error: "image.data must be raw base64, not a data URL" };
  }
  return { ok: true, image: { data, mime } };
}

export function validateImages(images: unknown): { ok: true; images: WireImage[] } | { ok: false; error: string } {
  if (!Array.isArray(images)) {
    return { ok: false, error: "images must be an array" };
  }
  const out: WireImage[] = [];
  for (const img of images) {
    const v = validateImage(img);
    if (!v.ok) return v;
    out.push(v.image);
  }
  return { ok: true, images: out };
}

/**
 * Extract + validate image blocks from a tool result's content array
 * (Pi carries `{type:"image", data, mimeType}`), mapped to the wire form
 * `{data, mime}`. This is the passive-mirroring path: tools that produce
 * images (e.g. `read` on a picture, codemode image generation) surface on
 * the remote clients without the agent doing anything special.
 *
 * Budget: at most {@link MAX_RESULT_IMAGES} images and a combined raw size
 * of {@link MAX_IMAGE_BYTES} — one sealed max image fits the relay's frame
 * ceiling (~16/9× inflation), so the per-frame total must not exceed the
 * inbound cap either. Blocks beyond the budget, malformed blocks, and
 * disallowed mimes are skipped defensively — the mirror never throws.
 */
export function extractToolResultImages(content: unknown): WireImage[] {
  if (!Array.isArray(content)) return [];
  const out: WireImage[] = [];
  let budget = MAX_IMAGE_BYTES;
  for (const c of content) {
    if (out.length >= MAX_RESULT_IMAGES) break;
    const block = c as { type?: unknown; data?: unknown; mimeType?: unknown } | null;
    if (block === null || typeof block !== "object" || block.type !== "image") continue;
    const v = validateImage({ data: block.data, mime: block.mimeType });
    if (!v.ok) continue;
    const size = decodedSize(v.image.data);
    if (size > budget) continue;
    budget -= size;
    out.push(v.image);
  }
  return out;
}