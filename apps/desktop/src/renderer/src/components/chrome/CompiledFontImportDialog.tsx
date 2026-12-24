import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Button,
  Checkbox,
  CheckboxIndicator,
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogPopup,
  DialogPortal,
  DialogTitle,
  Separator,
  cn,
} from "@shift/ui";
import { message } from "@shared/messages";
import type {
  CompatibilityStatus,
  CompiledFontFormat,
  CompiledFontInspectionPayload,
  CorrectionCategory,
  DiagnosticSeverity,
} from "@shared/workspace/compiledImport";

export interface CompiledFontImportDialogProps {
  open: boolean;
  loading: boolean;
  error: string | null;
  payload: CompiledFontInspectionPayload | null;
  onOpenChange: (open: boolean) => void;
  onImport: (selectedCorrectionIds: readonly string[]) => Promise<void>;
}

const FORMAT_LABELS: Record<CompiledFontFormat, string> = {
  staticTtf: "Static TrueType (TTF)",
  staticOtf: "Static OpenType (CFF/OTF)",
  variableTtf: "Variable TrueType (TTF)",
  variableCff2: "Variable OpenType (CFF2)",
  fontCollection: "OpenType Font Collection (TTC/OTC)",
  woff1: "WOFF 1.0",
  woff2: "WOFF 2.0",
  unsupported: "Unsupported format",
  malformed: "Malformed or unreadable font",
};

const COMPATIBILITY_LABELS: Record<CompatibilityStatus, string> = {
  editableAndSupported: "Editable",
  preservedWithLimitations: "Limited",
  notSupported: "Unsupported",
  requiresFurtherAnalysis: "Needs review",
};

const COMPATIBILITY_CLASSES: Record<CompatibilityStatus, string> = {
  editableAndSupported: "border-tag-green/40 bg-tag-green/10 text-tag-green",
  preservedWithLimitations: "border-warning/40 bg-warning/10 text-warning",
  notSupported: "border-destructive/40 bg-destructive/10 text-destructive",
  requiresFurtherAnalysis: "border-accent/40 bg-accent/10 text-accent",
};

const SEVERITY_CLASSES: Record<DiagnosticSeverity, string> = {
  error: "text-destructive",
  warning: "text-warning",
  info: "text-secondary",
};

const CATEGORY_LABELS: Record<CorrectionCategory, string> = {
  safeNormalization: "Safe normalization",
  geometryChanging: "Geometry-changing",
  potentiallyDestructive: "Potentially destructive",
  manualReviewRequired: "Manual review",
};

/**
 * Pre-import compatibility report, diagnostics, and explicit opt-in
 * auto-correction picker for compiled OpenType/TrueType fonts.
 */
export const CompiledFontImportDialog = ({
  open,
  loading,
  error,
  payload,
  onOpenChange,
  onImport,
}: CompiledFontImportDialogProps) => {
  const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(() => new Set());
  const [importing, setImporting] = useState(false);

  useEffect(() => {
    if (!open) {
      setSelectedIds(new Set());
      setImporting(false);
    }
  }, [open]);

  const inspection = payload?.inspection ?? null;
  const plannedCorrections = payload?.plannedCorrections ?? [];

  const safeIds = useMemo(
    () =>
      plannedCorrections
        .filter((item) => item.applicable && item.category === "safeNormalization")
        .map((item) => item.id),
    [plannedCorrections],
  );

  const toggleCorrection = useCallback((id: string, checked: boolean) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (checked) {
        next.add(id);
      } else {
        next.delete(id);
      }
      return next;
    });
  }, []);

  const handleSelectSafe = useCallback(() => {
    setSelectedIds(new Set(safeIds));
  }, [safeIds]);

  const handleClearAll = useCallback(() => {
    setSelectedIds(new Set());
  }, []);

  const handleImportClick = useCallback(async () => {
    if (!inspection?.canImportEditable || importing) return;
    setImporting(true);
    try {
      await onImport(Array.from(selectedIds));
    } finally {
      setImporting(false);
    }
  }, [inspection, importing, onImport, selectedIds]);

  const canImport = Boolean(inspection?.canImportEditable) && !loading && !error;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogPortal>
        <DialogBackdrop />
        <DialogPopup
          className={cn(
            "fixed left-1/2 top-1/2 flex max-h-160 w-140 max-w-full -translate-x-1/2 -translate-y-1/2 flex-col",
            "border border-line-subtle bg-surface-muted p-4",
          )}
        >
          <DialogTitle className="text-base font-medium text-primary">
            {inspection && !inspection.canImportEditable
              ? message("compiledImport.blocked.title")
              : message("compiledImport.title")}
          </DialogTitle>

          <div className="mt-3 flex-1 space-y-3 overflow-y-auto pr-1 text-xs">
            {loading && <p className="text-secondary">{message("compiledImport.loading")}</p>}

            {error && (
              <div
                role="alert"
                className="rounded border border-destructive/40 bg-destructive/10 p-2 text-destructive"
              >
                {error}
              </div>
            )}

            {inspection && (
              <>
                <section aria-label="Font identity" className="space-y-1">
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-medium text-primary">
                      {inspection.identity.familyName ?? "Untitled"}{" "}
                      {inspection.identity.styleName ?? ""}
                    </span>
                    <span className="rounded border border-line-subtle px-1.5 py-0.5 text-ui text-secondary">
                      {FORMAT_LABELS[inspection.format]}
                    </span>
                  </div>
                  <p className="text-secondary">
                    {inspection.identity.glyphCount} glyphs · {inspection.identity.unicodeCount}{" "}
                    Unicode mappings
                    {inspection.identity.unitsPerEm !== null
                      ? ` · ${inspection.identity.unitsPerEm} UPM`
                      : ""}
                    {inspection.components.compositeGlyphCount > 0
                      ? ` · ${inspection.components.compositeGlyphCount} composites (${inspection.components.totalComponentRefs} component refs)`
                      : ""}
                  </p>
                  {inspection.identity.axes.length > 0 && (
                    <p className="text-secondary">
                      Axes:{" "}
                      {inspection.identity.axes
                        .map((axis) => `${axis.tag} (${axis.minValue}–${axis.maxValue})`)
                        .join(", ")}
                    </p>
                  )}
                </section>

                {inspection.blockingReason && (
                  <div
                    role="alert"
                    className="rounded border border-warning/40 bg-warning/10 p-2 text-warning"
                  >
                    {inspection.blockingReason}
                  </div>
                )}

                <Separator />

                <section aria-label="Compatibility report" className="space-y-1.5">
                  <h3 className="text-ui font-semibold uppercase tracking-wide text-secondary">
                    {message("compiledImport.compatibility.heading")}
                  </h3>
                  <ul className="space-y-1.5">
                    {inspection.compatibility.map((item) => (
                      <li
                        key={item.feature}
                        className="rounded border border-line-subtle bg-surface p-2"
                      >
                        <div className="flex items-center justify-between gap-2">
                          <span className="font-medium text-primary">{item.feature}</span>
                          <span
                            className={cn(
                              "rounded border px-1.5 py-0.5 text-xs font-medium",
                              COMPATIBILITY_CLASSES[item.status],
                            )}
                          >
                            {COMPATIBILITY_LABELS[item.status]}
                          </span>
                        </div>
                        <p className="mt-1 text-secondary">{item.summary}</p>
                      </li>
                    ))}
                  </ul>
                </section>

                {inspection.diagnostics.length > 0 && (
                  <>
                    <Separator />
                    <section aria-label="Diagnostics" className="space-y-1.5">
                      <h3 className="text-ui font-semibold uppercase tracking-wide text-secondary">
                        {message("compiledImport.diagnostics.heading")} (
                        {inspection.diagnostics.length})
                      </h3>
                      <ul className="space-y-1">
                        {inspection.diagnostics.map((diag, idx) => (
                          <li
                            key={`${diag.code}-${idx}`}
                            className="rounded border border-line-subtle bg-surface px-2 py-1.5"
                          >
                            <span
                              className={cn(
                                "font-mono font-medium",
                                SEVERITY_CLASSES[diag.severity],
                              )}
                            >
                              [{diag.code}]
                            </span>{" "}
                            <span className="text-primary">{diag.message}</span>
                          </li>
                        ))}
                      </ul>
                    </section>
                  </>
                )}

                {inspection.canImportEditable && plannedCorrections.length > 0 && (
                  <>
                    <Separator />
                    <section aria-label="Optional corrections" className="space-y-2">
                      <div className="flex items-center justify-between gap-2">
                        <h3 className="text-ui font-semibold uppercase tracking-wide text-secondary">
                          {message("compiledImport.corrections.heading")}
                        </h3>
                        <div className="flex items-center gap-1.5">
                          {safeIds.length > 0 && (
                            <Button size="sm" onClick={handleSelectSafe}>
                              {message("compiledImport.corrections.selectSafe")}
                            </Button>
                          )}
                          {selectedIds.size > 0 && (
                            <Button size="sm" onClick={handleClearAll}>
                              {message("compiledImport.corrections.clearAll")}
                            </Button>
                          )}
                        </div>
                      </div>
                      <p className="text-secondary">
                        {message("compiledImport.corrections.description")}
                      </p>
                      <ul className="space-y-1.5">
                        {plannedCorrections.map((item) => {
                          const checked = selectedIds.has(item.id);
                          return (
                            <li
                              key={item.id}
                              className="rounded border border-line-subtle bg-surface p-2"
                            >
                              <label className="flex items-start gap-2">
                                <Checkbox
                                  checked={checked}
                                  disabled={!item.applicable}
                                  onCheckedChange={(next) =>
                                    toggleCorrection(item.id, Boolean(next))
                                  }
                                  aria-label={item.title}
                                >
                                  <CheckboxIndicator />
                                </Checkbox>
                                <div className="min-w-0 flex-1">
                                  <div className="flex items-center justify-between gap-2">
                                    <span className="font-medium text-primary">{item.title}</span>
                                    <span className="rounded border border-line-subtle px-1.5 py-0.5 text-xs text-secondary">
                                      {CATEGORY_LABELS[item.category]}
                                    </span>
                                  </div>
                                  <p className="mt-0.5 text-secondary">
                                    {item.beforeSummary} → {item.afterSummary}
                                  </p>
                                </div>
                              </label>
                            </li>
                          );
                        })}
                      </ul>
                    </section>
                  </>
                )}
              </>
            )}
          </div>

          <div className="mt-3 flex items-center justify-end gap-2 border-t border-line-subtle pt-3">
            {canImport ? (
              <>
                <DialogClose render={<Button size="sm">{message("action.cancel")}</Button>} />
                <Button
                  size="sm"
                  variant="primary"
                  disabled={importing}
                  onClick={handleImportClick}
                >
                  {selectedIds.size > 0
                    ? message("compiledImport.action.importWithCorrections", {
                        count: selectedIds.size,
                      })
                    : message("action.saveAsShift")}
                </Button>
              </>
            ) : (
              <DialogClose
                render={
                  <Button size="sm" variant="primary" className="h-6 min-w-16 px-4">
                    {message("action.ok")}
                  </Button>
                }
              />
            )}
          </div>
        </DialogPopup>
      </DialogPortal>
    </Dialog>
  );
};
