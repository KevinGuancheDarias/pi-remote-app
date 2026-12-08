import { test } from "node:test";
import assert from "node:assert/strict";

import { validateImage, validateImages, MAX_IMAGE_BYTES } from "../src/images.ts";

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