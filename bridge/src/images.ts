/**
 * Image attachment validation (pure, unit-testable).
 * Strict: size cap + mime whitelist, per AGENTS.md protocol facts.
 */
import type { WireImage } from "./wire.ts";

export const MAX_IMAGE_BYTES = 10 * 1024 * 1024; // 10 MB raw
export const IMAGE_MIME_WHITELIST = ["image/jpeg", "image/png", "image/webp", "image/gif"] as const;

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