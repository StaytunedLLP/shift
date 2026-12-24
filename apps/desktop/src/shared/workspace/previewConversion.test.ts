import { describe, expect, it } from "vitest";
import {
  isAuthoredPreviewPath,
  isCompiledFontPath,
  isConvertiblePreviewPath,
} from "./previewConversion";

describe("preview conversion capability", () => {
  it.each(["font.ufo", "/tmp/font.designspace", "C:\\Fonts\\Family.GLYPHS", "font.glyphspackage"])(
    "classifies %s as an authored convertible preview",
    (sourcePath) => {
      expect(isAuthoredPreviewPath(sourcePath)).toBe(true);
      expect(isCompiledFontPath(sourcePath)).toBe(false);
      expect(isConvertiblePreviewPath(sourcePath)).toBe(true);
    },
  );

  it.each(["font.ttf", "/tmp/fonts.with.dots/font.otf", "family.TTC", "web.woff2"])(
    "classifies %s as a compiled font preview",
    (sourcePath) => {
      expect(isAuthoredPreviewPath(sourcePath)).toBe(false);
      expect(isCompiledFontPath(sourcePath)).toBe(true);
      expect(isConvertiblePreviewPath(sourcePath)).toBe(true);
    },
  );

  it.each([".ufo", "font.shift", "font.txt"])(
    "keeps %s outside preview conversion",
    (sourcePath) => {
      expect(isAuthoredPreviewPath(sourcePath)).toBe(false);
      expect(isCompiledFontPath(sourcePath)).toBe(false);
      expect(isConvertiblePreviewPath(sourcePath)).toBe(false);
    },
  );
});
