const AUTHORED_PREVIEW_EXTENSIONS = new Set([".designspace", ".glyphs", ".glyphspackage", ".ufo"]);

const COMPILED_FONT_EXTENSIONS = new Set([".ttf", ".otf", ".ttc", ".otc", ".woff", ".woff2"]);

function pathExtension(sourcePath: string): string | null {
  const separatorIndex = Math.max(sourcePath.lastIndexOf("/"), sourcePath.lastIndexOf("\\"));
  const extensionIndex = sourcePath.lastIndexOf(".");
  if (extensionIndex <= separatorIndex + 1) return null;

  return sourcePath.slice(extensionIndex).toLowerCase();
}

/** Returns whether a read-only preview is an authored source (UFO, Designspace, Glyphs). */
export function isAuthoredPreviewPath(sourcePath: string): boolean {
  const extension = pathExtension(sourcePath);
  return extension !== null && AUTHORED_PREVIEW_EXTENSIONS.has(extension);
}

/** Returns whether a path points to a compiled binary font file. */
export function isCompiledFontPath(sourcePath: string): boolean {
  const extension = pathExtension(sourcePath);
  return extension !== null && COMPILED_FONT_EXTENSIONS.has(extension);
}

/**
 * Returns whether a read-only preview can be converted into a canonical Shift
 * document (authored sources directly; compiled fonts after content-based
 * pre-import inspection confirms editability).
 */
export function isConvertiblePreviewPath(sourcePath: string): boolean {
  return isAuthoredPreviewPath(sourcePath) || isCompiledFontPath(sourcePath);
}
