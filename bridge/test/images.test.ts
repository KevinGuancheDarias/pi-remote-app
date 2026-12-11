import { test } from "node:test";
import assert from "node:assert/strict";

import { validateImage, validateImages, MAX_IMAGE_BYTES, MAX_RESULT_IMAGES, IMAGE_MIME_BY_EXT, extractToolResultImages } from "../src/images.ts";

const PNG_1PX =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=";

test("valid png passes", () => {
  const v = validateImage({ data: PNG_1PX, mime: "image/png" });
  assert.ok(v.ok);
});

test("all whitelisted mimes pass", () => {
  for (const mime of ["image/jpeg", "image/png", "image/webp", "image/gif"]) {
    assert.ok(validateImage({ data: PNG_1PX, mime }).ok, mime);
  }
});

test("unknown mime rejected", () => {
  const v = validateImage({ data: PNG_1PX, mime: "image/svg+xml" });
  assert.ok(!v.ok);
  if (!v.ok) assert.match(v.error, /unsupported image mime/);
});

test("oversized image rejected", () => {
  // ~11 MB of base64 'A'
  const big = "A".repeat(Math.ceil((MAX_IMAGE_BYTES + 1024) / 3) * 4);
  const v = validateImage({ data: big, mime: "image/png" });
  assert.ok(!v.ok);
  if (!v.ok) assert.match(v.error, /exceeds/);
});

test("data URL rejected", () => {
  const v = validateImage({ data: `data:image/png;base64,${PNG_1PX}`, mime: "image/png" });
  assert.ok(!v.ok);
});

test("empty / malformed rejected", () => {
  assert.ok(!validateImage({ data: "", mime: "image/png" }).ok);
  assert.ok(!validateImage({ mime: "image/png" }).ok);
  assert.ok(!validateImage(null).ok);
  assert.ok(!validateImage("nope").ok);
});

test("array validation", () => {
  const ok = validateImages([{ data: PNG_1PX, mime: "image/png" }]);
  assert.ok(ok.ok);
  if (ok.ok) assert.equal(ok.images.length, 1);

  const bad = validateImages([{ data: PNG_1PX, mime: "image/bmp" }]);
  assert.ok(!bad.ok);

  assert.ok(!validateImages("not an array").ok);
});

// ---- tool-result passive mirroring (extractToolResultImages) ----

test("extension map covers the wire whitelist", () => {
  assert.equal(IMAGE_MIME_BY_EXT[".png"], "image/png");
  assert.equal(IMAGE_MIME_BY_EXT[".jpg"], "image/jpeg");
  assert.equal(IMAGE_MIME_BY_EXT[".jpeg"], "image/jpeg");
  assert.equal(IMAGE_MIME_BY_EXT[".webp"], "image/webp");
  assert.equal(IMAGE_MIME_BY_EXT[".gif"], "image/gif");
  assert.equal(IMAGE_MIME_BY_EXT[".svg"], undefined);
  assert.equal(IMAGE_MIME_BY_EXT[".bmp"], undefined);
});

test("tool-result images map to wire form, malformed skipped", () => {
  const out = extractToolResultImages([
    { type: "text", text: "look" },
    { type: "image", data: PNG_1PX, mimeType: "image/png" },
    { type: "image", data: "", mimeType: "image/png" }, // empty: skipped
    { type: "image", data: PNG_1PX }, // no mime: skipped
    { type: "image", data: PNG_1PX, mimeType: "image/svg+xml" }, // not whitelisted
    null,
    "garbage",
  ]);
  assert.equal(out.length, 1);
  assert.deepEqual(out[0], { data: PNG_1PX, mime: "image/png" });
  assert.deepEqual(extractToolResultImages("not an array"), []);
  assert.deepEqual(extractToolResultImages(undefined), []);
});

test("tool-result images respect the count cap", () => {
  const many = Array.from({ length: MAX_RESULT_IMAGES + 2 }, () => ({
    type: "image",
    data: PNG_1PX,
    mimeType: "image/png",
  }));
  assert.equal(extractToolResultImages(many).length, MAX_RESULT_IMAGES);
});

test("tool-result images respect the byte budget (sealed frame ceiling)", () => {
  // ~6 MB decoded each: the first fits the 10 MB budget, the second does
  // not — a two-max-image result would blow the relay's 20 MiB frame cap
  // once sealed, so the overflow block is dropped.
  const big = "A".repeat((6 * 1024 * 1024 * 4) / 3);
  const out = extractToolResultImages([
    { type: "image", data: big, mimeType: "image/png" },
    { type: "image", data: big, mimeType: "image/png" },
  ]);
  assert.equal(out.length, 1);
  // A small block AFTER an over-budget one still fits (budget is remaining).
  const out2 = extractToolResultImages([
    { type: "image", data: big, mimeType: "image/png" },
    { type: "image", data: PNG_1PX, mimeType: "image/png" },
  ]);
  assert.equal(out2.length, 2);
  assert.ok(out2[1].data === PNG_1PX);
  assert.ok(MAX_IMAGE_BYTES === 10 * 1024 * 1024);
});