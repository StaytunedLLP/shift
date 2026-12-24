//! Explicit, previewable auto-correction planning for imported compiled fonts.
//!
//! Corrections are never applied silently. Each planned correction classifies
//! its risk via [`CorrectionCategory`], explains its before/after effect, and
//! carries the exact [`FontIntent`] operations that execute inside a single
//! undoable [`shift_font::FontIntentSet`] transaction when explicitly selected.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use shift_font::check::{Check, Finding};
use shift_font::{
    DecomposeComponents, Font, FontIntent, Glyph, GlyphLayer, RemoveComponents, RemovePoints,
    ReverseContour, SetContourClosed, SetXAdvance, UpdateFontMetadata,
};

use super::inspect::{CompiledFontInspection, ComponentIssue, ComponentIssueKind};

/// Risk classification for a planned import correction.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CorrectionCategory {
    /// Non-destructive normalization that preserves outline geometry.
    SafeNormalization,
    /// Alters outline orientation, segmentation, or component structure.
    GeometryChanging,
    /// Removes degenerate or cyclic geometry, or clamps invalid metrics.
    PotentiallyDestructive,
    /// Informational item that requires human judgment and has no auto-fix.
    ManualReviewRequired,
}

/// One proposed correction with explicit before/after preview and executable intents.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCorrection {
    pub id: String,
    pub category: CorrectionCategory,
    pub title: String,
    pub description: String,
    pub glyph_name: Option<String>,
    pub before_summary: String,
    pub after_summary: String,
    pub applicable: bool,
    #[serde(skip)]
    pub intents: Vec<FontIntent>,
}

/// One record in the audit trail produced when applying (or declining) corrections.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionAuditEntry {
    pub id: String,
    pub category: CorrectionCategory,
    pub title: String,
    pub glyph_name: Option<String>,
    pub applied: bool,
    pub before_summary: String,
    pub after_summary: String,
    pub intent_count: usize,
}

/// Complete audit trail of selected and skipped corrections for one import.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionAuditTrail {
    pub entries: Vec<CorrectionAuditEntry>,
    pub applied_count: usize,
    pub skipped_count: usize,
}

/// Builds the explicit list of candidate corrections for an imported compiled
/// font without mutating `font`.
///
/// Combines Shift's native [`Font::check`] findings with component and metadata
/// checks from [`CompiledFontInspection`].
#[must_use]
pub fn plan_compiled_import_corrections(
    font: &Font,
    inspection: &CompiledFontInspection,
) -> Vec<ImportCorrection> {
    let mut corrections = Vec::new();
    let mut seen_ids = BTreeSet::new();

    plan_metadata_correction(font, &mut corrections, &mut seen_ids);

    if let Ok(findings) = font.check() {
        for finding in findings {
            plan_finding_correction(font, &finding, &mut corrections, &mut seen_ids);
        }
    }

    for issue in &inspection.components.issues {
        plan_component_issue_correction(font, issue, &mut corrections, &mut seen_ids);
    }

    plan_manual_table_notes(inspection, &mut corrections, &mut seen_ids);

    corrections
}

/// Resolves the [`FontIntent`] sequence and [`CorrectionAuditTrail`] for the
/// user-selected correction IDs.
///
/// Passing an empty slice declines every correction, returning zero intents
/// while still recording every available item as `applied: false` in the audit
/// trail.
#[must_use]
pub fn intents_for_selected_corrections(
    plan: &[ImportCorrection],
    selected_ids: &[String],
) -> (Vec<FontIntent>, CorrectionAuditTrail) {
    let selected: BTreeSet<&str> = selected_ids.iter().map(String::as_str).collect();
    let mut intents = Vec::new();
    let mut entries = Vec::with_capacity(plan.len());
    let mut applied_count = 0usize;
    let mut skipped_count = 0usize;

    for item in plan {
        let should_apply = item.applicable
            && item.category != CorrectionCategory::ManualReviewRequired
            && !item.intents.is_empty()
            && selected.contains(item.id.as_str());
        if should_apply {
            intents.extend(item.intents.iter().cloned());
            applied_count += 1;
        } else {
            skipped_count += 1;
        }
        entries.push(CorrectionAuditEntry {
            id: item.id.clone(),
            category: item.category,
            title: item.title.clone(),
            glyph_name: item.glyph_name.clone(),
            applied: should_apply,
            before_summary: item.before_summary.clone(),
            after_summary: item.after_summary.clone(),
            intent_count: if should_apply { item.intents.len() } else { 0 },
        });
    }

    (
        intents,
        CorrectionAuditTrail {
            entries,
            applied_count,
            skipped_count,
        },
    )
}

/// Returns IDs of all corrections categorized as [`CorrectionCategory::SafeNormalization`].
#[must_use]
pub fn safe_correction_ids(plan: &[ImportCorrection]) -> Vec<String> {
    plan.iter()
        .filter(|item| item.applicable && item.category == CorrectionCategory::SafeNormalization)
        .map(|item| item.id.clone())
        .collect()
}

fn push_unique(
    corrections: &mut Vec<ImportCorrection>,
    seen_ids: &mut BTreeSet<String>,
    item: ImportCorrection,
) {
    if seen_ids.insert(item.id.clone()) {
        corrections.push(item);
    }
}

fn plan_metadata_correction(
    font: &Font,
    corrections: &mut Vec<ImportCorrection>,
    seen_ids: &mut BTreeSet<String>,
) {
    let meta = font.metadata();
    let missing_family = meta
        .family_name
        .as_deref()
        .is_none_or(|name| name.trim().is_empty());
    let missing_style = meta
        .style_name
        .as_deref()
        .is_none_or(|name| name.trim().is_empty());
    if !missing_family && !missing_style {
        return;
    }

    let mut updated = meta.clone();
    let mut before_parts = Vec::new();
    let mut after_parts = Vec::new();
    if missing_family {
        updated.family_name = Some("Untitled".to_string());
        before_parts.push("family_name = <missing>");
        after_parts.push("family_name = \"Untitled\"");
    }
    if missing_style {
        updated.style_name = Some("Regular".to_string());
        before_parts.push("style_name = <missing>");
        after_parts.push("style_name = \"Regular\"");
    }

    push_unique(
        corrections,
        seen_ids,
        ImportCorrection {
            id: "meta-default-names".to_string(),
            category: CorrectionCategory::SafeNormalization,
            title: "Fill missing family/style metadata".to_string(),
            description: "The compiled `name` table omitted a family or style name. Setting explicit defaults keeps export and font-info forms valid.".to_string(),
            glyph_name: None,
            before_summary: before_parts.join(", "),
            after_summary: after_parts.join(", "),
            applicable: true,
            intents: vec![FontIntent::UpdateFontMetadata(UpdateFontMetadata {
                metadata: updated,
            })],
        },
    );
}

fn default_layer<'a>(font: &'a Font, glyph: &'a Glyph) -> Option<&'a GlyphLayer> {
    let source_id = font.default_source_id()?;
    glyph.layer_for_source(source_id)
}

fn plan_finding_correction(
    font: &Font,
    finding: &Finding,
    corrections: &mut Vec<ImportCorrection>,
    seen_ids: &mut BTreeSet<String>,
) {
    let Some(glyph_id) = finding.glyph else {
        return;
    };
    let Some(glyph) = font.glyph(glyph_id) else {
        return;
    };
    let Some(layer) = default_layer(font, glyph) else {
        return;
    };
    let glyph_name = glyph.name().to_string();

    match finding.check {
        Check::OpenContour => {
            if let Some(contour_index) = finding.contour
                && let Some(contour) = layer.contours_iter().nth(contour_index)
            {
                push_unique(
                    corrections,
                    seen_ids,
                    ImportCorrection {
                        id: format!("open-contour-{glyph_name}-{contour_index}"),
                        category: CorrectionCategory::SafeNormalization,
                        title: format!("Close open contour #{contour_index} in '{glyph_name}'"),
                        description: finding.message.clone(),
                        glyph_name: Some(glyph_name),
                        before_summary: format!(
                            "Contour #{contour_index} is open ({} points)",
                            contour.len()
                        ),
                        after_summary: format!(
                            "Contour #{contour_index} is closed ({} points)",
                            contour.len()
                        ),
                        applicable: true,
                        intents: vec![FontIntent::SetContourClosed(SetContourClosed {
                            layer_id: layer.id(),
                            contour_id: contour.id(),
                            closed: true,
                        })],
                    },
                );
            }
        }
        Check::ContourDirection => {
            if let Some(contour_index) = finding.contour
                && let Some(contour) = layer.contours_iter().nth(contour_index)
            {
                push_unique(
                    corrections,
                    seen_ids,
                    ImportCorrection {
                        id: format!("reverse-contour-{glyph_name}-{contour_index}"),
                        category: CorrectionCategory::GeometryChanging,
                        title: format!("Reverse contour #{contour_index} in '{glyph_name}'"),
                        description: finding.message.clone(),
                        glyph_name: Some(glyph_name),
                        before_summary: format!(
                            "Contour #{contour_index} winds in the same direction as its enclosing contour"
                        ),
                        after_summary: format!(
                            "Contour #{contour_index} winding is reversed to form a proper counter"
                        ),
                        applicable: true,
                        intents: vec![FontIntent::ReverseContour(ReverseContour {
                            layer_id: layer.id(),
                            contour_id: contour.id(),
                        })],
                    },
                );
            }
        }
        Check::DegenerateContour => {
            if let Some(contour_index) = finding.contour
                && let Some(contour) = layer.contours_iter().nth(contour_index)
            {
                let point_ids = contour.points().iter().map(shift_font::Point::id).collect();
                push_unique(
                    corrections,
                    seen_ids,
                    ImportCorrection {
                        id: format!("remove-degenerate-contour-{glyph_name}-{contour_index}"),
                        category: CorrectionCategory::PotentiallyDestructive,
                        title: format!(
                            "Remove degenerate contour #{contour_index} in '{glyph_name}'"
                        ),
                        description: finding.message.clone(),
                        glyph_name: Some(glyph_name),
                        before_summary: format!(
                            "Contour #{contour_index} has {} point(s) and draws no area",
                            contour.len()
                        ),
                        after_summary: format!("Contour #{contour_index} is removed"),
                        applicable: true,
                        intents: vec![FontIntent::RemovePoints(RemovePoints {
                            layer_id: layer.id(),
                            point_ids,
                        })],
                    },
                );
            }
        }
        Check::InvalidAdvance if layer.width() < 0.0 || !layer.width().is_finite() => {
            push_unique(
                corrections,
                seen_ids,
                ImportCorrection {
                    id: format!("clamp-advance-{glyph_name}"),
                    category: CorrectionCategory::PotentiallyDestructive,
                    title: format!("Normalize invalid advance width in '{glyph_name}'"),
                    description: finding.message.clone(),
                    glyph_name: Some(glyph_name),
                    before_summary: format!("Advance width = {}", layer.width()),
                    after_summary: "Advance width = 0".to_string(),
                    applicable: true,
                    intents: vec![FontIntent::SetXAdvance(SetXAdvance {
                        layer_id: layer.id(),
                        width: 0.0,
                    })],
                },
            );
        }
        _ => {}
    }
}

fn plan_component_issue_correction(
    font: &Font,
    issue: &ComponentIssue,
    corrections: &mut Vec<ImportCorrection>,
    seen_ids: &mut BTreeSet<String>,
) {
    let glyph = font.glyph_by_name(&issue.glyph_name);
    let layer = glyph.and_then(|g| default_layer(font, g));

    match issue.kind {
        ComponentIssueKind::CircularReference => {
            let component_id = layer
                .and_then(|l| l.components_iter().nth(issue.component_index))
                .map(shift_font::Component::id);
            if let (Some(layer), Some(component_id)) = (layer, component_id) {
                push_unique(
                    corrections,
                    seen_ids,
                    ImportCorrection {
                        id: format!(
                            "break-component-cycle-{}-{}",
                            issue.glyph_name, issue.component_index
                        ),
                        category: CorrectionCategory::PotentiallyDestructive,
                        title: format!(
                            "Remove cyclic component #{} in '{}'",
                            issue.component_index, issue.glyph_name
                        ),
                        description: issue.detail.clone(),
                        glyph_name: Some(issue.glyph_name.clone()),
                        before_summary: format!(
                            "Component #{} references '{}' forming a cycle",
                            issue.component_index,
                            issue.base_glyph_name.as_deref().unwrap_or("unknown")
                        ),
                        after_summary: format!(
                            "Component #{} is removed to restore an acyclic composite graph",
                            issue.component_index
                        ),
                        applicable: true,
                        intents: vec![FontIntent::RemoveComponents(RemoveComponents {
                            layer_id: layer.id(),
                            component_ids: vec![component_id],
                        })],
                    },
                );
            }
        }
        ComponentIssueKind::ApproximateTransform | ComponentIssueKind::SingularTransform => {
            let component_id = layer
                .and_then(|l| l.components_iter().nth(issue.component_index))
                .map(shift_font::Component::id);
            if let (Some(layer), Some(component_id)) = (layer, component_id) {
                push_unique(
                    corrections,
                    seen_ids,
                    ImportCorrection {
                        id: format!(
                            "decompose-component-{}-{}",
                            issue.glyph_name, issue.component_index
                        ),
                        category: CorrectionCategory::GeometryChanging,
                        title: format!(
                            "Decompose component #{} in '{}'",
                            issue.component_index, issue.glyph_name
                        ),
                        description: format!(
                            "{} Decomposing bakes the component into editable contours.",
                            issue.detail
                        ),
                        glyph_name: Some(issue.glyph_name.clone()),
                        before_summary: format!(
                            "Editable component reference #{} with non-exact or singular transform",
                            issue.component_index
                        ),
                        after_summary: "Decomposed into explicit contours on this layer"
                            .to_string(),
                        applicable: true,
                        intents: vec![FontIntent::DecomposeComponents(DecomposeComponents {
                            layer_id: layer.id(),
                            component_ids: vec![component_id],
                        })],
                    },
                );
            }
        }
        ComponentIssueKind::MissingReference => {
            push_unique(
                corrections,
                seen_ids,
                ImportCorrection {
                    id: format!(
                        "manual-missing-component-{}-{}",
                        issue.glyph_name, issue.component_index
                    ),
                    category: CorrectionCategory::ManualReviewRequired,
                    title: format!(
                        "Missing component target GID {} in '{}'",
                        issue.base_glyph_index, issue.glyph_name
                    ),
                    description: issue.detail.clone(),
                    glyph_name: Some(issue.glyph_name.clone()),
                    before_summary: format!(
                        "Source composite referenced out-of-range GID {}",
                        issue.base_glyph_index
                    ),
                    after_summary:
                        "Requires manual review; invalid reference was omitted during import"
                            .to_string(),
                    applicable: false,
                    intents: Vec::new(),
                },
            );
        }
        ComponentIssueKind::PointMatchedAnchor => {
            // Point-matched anchors are resolved accurately into offsets during
            // import; expose an informational manual-review note so designers
            // know anchor-point linkage became a static translation.
            push_unique(
                corrections,
                seen_ids,
                ImportCorrection {
                    id: format!(
                        "manual-point-anchor-{}-{}",
                        issue.glyph_name, issue.component_index
                    ),
                    category: CorrectionCategory::ManualReviewRequired,
                    title: format!(
                        "Point-matched component #{} in '{}'",
                        issue.component_index, issue.glyph_name
                    ),
                    description: issue.detail.clone(),
                    glyph_name: Some(issue.glyph_name.clone()),
                    before_summary: "TrueType point-matched component anchor".to_string(),
                    after_summary:
                        "Imported as resolved (x, y) translation; inspect alignment after editing base outlines"
                            .to_string(),
                    applicable: false,
                    intents: Vec::new(),
                },
            );
        }
    }
}

fn plan_manual_table_notes(
    inspection: &CompiledFontInspection,
    corrections: &mut Vec<ImportCorrection>,
    seen_ids: &mut BTreeSet<String>,
) {
    if !inspection.tables.layout_tables.is_empty() {
        let tables = inspection.tables.layout_tables.join(", ");
        push_unique(
            corrections,
            seen_ids,
            ImportCorrection {
                id: "manual-opentype-layout".to_string(),
                category: CorrectionCategory::ManualReviewRequired,
                title: "OpenType layout tables are not imported as editable FEA".to_string(),
                description: format!(
                    "Detected compiled layout tables ({tables}). Compiled GPOS/GSUB/GDEF rules are not decompiled into editable feature code."
                ),
                glyph_name: None,
                before_summary: format!("Source contains compiled {tables}"),
                after_summary: "Imported project has no decompiled OpenType layout features"
                    .to_string(),
                applicable: false,
                intents: Vec::new(),
            },
        );
    }

    if !inspection.tables.hinting_tables.is_empty() || inspection.tables.hinted_glyph_count > 0 {
        let tables = if inspection.tables.hinting_tables.is_empty() {
            "per-glyph TrueType instructions".to_string()
        } else {
            inspection.tables.hinting_tables.join(", ")
        };
        push_unique(
            corrections,
            seen_ids,
            ImportCorrection {
                id: "manual-hinting".to_string(),
                category: CorrectionCategory::ManualReviewRequired,
                title: "Hinting instructions are not imported".to_string(),
                description: format!(
                    "Detected hinting data ({tables}; {} hinted glyph(s)). Hinting is omitted during editable outline import.",
                    inspection.tables.hinted_glyph_count
                ),
                glyph_name: None,
                before_summary: format!("Source contains hinting ({tables})"),
                after_summary: "Outlines are imported unhinted".to_string(),
                applicable: false,
                intents: Vec::new(),
            },
        );
    }
}
