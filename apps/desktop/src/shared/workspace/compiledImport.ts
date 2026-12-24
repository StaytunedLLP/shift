/** Shared types for compiled font pre-import inspection, compatibility reports, and explicit corrections. */

export type CompiledFontFormat =
  | "staticTtf"
  | "staticOtf"
  | "variableTtf"
  | "variableCff2"
  | "fontCollection"
  | "woff1"
  | "woff2"
  | "unsupported"
  | "malformed";

export type OutlineFlavor =
  | "trueTypeQuadratic"
  | "trueTypeCubic"
  | "cffCubic"
  | "cff2Cubic"
  | "none";

export type CompatibilityStatus =
  | "editableAndSupported"
  | "preservedWithLimitations"
  | "notSupported"
  | "requiresFurtherAnalysis";

export type DiagnosticSeverity = "error" | "warning" | "info";

export type DiagnosticCategory =
  | "integrity"
  | "glyphStructure"
  | "component"
  | "metrics"
  | "variableFont"
  | "kerningAndLayout"
  | "hintingAndColor"
  | "metadata";

export type CorrectionCategory =
  | "safeNormalization"
  | "geometryChanging"
  | "potentiallyDestructive"
  | "manualReviewRequired";

export interface DetectedAxis {
  readonly tag: string;
  readonly name: string;
  readonly minValue: number;
  readonly defaultValue: number;
  readonly maxValue: number;
  readonly hidden: boolean;
}

export interface DetectedInstance {
  readonly name: string;
  readonly postscriptName: string | null;
  readonly coordinates: Record<string, number>;
}

export interface CompiledFontIdentity {
  readonly familyName: string | null;
  readonly styleName: string | null;
  readonly fullName: string | null;
  readonly postscriptName: string | null;
  readonly versionString: string | null;
  readonly versionMajor: number | null;
  readonly versionMinor: number | null;
  readonly unitsPerEm: number | null;
  readonly glyphCount: number;
  readonly unicodeCount: number;
  readonly weightClass: number | null;
  readonly widthClass: number | null;
  readonly isVariable: boolean;
  readonly axes: readonly DetectedAxis[];
  readonly instances: readonly DetectedInstance[];
  readonly collectionFaceCount: number | null;
  readonly copyright: string | null;
  readonly trademark: string | null;
  readonly designer: string | null;
  readonly designerUrl: string | null;
  readonly manufacturer: string | null;
  readonly manufacturerUrl: string | null;
  readonly license: string | null;
  readonly licenseUrl: string | null;
  readonly description: string | null;
}

export interface TableInventory {
  readonly allTags: readonly string[];
  readonly outlineFlavor: OutlineFlavor | null;
  readonly layoutTables: readonly string[];
  readonly hintingTables: readonly string[];
  readonly hintedGlyphCount: number;
  readonly colorTables: readonly string[];
  readonly variationTables: readonly string[];
  readonly avarVersion: string | null;
  readonly kerningSources: readonly string[];
  readonly legacyKernPairCount: number;
  readonly hasVerticalMetrics: boolean;
  readonly unknownTables: readonly string[];
}

export interface ComponentIssue {
  readonly glyphIndex: number;
  readonly glyphName: string;
  readonly componentIndex: number;
  readonly baseGlyphIndex: number;
  readonly baseGlyphName: string | null;
  readonly kind:
    | "missingReference"
    | "circularReference"
    | "pointMatchedAnchor"
    | "approximateTransform"
    | "singularTransform";
  readonly detail: string;
}

export interface ComponentSummary {
  readonly compositeGlyphCount: number;
  readonly totalComponentRefs: number;
  readonly nestedCompositeCount: number;
  readonly repeatedComponentGlyphCount: number;
  readonly transformedComponentCount: number;
  readonly pointMatchedComponentCount: number;
  readonly approximateTransformCount: number;
  readonly singularTransformCount: number;
  readonly invalidRefCount: number;
  readonly circularRefCount: number;
  readonly issues: readonly ComponentIssue[];
}

export interface CompatibilityItem {
  readonly feature: string;
  readonly status: CompatibilityStatus;
  readonly summary: string;
  readonly tables: readonly string[];
}

export interface CompiledImportDiagnostic {
  readonly code: string;
  readonly severity: DiagnosticSeverity;
  readonly category: DiagnosticCategory;
  readonly glyphName: string | null;
  readonly message: string;
}

export interface CompiledFontInspection {
  readonly format: CompiledFontFormat;
  readonly canImportEditable: boolean;
  readonly blockingReason: string | null;
  readonly identity: CompiledFontIdentity;
  readonly tables: TableInventory;
  readonly components: ComponentSummary;
  readonly compatibility: readonly CompatibilityItem[];
  readonly diagnostics: readonly CompiledImportDiagnostic[];
  readonly duplicateGlyphNames: readonly string[];
}

export interface ImportCorrection {
  readonly id: string;
  readonly category: CorrectionCategory;
  readonly title: string;
  readonly description: string;
  readonly glyphName: string | null;
  readonly beforeSummary: string;
  readonly afterSummary: string;
  readonly applicable: boolean;
}

export interface CompiledFontInspectionPayload {
  readonly inspection: CompiledFontInspection;
  readonly plannedCorrections: readonly ImportCorrection[];
}

export interface CorrectionAuditEntry {
  readonly id: string;
  readonly category: CorrectionCategory;
  readonly title: string;
  readonly glyphName: string | null;
  readonly applied: boolean;
  readonly beforeSummary: string;
  readonly afterSummary: string;
  readonly intentCount: number;
}

export interface CorrectionAuditTrail {
  readonly entries: readonly CorrectionAuditEntry[];
  readonly appliedCount: number;
  readonly skippedCount: number;
}
