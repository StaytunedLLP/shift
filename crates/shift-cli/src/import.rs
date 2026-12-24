//! `shift import`: read a font source into a new .shift document, glyphs and
//! all, the way the app opens a UFO, Designspace, Glyphs, TTF, or OTF font.

use std::path::{Path, PathBuf};

use miette::{IntoDiagnostic, Result, WrapErr, miette};
use serde::Serialize;
use shift_backends::{
    CompiledFontInspection, CorrectionAuditTrail, ImportCorrection, ImportLossKind,
    inspect_compiled_font, intents_for_selected_corrections, plan_compiled_import_corrections,
    safe_correction_ids,
};
use shift_font::FontIntentSet;
use shift_store::ShiftStore;

use crate::Report;
use crate::authoring::validate_new_document_path;
use crate::check::read_font;
use crate::cli::ImportArgs;

/// What one import wrote (or inspected), and what reading the source dropped.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportSummary {
    pub source: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<PathBuf>,
    pub glyphs: usize,
    pub masters: usize,
    pub instances: usize,
    /// What reading the source into Shift dropped or approximated.
    pub import: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspection: Option<CompiledFontInspection>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub planned_corrections: Vec<ImportCorrection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correction_audit: Option<CorrectionAuditTrail>,
}

impl Report for ImportSummary {
    fn render(&self) -> String {
        let mut lines = Vec::new();
        if let Some(document) = &self.document {
            lines.push(format!(
                "{}: {} glyphs, {} masters, {} named instances",
                document.display(),
                self.glyphs,
                self.masters,
                self.instances
            ));
        } else {
            lines.push(format!(
                "{}: inspection only ({} glyphs)",
                self.source.display(),
                self.glyphs
            ));
        }
        if let Some(inspection) = &self.inspection {
            lines.push(format!(
                "format: {} (editable import: {})",
                inspection.format.label(),
                if inspection.can_import_editable {
                    "supported"
                } else {
                    "not supported"
                }
            ));
            if let Some(reason) = &inspection.blocking_reason {
                lines.push(format!("blocked: {reason}"));
            }
            for item in &inspection.compatibility {
                lines.push(format!(
                    "compatibility [{:?}] {}: {}",
                    item.status, item.feature, item.summary
                ));
            }
            for diag in &inspection.diagnostics {
                lines.push(format!(
                    "diagnostic [{:?} {}]: {}",
                    diag.severity, diag.code, diag.message
                ));
            }
        }
        if !self.planned_corrections.is_empty() && self.document.is_none() {
            lines.push(format!(
                "planned corrections: {}",
                self.planned_corrections.len()
            ));
            for item in &self.planned_corrections {
                lines.push(format!(
                    "  [{}] ({:?}) {}: {} -> {}",
                    item.id, item.category, item.title, item.before_summary, item.after_summary
                ));
            }
        }
        if let Some(audit) = &self.correction_audit {
            lines.push(format!(
                "corrections: {} applied, {} skipped",
                audit.applied_count, audit.skipped_count
            ));
        }
        for loss in &self.import {
            lines.push(format!("note: reading the source: {loss}"));
        }
        lines.join("\n")
    }
}

/// Reads `args.source` and writes it as a new document at `args.output`, or
/// inspects a compiled font without creating a document when `--inspect` is set.
///
/// # Errors
///
/// Refuses an output that exists or doesn't end in `.shift`, refuses variable or
/// unsupported compiled fonts, and reports sources that can't be read and
/// documents that can't be written.
pub(crate) fn import(args: &ImportArgs) -> Result<ImportSummary> {
    let compiled_inspection = if args.inspect || is_compiled_font_candidate(&args.source) {
        Some(
            inspect_compiled_font(&args.source)
                .into_diagnostic()
                .wrap_err_with(|| format!("failed to read {}", args.source.display()))?,
        )
    } else {
        None
    };

    if args.inspect {
        let inspection = compiled_inspection.expect("inspection is always computed for --inspect");
        let (glyphs, planned_corrections) = if inspection.can_import_editable {
            let (font, _) = read_font(&args.source)?;
            let plan = plan_compiled_import_corrections(&font, &inspection);
            (font.glyph_count(), plan)
        } else {
            (inspection.identity.glyph_count, Vec::new())
        };
        return Ok(ImportSummary {
            source: args.source.clone(),
            document: None,
            glyphs,
            masters: usize::from(inspection.can_import_editable),
            instances: inspection.identity.instances.len(),
            import: Vec::new(),
            inspection: Some(inspection),
            planned_corrections,
            correction_audit: None,
        });
    }

    if let Some(inspection) = &compiled_inspection
        && !inspection.can_import_editable
    {
        let reason = inspection.blocking_reason.clone().unwrap_or_else(|| {
            format!(
                "{} is not supported for editable import",
                inspection.format.label()
            )
        });
        return Err(miette!("{reason}"));
    }

    let output = args
        .output
        .as_ref()
        .ok_or_else(|| miette!("--output <PATH> is required unless --inspect is set"))?;
    validate_new_document_path(output)?;
    let (mut font, losses) = read_font(&args.source)?;

    let (planned_corrections, correction_audit) = if let Some(inspection) = &compiled_inspection {
        let plan = plan_compiled_import_corrections(&font, inspection);
        let mut selected = args.apply_corrections.clone();
        if args.apply_safe_corrections {
            selected.extend(safe_correction_ids(&plan));
        }
        let (intents, audit) = intents_for_selected_corrections(&plan, &selected);
        if !intents.is_empty() {
            font.apply_intents(&FontIntentSet { intents })
                .into_diagnostic()
                .wrap_err("failed to apply selected import corrections")?;
        }
        (plan, Some(audit))
    } else {
        (Vec::new(), None)
    };

    drop(
        ShiftStore::create_document(output, &font)
            .into_diagnostic()
            .wrap_err_with(|| format!("failed to write {}", output.display()))?,
    );

    Ok(ImportSummary {
        source: args.source.clone(),
        document: Some(output.clone()),
        glyphs: font.glyph_count(),
        masters: font.sources().len(),
        instances: font.named_instances().len(),
        import: losses
            .into_iter()
            .filter(|loss| loss.kind == ImportLossKind::Omitted)
            .map(|loss| loss.message)
            .collect(),
        inspection: compiled_inspection,
        planned_corrections,
        correction_audit,
    })
}

fn is_compiled_font_candidate(path: &Path) -> bool {
    if path.is_dir() {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    if matches!(
        ext.as_deref(),
        Some("ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2")
    ) {
        return true;
    }
    if matches!(ext.as_deref(), Some("glyphs" | "designspace" | "shift")) {
        return false;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    bytes.len() >= 4
        && matches!(
            &bytes[..4],
            [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"typ1" | b"ttcf" | b"wOFF" | b"wOF2"
        )
}
