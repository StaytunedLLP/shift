# Compiled Font Import (Static TTF / OTF)

Shift supports **editable import of static compiled OpenType fonts** (TrueType `.ttf` with `glyf` outlines and OpenType/CFF `.otf` with `CFF ` outlines), alongside a pre-import compatibility report, automatic component preservation from `glyf` composite records, typed diagnostics, and explicit opt-in auto-corrections.

## Format Detection & Compatibility

Format detection inspects file bytes directly (not just the file extension):

| Detected Format | Editable Import | Behavior |
|---|---|---|
| **Static TrueType (`TTF` / `glyf`)** | Supported | Full editable import into `.shift`, preserving quadratic outlines, `glyf` composite components, metrics, vertical advances (`vmtx`), and legacy `kern` format 0 pairs. |
| **Static OpenType (`OTF` / `CFF`)** | Supported | Full editable import into `.shift`, preserving cubic outlines, metrics, vertical advances (`vmtx`), and legacy `kern` format 0 pairs. |
| **Variable TrueType (`TTF` + `fvar`/`gvar`)** | View-only | Detected accurately with axes and instances; blocked from editable import with an explicit compatibility report explaining why editable variable binary import is not yet supported. |
| **Variable CFF2 (`OTF` + `CFF2`/`fvar`)** | View-only | Detected accurately; blocked from editable import with diagnostics. |
| **Font Collections (`TTC` / `OTC`)** | Not supported | Detected via `ttcf` signature with face count; blocked from direct editable import. |
| **Web Fonts (`WOFF` / `WOFF2`)** | Not supported | Detected via `wOFF`/`wOF2` signatures; decompress to static TTF/OTF before importing. |
| **Unsupported / Malformed** | Not supported | Fails safely with typed integrity diagnostics and never mutates or creates partial documents. |

## Pre-Import Compatibility Report

Before creating an editable `.shift` project, Shift inspects the compiled font and classifies every detected feature into four statuses:

1. **Editable & Supported** — outlines, glyph order, Unicode mappings, font metrics, advance widths, `vmtx` heights, `glyf` composite components, and legacy `kern` format 0 pairs.
2. **Preserved with Limitations** — features that are imported with documented caveats (e.g., duplicate glyph names disambiguated deterministically as `<name>.gid<N>`, point-matched component anchors resolved to offsets, or approximate/singular component transforms).
3. **Not Supported** — features present in the compiled binary that Shift does not currently reconstruct into editable source (e.g., binary `GSUB`/`GPOS` OpenType layout tables, TrueType/CFF hinting programs, color tables, or variable font variation tables).
4. **Requires Further Analysis** — unknown/custom SFNT tables or complex constructs flagged for manual review.

Importing never overwrites the original `.ttf`/`.otf` file; Shift always writes a new `.shift` document.

## Automatic Component Preservation

For TrueType (`glyf`) fonts, Shift reads actual `CompositeGlyph` records directly from the binary:

- Preserves base glyph references, component ordering, and 2x2 affine transforms (scale, rotation, reflection, skew) plus translation.
- Honors `SCALED_COMPONENT_OFFSET` / `UNSCALED_COMPONENT_OFFSET` flags and resolves point-matched anchor attachments (`ARGS_ARE_XY_VALUES == 0`) with cycle protection.
- Preserves nested composites and repeated component references.
- Flags invalid/out-of-range GIDs (`CF201`), circular references (`CF202`), point-matched anchors (`CF203`), and approximate/singular transforms (`CF204`) without panicking or silently decomposing components.
- Never guesses components by visual similarity on simple glyphs.

## Explicit, Opt-In Auto-Corrections

Auto-corrections are **never applied silently**:

- Every proposed correction is categorized as **Safe normalization**, **Geometry-changing**, **Potentially destructive**, or **Manual review**, with explicit before/after summaries.
- In both the Desktop dialog and CLI, all corrections are **unchecked/disabled by default**. Declining all corrections results in zero post-import mutations.
- Selected corrections execute through `FontWorkspace::apply` as a **single atomic, undoable transaction** and produce a structured `CorrectionAuditTrail`.

## CLI Usage

Inspect a compiled font without creating a `.shift` file:

```sh
shift import path/to/Font.ttf --inspect
shift import path/to/Font.ttf --inspect --json
```

Import a static compiled font into a new `.shift` document (no auto-corrections applied by default):

```sh
shift import path/to/Font.ttf --output Font.shift
```

Opt in to specific corrections or all safe normalizations:

```sh
shift import path/to/Font.ttf --output Font.shift --apply-safe-corrections
shift import path/to/Font.ttf --output Font.shift --apply-correction <CORRECTION_ID>
```

## Export Behavior

Edited `.shift` documents created from either static TTF or static OTF sources export through Shift's `FontExporter` (compiling directly to TrueType `.ttf` via `fontir`/`fontc`, or exporting to `.ufo` / `.designspace`).
