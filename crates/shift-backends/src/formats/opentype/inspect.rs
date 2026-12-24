//! Content-based detection, capability inspection, compatibility reporting,
//! and pre-import diagnostics for compiled OpenType/TrueType fonts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use skrifa::MetadataProvider;
use skrifa::prelude::{LocationRef, Size};
use skrifa::raw::tables::glyf::{Anchor as GlyfAnchor, CompositeGlyphFlags, Glyph as GlyfGlyph};
use skrifa::raw::types::{GlyphId, Tag};
use skrifa::raw::{FontRef, ReadError, TableProvider};
use skrifa::string::StringId;

use shift_font::DecomposedTransform;

use super::localized_string;
use super::variable::component_transform;

/// Maximum matrix-element deviation tolerated before a decomposed component
/// transform is flagged as an approximation.
pub const COMPONENT_TRANSFORM_TOLERANCE: f64 = 1e-3;

/// Detected compiled font format, determined from file contents rather than
/// file extension.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompiledFontFormat {
    /// Static TrueType (`glyf`/`loca`, no `fvar`).
    StaticTtf,
    /// Static OpenType with CFF outlines (`CFF `, no `fvar`).
    StaticOtf,
    /// Variable TrueType (`glyf` + `fvar`).
    VariableTtf,
    /// Variable OpenType with CFF2 outlines (`CFF2` + `fvar`).
    VariableCff2,
    /// TrueType/OpenType font collection (`ttcf`).
    FontCollection,
    /// WOFF 1.0 web font container (`wOFF`).
    Woff1,
    /// WOFF 2.0 web font container (`wOF2`).
    Woff2,
    /// Recognized container or outline format not supported for editable import.
    Unsupported,
    /// Truncated, corrupt, or non-font file.
    Malformed,
}

impl CompiledFontFormat {
    /// Human-readable format label for UI and CLI reports.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::StaticTtf => "Static TrueType (TTF)",
            Self::StaticOtf => "Static OpenType (CFF/OTF)",
            Self::VariableTtf => "Variable TrueType (TTF)",
            Self::VariableCff2 => "Variable OpenType (CFF2)",
            Self::FontCollection => "OpenType Font Collection (TTC/OTC)",
            Self::Woff1 => "WOFF 1.0",
            Self::Woff2 => "WOFF 2.0",
            Self::Unsupported => "Unsupported font format",
            Self::Malformed => "Malformed or unreadable font",
        }
    }

    /// Whether this format is a static binary eligible for editable import.
    #[must_use]
    pub fn is_editable_static(self) -> bool {
        matches!(self, Self::StaticTtf | Self::StaticOtf)
    }

    /// Whether this format is a variable compiled font.
    #[must_use]
    pub fn is_variable(self) -> bool {
        matches!(self, Self::VariableTtf | Self::VariableCff2)
    }
}

/// Primary outline representation detected inside a compiled font.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutlineFlavor {
    TrueTypeQuadratic,
    TrueTypeCubic,
    CffCubic,
    Cff2Cubic,
    None,
}

/// Detected variation axis metadata from `fvar`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedAxis {
    pub tag: String,
    pub name: String,
    pub min_value: f64,
    pub default_value: f64,
    pub max_value: f64,
    pub hidden: bool,
}

/// Detected named instance metadata from `fvar`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedInstance {
    pub name: String,
    pub postscript_name: Option<String>,
    pub coordinates: BTreeMap<String, f64>,
}

/// Font identity metadata extracted from compiled tables (`name`, `head`, `maxp`, `OS/2`, `cmap`, `fvar`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledFontIdentity {
    pub family_name: Option<String>,
    pub style_name: Option<String>,
    pub full_name: Option<String>,
    pub postscript_name: Option<String>,
    pub version_string: Option<String>,
    pub version_major: Option<i32>,
    pub version_minor: Option<i32>,
    pub units_per_em: Option<u16>,
    pub glyph_count: usize,
    pub unicode_count: usize,
    pub weight_class: Option<u16>,
    pub width_class: Option<u16>,
    pub is_variable: bool,
    pub axes: Vec<DetectedAxis>,
    pub instances: Vec<DetectedInstance>,
    pub collection_face_count: Option<u32>,
    pub copyright: Option<String>,
    pub trademark: Option<String>,
    pub designer: Option<String>,
    pub designer_url: Option<String>,
    pub manufacturer: Option<String>,
    pub manufacturer_url: Option<String>,
    pub license: Option<String>,
    pub license_url: Option<String>,
    pub description: Option<String>,
}

/// Summary of SFNT tables and features detected inside the compiled font.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableInventory {
    pub all_tags: Vec<String>,
    pub outline_flavor: Option<OutlineFlavor>,
    pub layout_tables: Vec<String>,
    pub hinting_tables: Vec<String>,
    pub hinted_glyph_count: usize,
    pub color_tables: Vec<String>,
    pub variation_tables: Vec<String>,
    pub avar_version: Option<String>,
    pub kerning_sources: Vec<String>,
    pub legacy_kern_pair_count: usize,
    pub has_vertical_metrics: bool,
    pub unknown_tables: Vec<String>,
}

/// A specific problematic component reference found during inspection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentIssue {
    pub glyph_index: u32,
    pub glyph_name: String,
    pub component_index: usize,
    pub base_glyph_index: u32,
    pub base_glyph_name: Option<String>,
    pub kind: ComponentIssueKind,
    pub detail: String,
}

/// Classification of a component issue discovered in `glyf`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComponentIssueKind {
    MissingReference,
    CircularReference,
    PointMatchedAnchor,
    ApproximateTransform,
    SingularTransform,
}

/// Summary of composite glyphs and component references detected directly from `glyf`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentSummary {
    pub composite_glyph_count: usize,
    pub total_component_refs: usize,
    pub nested_composite_count: usize,
    pub repeated_component_glyph_count: usize,
    pub transformed_component_count: usize,
    pub point_matched_component_count: usize,
    pub approximate_transform_count: usize,
    pub singular_transform_count: usize,
    pub invalid_ref_count: usize,
    pub circular_ref_count: usize,
    pub issues: Vec<ComponentIssue>,
}

/// Four-tier pre-import compatibility classification.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompatibilityStatus {
    EditableAndSupported,
    PreservedWithLimitations,
    NotSupported,
    RequiresFurtherAnalysis,
}

/// One feature/table entry in the pre-import compatibility report.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatibilityItem {
    pub feature: String,
    pub status: CompatibilityStatus,
    pub summary: String,
    pub tables: Vec<String>,
}

/// Severity of a pre-import diagnostic.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

/// Domain category for a pre-import diagnostic.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticCategory {
    Integrity,
    GlyphStructure,
    Component,
    Metrics,
    VariableFont,
    KerningAndLayout,
    HintingAndColor,
    Metadata,
}

/// Typed pre-import diagnostic message.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledImportDiagnostic {
    pub code: String,
    pub severity: DiagnosticSeverity,
    pub category: DiagnosticCategory,
    pub glyph_name: Option<String>,
    pub message: String,
}

/// Complete content-based inspection and compatibility report for a compiled font.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledFontInspection {
    pub format: CompiledFontFormat,
    pub can_import_editable: bool,
    pub blocking_reason: Option<String>,
    pub identity: CompiledFontIdentity,
    pub tables: TableInventory,
    pub components: ComponentSummary,
    pub compatibility: Vec<CompatibilityItem>,
    pub diagnostics: Vec<CompiledImportDiagnostic>,
    pub duplicate_glyph_names: Vec<String>,
}

/// Inspects a compiled font file from disk using its binary contents (never
/// trusting only the file extension).
///
/// # Errors
///
/// Returns an [`std::io::Error`] if the file cannot be read from disk.
/// Malformed or unsupported font bytes return `Ok(CompiledFontInspection)`
/// with `can_import_editable == false` and explanatory diagnostics.
pub fn inspect_compiled_font(path: &Path) -> std::io::Result<CompiledFontInspection> {
    let bytes = std::fs::read(path)?;
    Ok(inspect_compiled_font_bytes(&bytes, path))
}

/// Inspects compiled font bytes directly using magic bytes and SFNT table
/// contents. Never panics on truncated, malformed, or non-font inputs.
#[must_use]
pub fn inspect_compiled_font_bytes(bytes: &[u8], path_label: &Path) -> CompiledFontInspection {
    if bytes.len() < 4 {
        return malformed_inspection(
            "File is too short to be a valid OpenType/TrueType font (fewer than 4 bytes).",
        );
    }

    match &bytes[0..4] {
        b"ttcf" => return inspect_font_collection(bytes),
        b"wOFF" => return container_inspection(CompiledFontFormat::Woff1, "WOFF 1.0"),
        b"wOF2" => return container_inspection(CompiledFontFormat::Woff2, "WOFF 2.0"),
        [0x00, 0x01, 0x00, 0x00] | b"true" | b"OTTO" => {}
        _ => {
            return malformed_inspection(&format!(
                "Unrecognized font signature ({:02X} {:02X} {:02X} {:02X}) in '{}'.",
                bytes[0],
                bytes[1],
                bytes[2],
                bytes[3],
                path_label.display()
            ));
        }
    }

    let font = match FontRef::new(bytes) {
        Ok(font) => font,
        Err(error) => {
            return malformed_inspection(&format!("Failed to parse SFNT font structure: {error}"));
        }
    };

    if let Err(error) = font.head() {
        return malformed_inspection(&format!(
            "Truncated or malformed SFNT font (cannot read 'head' table): {error}"
        ));
    }
    if let Err(error) = font.maxp() {
        return malformed_inspection(&format!(
            "Truncated or malformed SFNT font (cannot read 'maxp' table): {error}"
        ));
    }

    inspect_sfnt_font(&font)
}

fn malformed_inspection(reason: &str) -> CompiledFontInspection {
    CompiledFontInspection {
        format: CompiledFontFormat::Malformed,
        can_import_editable: false,
        blocking_reason: Some(reason.to_string()),
        identity: CompiledFontIdentity::default(),
        tables: TableInventory::default(),
        components: ComponentSummary::default(),
        compatibility: vec![CompatibilityItem {
            feature: "File integrity".to_string(),
            status: CompatibilityStatus::NotSupported,
            summary: reason.to_string(),
            tables: Vec::new(),
        }],
        diagnostics: vec![CompiledImportDiagnostic {
            code: "CF001".to_string(),
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Integrity,
            glyph_name: None,
            message: reason.to_string(),
        }],
        duplicate_glyph_names: Vec::new(),
    }
}

fn inspect_font_collection(bytes: &[u8]) -> CompiledFontInspection {
    let face_count = if bytes.len() >= 12 {
        Some(u32::from_be_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11],
        ]))
    } else {
        None
    };
    let summary = match face_count {
        Some(count) => format!(
            "Font collection (TTC/OTC) containing {count} font face{}; editable import of individual collection faces is not supported yet.",
            if count == 1 { "" } else { "s" }
        ),
        None => "Truncated font collection (TTC/OTC) header.".to_string(),
    };
    let format = if face_count.is_some() {
        CompiledFontFormat::FontCollection
    } else {
        CompiledFontFormat::Malformed
    };
    let identity = CompiledFontIdentity {
        collection_face_count: face_count,
        ..Default::default()
    };
    CompiledFontInspection {
        format,
        can_import_editable: false,
        blocking_reason: Some(summary.clone()),
        identity,
        tables: TableInventory::default(),
        components: ComponentSummary::default(),
        compatibility: vec![CompatibilityItem {
            feature: "Font collection container".to_string(),
            status: CompatibilityStatus::NotSupported,
            summary: summary.clone(),
            tables: vec!["ttcf".to_string()],
        }],
        diagnostics: vec![CompiledImportDiagnostic {
            code: "CF002".to_string(),
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Integrity,
            glyph_name: None,
            message: summary,
        }],
        duplicate_glyph_names: Vec::new(),
    }
}

fn container_inspection(format: CompiledFontFormat, name: &str) -> CompiledFontInspection {
    let reason = format!(
        "{name} web font containers are not supported for direct editable import. Decompress to static TTF or OTF first."
    );
    CompiledFontInspection {
        format,
        can_import_editable: false,
        blocking_reason: Some(reason.clone()),
        identity: CompiledFontIdentity::default(),
        tables: TableInventory::default(),
        components: ComponentSummary::default(),
        compatibility: vec![CompatibilityItem {
            feature: format!("{name} container"),
            status: CompatibilityStatus::NotSupported,
            summary: reason.clone(),
            tables: Vec::new(),
        }],
        diagnostics: vec![CompiledImportDiagnostic {
            code: "CF003".to_string(),
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Integrity,
            glyph_name: None,
            message: reason,
        }],
        duplicate_glyph_names: Vec::new(),
    }
}

fn inspect_sfnt_font(font: &FontRef<'_>) -> CompiledFontInspection {
    let mut diagnostics = Vec::new();
    let table_tags = collect_table_tags(font);
    let has_tag = |tag: &str| table_tags.iter().any(|candidate| candidate == tag);

    let has_fvar = has_tag("fvar");
    let has_glyf = has_tag("glyf");
    let has_cff = has_tag("CFF ");
    let has_cff2 = has_tag("CFF2");

    let outline_flavor = Some(detect_outline_flavor(font, has_glyf, has_cff, has_cff2));
    let format = classify_sfnt_format(has_fvar, outline_flavor);

    let (identity, glyph_names, duplicate_glyph_names) =
        extract_identity(font, format, &mut diagnostics);
    let tables = build_table_inventory(font, table_tags, outline_flavor, &mut diagnostics);
    let components = if has_glyf {
        inspect_glyf_components(font, &glyph_names, &mut diagnostics)
    } else {
        ComponentSummary::default()
    };

    check_integrity_and_metrics(font, &identity, &tables, &mut diagnostics);
    if !duplicate_glyph_names.is_empty() {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF101".to_string(),
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::GlyphStructure,
            glyph_name: None,
            message: format!(
                "{} duplicate glyph name{} will be disambiguated deterministically on import: {}.",
                duplicate_glyph_names.len(),
                if duplicate_glyph_names.len() == 1 {
                    ""
                } else {
                    "s"
                },
                duplicate_glyph_names
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }

    let compatibility = build_compatibility_report(
        format,
        &identity,
        &tables,
        &components,
        &duplicate_glyph_names,
    );

    let blocking_reason = compute_blocking_reason(format, &tables, &diagnostics);
    let can_import_editable = blocking_reason.is_none();

    CompiledFontInspection {
        format,
        can_import_editable,
        blocking_reason,
        identity,
        tables,
        components,
        compatibility,
        diagnostics,
        duplicate_glyph_names,
    }
}

fn collect_table_tags(font: &FontRef<'_>) -> Vec<String> {
    let mut tags: Vec<String> = font
        .table_directory
        .table_records()
        .iter()
        .map(|record| record.tag.get().to_string())
        .collect();
    tags.sort();
    tags.dedup();
    tags
}

fn detect_outline_flavor(
    font: &FontRef<'_>,
    has_glyf: bool,
    has_cff: bool,
    has_cff2: bool,
) -> OutlineFlavor {
    if has_cff2 {
        return OutlineFlavor::Cff2Cubic;
    }
    if has_cff {
        return OutlineFlavor::CffCubic;
    }
    if has_glyf {
        if has_cubic_glyf_contours(font) {
            return OutlineFlavor::TrueTypeCubic;
        }
        return OutlineFlavor::TrueTypeQuadratic;
    }
    OutlineFlavor::None
}

fn has_cubic_glyf_contours(font: &FontRef<'_>) -> bool {
    let (Ok(loca), Ok(glyf), Ok(maxp)) = (font.loca(None), font.glyf(), font.maxp()) else {
        return false;
    };
    for gid in 0..maxp.num_glyphs() {
        let Ok(Some(GlyfGlyph::Simple(simple))) = loca.get_glyf(GlyphId::from(gid), &glyf) else {
            continue;
        };
        let count = simple.num_points();
        let mut points = vec![skrifa::raw::types::Point::<i32>::default(); count];
        let mut flags = vec![skrifa::raw::tables::glyf::PointFlags::default(); count];
        if simple.read_points_fast(&mut points, &mut flags).is_ok()
            && flags.iter().any(|flag| flag.is_off_curve_cubic())
        {
            return true;
        }
    }
    false
}

fn classify_sfnt_format(
    has_fvar: bool,
    outline_flavor: Option<OutlineFlavor>,
) -> CompiledFontFormat {
    match (has_fvar, outline_flavor) {
        (_, Some(OutlineFlavor::Cff2Cubic)) => CompiledFontFormat::VariableCff2,
        (true, Some(OutlineFlavor::TrueTypeQuadratic | OutlineFlavor::TrueTypeCubic)) => {
            CompiledFontFormat::VariableTtf
        }
        (false, Some(OutlineFlavor::TrueTypeQuadratic | OutlineFlavor::TrueTypeCubic)) => {
            CompiledFontFormat::StaticTtf
        }
        (false, Some(OutlineFlavor::CffCubic)) => CompiledFontFormat::StaticOtf,
        _ => CompiledFontFormat::Unsupported,
    }
}

fn extract_identity(
    font: &FontRef<'_>,
    format: CompiledFontFormat,
    diagnostics: &mut Vec<CompiledImportDiagnostic>,
) -> (CompiledFontIdentity, Vec<String>, Vec<String>) {
    let glyph_count = font.maxp().map_or(0, |maxp| usize::from(maxp.num_glyphs()));
    let names = font.glyph_names();
    let mut glyph_names = Vec::with_capacity(glyph_count);
    let mut seen_names = BTreeSet::new();
    let mut duplicate_names = Vec::new();
    for index in 0..glyph_count {
        let raw_name = u32::try_from(index)
            .ok()
            .and_then(|gid| names.get(GlyphId::new(gid)))
            .map(|name| name.to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("gid{index}"));
        if !seen_names.insert(raw_name.clone()) && !duplicate_names.contains(&raw_name) {
            duplicate_names.push(raw_name.clone());
        }
        glyph_names.push(raw_name);
    }

    let unicode_count = font
        .charmap()
        .mappings()
        .map(|(cp, _)| cp)
        .collect::<BTreeSet<_>>()
        .len();

    let (units_per_em, version_major, version_minor) = match font.head() {
        Ok(head) => {
            let rev = head.font_revision().to_f32();
            #[allow(clippy::cast_possible_truncation)]
            let major = rev.trunc() as i32;
            #[allow(clippy::cast_possible_truncation)]
            let minor = ((rev.fract().abs()) * 1000.0).round() as i32;
            (Some(head.units_per_em()), Some(major), Some(minor))
        }
        Err(error) => {
            diagnostics.push(CompiledImportDiagnostic {
                code: "CF010".to_string(),
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Integrity,
                glyph_name: None,
                message: format!("Missing or unreadable 'head' table: {error}"),
            });
            (None, None, None)
        }
    };

    let (weight_class, width_class) = match font.os2() {
        Ok(os2) => (Some(os2.us_weight_class()), Some(os2.us_width_class())),
        Err(_) => (None, None),
    };

    let axes: Vec<DetectedAxis> = font
        .axes()
        .iter()
        .map(|axis| DetectedAxis {
            tag: axis.tag().to_string(),
            name: localized_string(font, axis.name_id()).unwrap_or_else(|| axis.tag().to_string()),
            min_value: f64::from(axis.min_value()),
            default_value: f64::from(axis.default_value()),
            max_value: f64::from(axis.max_value()),
            hidden: axis.is_hidden(),
        })
        .collect();

    let instances: Vec<DetectedInstance> = font
        .named_instances()
        .iter()
        .enumerate()
        .map(|(idx, instance)| {
            let coordinates = axes
                .iter()
                .zip(instance.user_coords())
                .map(|(axis, coord)| (axis.tag.clone(), f64::from(coord)))
                .collect();
            DetectedInstance {
                name: localized_string(font, instance.subfamily_name_id())
                    .unwrap_or_else(|| format!("Instance {}", idx + 1)),
                postscript_name: instance
                    .postscript_name_id()
                    .and_then(|id| localized_string(font, id)),
                coordinates,
            }
        })
        .collect();

    let family_name = localized_string(font, StringId::TYPOGRAPHIC_FAMILY_NAME)
        .or_else(|| localized_string(font, StringId::FAMILY_NAME));
    let style_name = localized_string(font, StringId::TYPOGRAPHIC_SUBFAMILY_NAME)
        .or_else(|| localized_string(font, StringId::SUBFAMILY_NAME));

    let identity = CompiledFontIdentity {
        family_name,
        style_name,
        full_name: localized_string(font, StringId::FULL_NAME),
        postscript_name: localized_string(font, StringId::POSTSCRIPT_NAME),
        version_string: localized_string(font, StringId::VERSION_STRING),
        version_major,
        version_minor,
        units_per_em,
        glyph_count,
        unicode_count,
        weight_class,
        width_class,
        is_variable: format.is_variable() || !axes.is_empty(),
        axes,
        instances,
        collection_face_count: None,
        copyright: localized_string(font, StringId::COPYRIGHT_NOTICE),
        trademark: localized_string(font, StringId::TRADEMARK),
        designer: localized_string(font, StringId::DESIGNER),
        designer_url: localized_string(font, StringId::DESIGNER_URL),
        manufacturer: localized_string(font, StringId::MANUFACTURER),
        manufacturer_url: localized_string(font, StringId::VENDOR_URL),
        license: localized_string(font, StringId::LICENSE_DESCRIPTION),
        license_url: localized_string(font, StringId::LICENSE_URL),
        description: localized_string(font, StringId::DESCRIPTION),
    };

    (identity, glyph_names, duplicate_names)
}

fn build_table_inventory(
    font: &FontRef<'_>,
    all_tags: Vec<String>,
    outline_flavor: Option<OutlineFlavor>,
    diagnostics: &mut Vec<CompiledImportDiagnostic>,
) -> TableInventory {
    const LAYOUT_TAGS: [&str; 7] = ["GSUB", "GPOS", "GDEF", "BASE", "JSTF", "MATH", "STAT"];
    const HINTING_TAGS: [&str; 7] = ["fpgm", "prep", "cvt ", "gasp", "hdmx", "LTSH", "VDMX"];
    const COLOR_TAGS: [&str; 6] = ["COLR", "CPAL", "CBDT", "CBLC", "sbix", "SVG "];
    const VARIATION_TAGS: [&str; 7] = ["fvar", "gvar", "avar", "HVAR", "VVAR", "MVAR", "VARC"];
    const CORE_KNOWN_TAGS: [&str; 17] = [
        "head", "hhea", "hmtx", "maxp", "name", "OS/2", "post", "cmap", "loca", "glyf", "CFF ",
        "CFF2", "vhea", "vmtx", "VORG", "kern", "DSIG",
    ];

    let pick = |candidates: &[&str]| -> Vec<String> {
        all_tags
            .iter()
            .filter(|tag| candidates.contains(&tag.as_str()))
            .cloned()
            .collect()
    };

    let layout_tables = pick(&LAYOUT_TAGS);
    let hinting_tables = pick(&HINTING_TAGS);
    let color_tables = pick(&COLOR_TAGS);
    let variation_tables = pick(&VARIATION_TAGS);
    let has_vertical_metrics = all_tags.iter().any(|t| t == "vmtx" || t == "vhea");

    let unknown_tables: Vec<String> = all_tags
        .iter()
        .filter(|tag| {
            let s = tag.as_str();
            !CORE_KNOWN_TAGS.contains(&s)
                && !LAYOUT_TAGS.contains(&s)
                && !HINTING_TAGS.contains(&s)
                && !COLOR_TAGS.contains(&s)
                && !VARIATION_TAGS.contains(&s)
        })
        .cloned()
        .collect();

    let hinted_glyph_count = count_hinted_glyf_glyphs(font);
    let avar_version = match font.avar() {
        Ok(avar) => Some(format!("{}.{}", avar.version().major, avar.version().minor)),
        Err(ReadError::TableIsMissing(_)) => None,
        Err(error) => {
            diagnostics.push(CompiledImportDiagnostic {
                code: "CF011".to_string(),
                severity: DiagnosticSeverity::Warning,
                category: DiagnosticCategory::VariableFont,
                glyph_name: None,
                message: format!("Unreadable 'avar' table: {error}"),
            });
            None
        }
    };

    let mut kerning_sources = Vec::new();
    let legacy_kern_pair_count = count_legacy_kern_pairs(font);
    if all_tags.iter().any(|t| t == "kern") {
        kerning_sources.push("kern".to_string());
    }
    if has_gpos_kern_feature(font) {
        kerning_sources.push("GPOS".to_string());
    }

    TableInventory {
        all_tags,
        outline_flavor,
        layout_tables,
        hinting_tables,
        hinted_glyph_count,
        color_tables,
        variation_tables,
        avar_version,
        kerning_sources,
        legacy_kern_pair_count,
        has_vertical_metrics,
        unknown_tables,
    }
}

fn count_hinted_glyf_glyphs(font: &FontRef<'_>) -> usize {
    let (Ok(loca), Ok(glyf), Ok(maxp)) = (font.loca(None), font.glyf(), font.maxp()) else {
        return 0;
    };
    let mut hinted = 0;
    for gid in 0..maxp.num_glyphs() {
        let Ok(Some(glyph)) = loca.get_glyf(GlyphId::from(gid), &glyf) else {
            continue;
        };
        let has_instructions = match glyph {
            GlyfGlyph::Simple(simple) => !simple.instructions().is_empty(),
            GlyfGlyph::Composite(composite) => {
                composite.instructions().is_some_and(|ins| !ins.is_empty())
            }
        };
        if has_instructions {
            hinted += 1;
        }
    }
    hinted
}

fn count_legacy_kern_pairs(font: &FontRef<'_>) -> usize {
    let Some(kern_data) = font.table_data(Tag::new(b"kern")) else {
        return 0;
    };
    parse_legacy_kern_format0_pairs(kern_data.as_bytes()).len()
}

/// Parses horizontal format-0 kerning pairs from a legacy TrueType `kern` table.
/// Returns `(left_gid, right_gid, value)` triples.
pub(crate) fn parse_legacy_kern_format0_pairs(data: &[u8]) -> Vec<(u16, u16, i16)> {
    if data.len() < 4 {
        return Vec::new();
    }
    let version = u16::from_be_bytes([data[0], data[1]]);
    let (mut offset, subtable_count, is_apple_v1) = if version == 0 {
        let count = usize::from(u16::from_be_bytes([data[2], data[3]]));
        (4usize, count, false)
    } else if version == 1 && data.len() >= 8 {
        let count = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
        (8usize, count, true)
    } else {
        return Vec::new();
    };

    let mut pairs = Vec::new();
    for _ in 0..subtable_count {
        let (sub_len, format, is_horizontal_non_cross, body_start) = if is_apple_v1 {
            if offset + 8 > data.len() {
                break;
            }
            let len = u32::from_be_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ]) as usize;
            let coverage = u16::from_be_bytes([data[offset + 4], data[offset + 5]]);
            let fmt = (coverage & 0x00FF) as u8;
            let horizontal = (coverage & 0x8000) == 0 && (coverage & 0x4000) == 0;
            (len, fmt, horizontal, offset + 8)
        } else {
            if offset + 6 > data.len() {
                break;
            }
            let len = usize::from(u16::from_be_bytes([data[offset + 2], data[offset + 3]]));
            let coverage = u16::from_be_bytes([data[offset + 4], data[offset + 5]]);
            let fmt = (coverage >> 8) as u8;
            let horizontal = (coverage & 0x0001) != 0 && (coverage & 0x0004) == 0;
            (len, fmt, horizontal, offset + 6)
        };

        if sub_len == 0 || offset + sub_len > data.len() {
            break;
        }
        if format == 0 && is_horizontal_non_cross && body_start + 8 <= offset + sub_len {
            let n_pairs = usize::from(u16::from_be_bytes([data[body_start], data[body_start + 1]]));
            let mut cursor = body_start + 8;
            for _ in 0..n_pairs {
                if cursor + 6 > offset + sub_len {
                    break;
                }
                let left = u16::from_be_bytes([data[cursor], data[cursor + 1]]);
                let right = u16::from_be_bytes([data[cursor + 2], data[cursor + 3]]);
                let value = i16::from_be_bytes([data[cursor + 4], data[cursor + 5]]);
                if value != 0 {
                    pairs.push((left, right, value));
                }
                cursor += 6;
            }
        }
        offset += sub_len;
    }
    pairs
}

fn has_gpos_kern_feature(font: &FontRef<'_>) -> bool {
    let Ok(gpos) = font.gpos() else {
        return false;
    };
    let Ok(feature_list) = gpos.feature_list() else {
        return false;
    };
    feature_list
        .feature_records()
        .iter()
        .any(|record| record.feature_tag() == Tag::new(b"kern"))
}

fn inspect_glyf_components(
    font: &FontRef<'_>,
    glyph_names: &[String],
    diagnostics: &mut Vec<CompiledImportDiagnostic>,
) -> ComponentSummary {
    let (Ok(loca), Ok(glyf)) = (font.loca(None), font.glyf()) else {
        return ComponentSummary::default();
    };
    let glyph_count = glyph_names.len();
    let mut summary = ComponentSummary::default();
    let mut adjacency: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut composite_gids = BTreeSet::new();

    for gid_usize in 0..glyph_count {
        let Ok(gid_u32) = u32::try_from(gid_usize) else {
            continue;
        };
        let Ok(Some(GlyfGlyph::Composite(composite))) = loca.get_glyf(GlyphId::new(gid_u32), &glyf)
        else {
            continue;
        };
        summary.composite_glyph_count += 1;
        composite_gids.insert(gid_u32);
        let glyph_name = glyph_names[gid_usize].clone();
        let mut seen_bases = BTreeSet::new();
        let mut has_repeated = false;

        for (comp_idx, component) in composite.components().enumerate() {
            summary.total_component_refs += 1;
            let base_gid = component.glyph.to_u32();
            adjacency.entry(gid_u32).or_default().push(base_gid);

            if !seen_bases.insert(base_gid) {
                has_repeated = true;
            }

            let base_name = glyph_names.get(base_gid as usize).cloned();
            if base_name.is_none() {
                summary.invalid_ref_count += 1;
                let detail = format!(
                    "Component {} in '{}' references out-of-range glyph ID {base_gid} (glyph count is {glyph_count}).",
                    comp_idx + 1,
                    glyph_name
                );
                summary.issues.push(ComponentIssue {
                    glyph_index: gid_u32,
                    glyph_name: glyph_name.clone(),
                    component_index: comp_idx,
                    base_glyph_index: base_gid,
                    base_glyph_name: None,
                    kind: ComponentIssueKind::MissingReference,
                    detail: detail.clone(),
                });
                diagnostics.push(CompiledImportDiagnostic {
                    code: "CF201".to_string(),
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Component,
                    glyph_name: Some(glyph_name.clone()),
                    message: detail,
                });
                continue;
            }

            if matches!(component.anchor, GlyfAnchor::Point { .. }) {
                summary.point_matched_component_count += 1;
                summary.issues.push(ComponentIssue {
                    glyph_index: gid_u32,
                    glyph_name: glyph_name.clone(),
                    component_index: comp_idx,
                    base_glyph_index: base_gid,
                    base_glyph_name: base_name.clone(),
                    kind: ComponentIssueKind::PointMatchedAnchor,
                    detail: format!(
                        "Component {} ('{}') in '{}' uses TrueType point-matching anchor; offset will be resolved statically on import.",
                        comp_idx + 1,
                        base_name.as_deref().unwrap_or("?"),
                        glyph_name
                    ),
                });
            }

            let matrix = component_transform(&component);
            if !matrix.is_identity() {
                summary.transformed_component_count += 1;
                let det = matrix.xx * matrix.yy - matrix.xy * matrix.yx;
                if det.abs() <= 1e-6 {
                    summary.singular_transform_count += 1;
                    let detail = format!(
                        "Component {} ('{}') in '{}' has a singular (collapsed) 2x2 transform matrix.",
                        comp_idx + 1,
                        base_name.as_deref().unwrap_or("?"),
                        glyph_name
                    );
                    summary.issues.push(ComponentIssue {
                        glyph_index: gid_u32,
                        glyph_name: glyph_name.clone(),
                        component_index: comp_idx,
                        base_glyph_index: base_gid,
                        base_glyph_name: base_name.clone(),
                        kind: ComponentIssueKind::SingularTransform,
                        detail: detail.clone(),
                    });
                    diagnostics.push(CompiledImportDiagnostic {
                        code: "CF203".to_string(),
                        severity: DiagnosticSeverity::Warning,
                        category: DiagnosticCategory::Component,
                        glyph_name: Some(glyph_name.clone()),
                        message: detail,
                    });
                } else {
                    let roundtrip = DecomposedTransform::from_matrix(&matrix).to_matrix();
                    let max_err = (matrix.xx - roundtrip.xx)
                        .abs()
                        .max((matrix.xy - roundtrip.xy).abs())
                        .max((matrix.yx - roundtrip.yx).abs())
                        .max((matrix.yy - roundtrip.yy).abs());
                    if max_err > COMPONENT_TRANSFORM_TOLERANCE {
                        summary.approximate_transform_count += 1;
                        let detail = format!(
                            "Component {} ('{}') in '{}' has a shear/rotation transform whose decomposed representation differs by {max_err:.4}; review or decompose explicitly if exact matrix fidelity is required.",
                            comp_idx + 1,
                            base_name.as_deref().unwrap_or("?"),
                            glyph_name
                        );
                        summary.issues.push(ComponentIssue {
                            glyph_index: gid_u32,
                            glyph_name: glyph_name.clone(),
                            component_index: comp_idx,
                            base_glyph_index: base_gid,
                            base_glyph_name: base_name.clone(),
                            kind: ComponentIssueKind::ApproximateTransform,
                            detail: detail.clone(),
                        });
                        diagnostics.push(CompiledImportDiagnostic {
                            code: "CF204".to_string(),
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Component,
                            glyph_name: Some(glyph_name.clone()),
                            message: detail,
                        });
                    }
                }
            }
        }

        if has_repeated {
            summary.repeated_component_glyph_count += 1;
        }
    }

    // Count nested composites and detect cycles via DFS.
    for (&gid, bases) in &adjacency {
        if bases.iter().any(|base| composite_gids.contains(base)) {
            summary.nested_composite_count += 1;
        }
        if has_component_cycle(gid, &adjacency) {
            summary.circular_ref_count += 1;
            let glyph_name = glyph_names
                .get(gid as usize)
                .cloned()
                .unwrap_or_else(|| format!("gid{gid}"));
            let first_base = bases.first().copied().unwrap_or(gid);
            let detail = format!(
                "Composite glyph '{glyph_name}' participates in a circular component reference cycle."
            );
            summary.issues.push(ComponentIssue {
                glyph_index: gid,
                glyph_name: glyph_name.clone(),
                component_index: 0,
                base_glyph_index: first_base,
                base_glyph_name: glyph_names.get(first_base as usize).cloned(),
                kind: ComponentIssueKind::CircularReference,
                detail: detail.clone(),
            });
            diagnostics.push(CompiledImportDiagnostic {
                code: "CF202".to_string(),
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Component,
                glyph_name: Some(glyph_name),
                message: detail,
            });
        }
    }

    let _ = CompositeGlyphFlags::empty();
    summary
}

fn has_component_cycle(start: u32, adjacency: &BTreeMap<u32, Vec<u32>>) -> bool {
    let mut stack = Vec::new();
    let mut visited = BTreeSet::new();
    if let Some(neighbors) = adjacency.get(&start) {
        for &n in neighbors {
            stack.push(n);
        }
    }
    while let Some(node) = stack.pop() {
        if node == start {
            return true;
        }
        if visited.insert(node)
            && let Some(neighbors) = adjacency.get(&node)
        {
            for &n in neighbors {
                stack.push(n);
            }
        }
    }
    false
}

fn check_integrity_and_metrics(
    font: &FontRef<'_>,
    identity: &CompiledFontIdentity,
    tables: &TableInventory,
    diagnostics: &mut Vec<CompiledImportDiagnostic>,
) {
    if let Err(error) = font.hmtx() {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF012".to_string(),
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Metrics,
            glyph_name: None,
            message: format!("Missing or unreadable 'hmtx' horizontal metrics table: {error}"),
        });
    }
    if let Err(error) = font.hhea() {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF013".to_string(),
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Metrics,
            glyph_name: None,
            message: format!("Missing or unreadable 'hhea' horizontal header table: {error}"),
        });
    }
    if identity.glyph_count == 0 {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF014".to_string(),
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Integrity,
            glyph_name: None,
            message: "Font 'maxp' table reports 0 glyphs.".to_string(),
        });
    }
    if identity.family_name.is_none() {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF301".to_string(),
            severity: DiagnosticSeverity::Info,
            category: DiagnosticCategory::Metadata,
            glyph_name: None,
            message: "Font has no family name in the 'name' table; a fallback name can be applied."
                .to_string(),
        });
    }
    if identity.is_variable {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF401".to_string(),
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::VariableFont,
            glyph_name: None,
            message: format!(
                "Variable font detected ({} axis/axes, {} named instance{}). Editable variable-font import is not yet supported; font remains view-only.",
                identity.axes.len(),
                identity.instances.len(),
                if identity.instances.len() == 1 { "" } else { "s" }
            ),
        });
    }
    if !tables.layout_tables.is_empty() {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF501".to_string(),
            severity: DiagnosticSeverity::Info,
            category: DiagnosticCategory::KerningAndLayout,
            glyph_name: None,
            message: format!(
                "Compiled OpenType layout tables ({}) cannot be decompiled into editable FEA code and will not be preserved.",
                tables.layout_tables.join(", ")
            ),
        });
    }
    if !tables.hinting_tables.is_empty() || tables.hinted_glyph_count > 0 {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF601".to_string(),
            severity: DiagnosticSeverity::Info,
            category: DiagnosticCategory::HintingAndColor,
            glyph_name: None,
            message: format!(
                "TrueType hinting data ({} table{}, {} hinted glyph{}) will not be preserved.",
                tables.hinting_tables.len(),
                if tables.hinting_tables.len() == 1 {
                    ""
                } else {
                    "s"
                },
                tables.hinted_glyph_count,
                if tables.hinted_glyph_count == 1 {
                    ""
                } else {
                    "s"
                }
            ),
        });
    }
    if !tables.color_tables.is_empty() {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF602".to_string(),
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::HintingAndColor,
            glyph_name: None,
            message: format!(
                "Color font tables ({}) are not supported for editing and will not be preserved.",
                tables.color_tables.join(", ")
            ),
        });
    }
    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    if metrics.cap_height.is_none() || metrics.x_height.is_none() {
        diagnostics.push(CompiledImportDiagnostic {
            code: "CF302".to_string(),
            severity: DiagnosticSeverity::Info,
            category: DiagnosticCategory::Metrics,
            glyph_name: None,
            message: "OS/2 cap height or x-height is absent; default font metrics will be used where missing.".to_string(),
        });
    }
}

fn push_outline_compatibility(
    items: &mut Vec<CompatibilityItem>,
    format: CompiledFontFormat,
    identity: &CompiledFontIdentity,
    tables: &TableInventory,
) {
    match (format, tables.outline_flavor) {
        (CompiledFontFormat::StaticTtf, Some(OutlineFlavor::TrueTypeQuadratic)) => {
            items.push(CompatibilityItem {
                feature: "Outlines (TrueType quadratic)".to_string(),
                status: CompatibilityStatus::EditableAndSupported,
                summary: format!(
                    "{} glyphs imported with native quadratic Bézier contours.",
                    identity.glyph_count
                ),
                tables: vec!["glyf".to_string(), "loca".to_string()],
            });
        }
        (CompiledFontFormat::StaticTtf, Some(OutlineFlavor::TrueTypeCubic)) => {
            items.push(CompatibilityItem {
                feature: "Outlines (TrueType cubic extension)".to_string(),
                status: CompatibilityStatus::NotSupported,
                summary: "Cubic glyf contours are not yet supported for editable import."
                    .to_string(),
                tables: vec!["glyf".to_string()],
            });
        }
        (CompiledFontFormat::StaticOtf, Some(OutlineFlavor::CffCubic)) => {
            items.push(CompatibilityItem {
                feature: "Outlines (CFF/PostScript cubic)".to_string(),
                status: CompatibilityStatus::PreservedWithLimitations,
                summary: format!(
                    "{} glyphs imported with editable cubic Bézier contours. Note: Shift currently compiles binary exports as TrueType (.ttf), which converts cubics to quadratics on export.",
                    identity.glyph_count
                ),
                tables: vec!["CFF ".to_string()],
            });
        }
        (CompiledFontFormat::VariableTtf, _) => {
            items.push(CompatibilityItem {
                feature: "Variable TrueType outlines & deltas".to_string(),
                status: CompatibilityStatus::NotSupported,
                summary: "Variable TrueType fonts remain view-only in Shift until multi-master delta import is supported.".to_string(),
                tables: tables.variation_tables.clone(),
            });
        }
        (CompiledFontFormat::VariableCff2, _) => {
            items.push(CompatibilityItem {
                feature: "Variable CFF2 outlines".to_string(),
                status: CompatibilityStatus::NotSupported,
                summary: "Variable CFF2 fonts are not supported for editable import.".to_string(),
                tables: vec!["CFF2".to_string(), "fvar".to_string()],
            });
        }
        _ => {
            items.push(CompatibilityItem {
                feature: "Outlines".to_string(),
                status: CompatibilityStatus::NotSupported,
                summary: "No supported outline table ('glyf' or 'CFF ') was found.".to_string(),
                tables: Vec::new(),
            });
        }
    }
}

fn push_component_compatibility(items: &mut Vec<CompatibilityItem>, components: &ComponentSummary) {
    if components.composite_glyph_count == 0 {
        return;
    }
    if components.invalid_ref_count > 0 || components.circular_ref_count > 0 {
        items.push(CompatibilityItem {
            feature: "Composite glyphs & components".to_string(),
            status: CompatibilityStatus::RequiresFurtherAnalysis,
            summary: format!(
                "{} composite glyphs ({} component refs) detected, including {} invalid ref(s) and {} circular ref(s) requiring review.",
                components.composite_glyph_count,
                components.total_component_refs,
                components.invalid_ref_count,
                components.circular_ref_count
            ),
            tables: vec!["glyf".to_string()],
        });
    } else if components.point_matched_component_count > 0
        || components.approximate_transform_count > 0
        || components.singular_transform_count > 0
    {
        items.push(CompatibilityItem {
            feature: "Composite glyphs & components".to_string(),
            status: CompatibilityStatus::PreservedWithLimitations,
            summary: format!(
                "{} composite glyphs ({} component refs) preserved as editable components ({} point-matched anchor(s) resolved to static offsets; {} approximate/singular transform(s)).",
                components.composite_glyph_count,
                components.total_component_refs,
                components.point_matched_component_count,
                components.approximate_transform_count + components.singular_transform_count
            ),
            tables: vec!["glyf".to_string()],
        });
    } else {
        items.push(CompatibilityItem {
            feature: "Composite glyphs & components".to_string(),
            status: CompatibilityStatus::EditableAndSupported,
            summary: format!(
                "{} composite glyphs ({} component refs, {} nested) preserved as editable components without decomposition.",
                components.composite_glyph_count,
                components.total_component_refs,
                components.nested_composite_count
            ),
            tables: vec!["glyf".to_string()],
        });
    }
}

fn build_compatibility_report(
    format: CompiledFontFormat,
    identity: &CompiledFontIdentity,
    tables: &TableInventory,
    components: &ComponentSummary,
    duplicate_glyph_names: &[String],
) -> Vec<CompatibilityItem> {
    let mut items = Vec::new();
    push_outline_compatibility(&mut items, format, identity, tables);
    push_component_compatibility(&mut items, components);

    // 3. Glyph names & Unicode mappings
    if duplicate_glyph_names.is_empty() {
        items.push(CompatibilityItem {
            feature: "Glyph names & Unicode mappings".to_string(),
            status: CompatibilityStatus::EditableAndSupported,
            summary: format!(
                "{} glyphs in order with {} Unicode mappings preserved.",
                identity.glyph_count, identity.unicode_count
            ),
            tables: vec!["cmap".to_string(), "post".to_string()],
        });
    } else {
        items.push(CompatibilityItem {
            feature: "Glyph names & Unicode mappings".to_string(),
            status: CompatibilityStatus::PreservedWithLimitations,
            summary: format!(
                "{} glyphs and {} Unicode mappings preserved; {} duplicate glyph name(s) disambiguated deterministically.",
                identity.glyph_count,
                identity.unicode_count,
                duplicate_glyph_names.len()
            ),
            tables: vec!["cmap".to_string(), "post".to_string()],
        });
    }

    // 4. Metrics
    items.push(CompatibilityItem {
        feature: "Horizontal & font-wide metrics".to_string(),
        status: CompatibilityStatus::EditableAndSupported,
        summary: format!(
            "Advance widths, sidebearings, and font metrics (UPM {}) preserved.",
            identity.units_per_em.unwrap_or(1000)
        ),
        tables: vec![
            "head".to_string(),
            "hhea".to_string(),
            "hmtx".to_string(),
            "OS/2".to_string(),
        ],
    });
    if tables.has_vertical_metrics {
        items.push(CompatibilityItem {
            feature: "Vertical metrics".to_string(),
            status: CompatibilityStatus::PreservedWithLimitations,
            summary: "Vertical advance heights from 'vmtx' are preserved per layer; vertical origins/top sidebearings are not modeled.".to_string(),
            tables: vec!["vhea".to_string(), "vmtx".to_string()],
        });
    }

    // 5. Kerning
    if tables.legacy_kern_pair_count > 0 {
        items.push(CompatibilityItem {
            feature: "Legacy 'kern' table pairs".to_string(),
            status: CompatibilityStatus::EditableAndSupported,
            summary: format!(
                "{} horizontal format-0 kerning pair{} imported.",
                tables.legacy_kern_pair_count,
                if tables.legacy_kern_pair_count == 1 {
                    ""
                } else {
                    "s"
                }
            ),
            tables: vec!["kern".to_string()],
        });
    }
    if tables.kerning_sources.iter().any(|s| s == "GPOS") {
        items.push(CompatibilityItem {
            feature: "GPOS kerning".to_string(),
            status: CompatibilityStatus::RequiresFurtherAnalysis,
            summary: "Compiled GPOS 'kern' lookups are present and are not automatically decompiled into editable kerning pairs.".to_string(),
            tables: vec!["GPOS".to_string()],
        });
    }

    // 6. OpenType layout
    if !tables.layout_tables.is_empty() {
        items.push(CompatibilityItem {
            feature: "OpenType layout tables".to_string(),
            status: CompatibilityStatus::NotSupported,
            summary: format!(
                "Compiled layout tables ({}) cannot be edited or round-tripped.",
                tables.layout_tables.join(", ")
            ),
            tables: tables.layout_tables.clone(),
        });
    }

    // 7. Hinting
    if !tables.hinting_tables.is_empty() || tables.hinted_glyph_count > 0 {
        items.push(CompatibilityItem {
            feature: "Hinting".to_string(),
            status: CompatibilityStatus::NotSupported,
            summary: "TrueType hinting programs and glyph instructions are not preserved."
                .to_string(),
            tables: tables.hinting_tables.clone(),
        });
    }

    // 8. Color tables
    if !tables.color_tables.is_empty() {
        items.push(CompatibilityItem {
            feature: "Color font data".to_string(),
            status: CompatibilityStatus::NotSupported,
            summary: format!(
                "Color tables ({}) are not supported for editing and will not be preserved.",
                tables.color_tables.join(", ")
            ),
            tables: tables.color_tables.clone(),
        });
    }

    // 9. Metadata
    items.push(CompatibilityItem {
        feature: "Font metadata".to_string(),
        status: CompatibilityStatus::EditableAndSupported,
        summary: "Family, style, version, copyright, designer, manufacturer, and license fields imported from 'name' and 'head'.".to_string(),
        tables: vec!["name".to_string(), "head".to_string()],
    });

    // 10. Unknown / other tables
    if !tables.unknown_tables.is_empty() {
        items.push(CompatibilityItem {
            feature: "Other / unrecognized tables".to_string(),
            status: CompatibilityStatus::NotSupported,
            summary: format!(
                "Additional binary tables ({}) are not modeled in Shift and will not be preserved.",
                tables.unknown_tables.join(", ")
            ),
            tables: tables.unknown_tables.clone(),
        });
    }

    items
}

fn compute_blocking_reason(
    format: CompiledFontFormat,
    tables: &TableInventory,
    diagnostics: &[CompiledImportDiagnostic],
) -> Option<String> {
    if !format.is_editable_static() {
        return Some(match format {
            CompiledFontFormat::VariableTtf => {
                "Variable TrueType fonts are currently view-only; editable import supports static TTF and static OTF fonts.".to_string()
            }
            CompiledFontFormat::VariableCff2 => {
                "Variable CFF2 fonts are not supported for editable import.".to_string()
            }
            _ => format!("{} cannot be imported as an editable Shift project.", format.label()),
        });
    }
    if tables.outline_flavor == Some(OutlineFlavor::TrueTypeCubic) {
        return Some(
            "TrueType fonts with cubic glyf outlines are not yet supported for editable import."
                .to_string(),
        );
    }
    if let Some(fatal) = diagnostics.iter().find(|diag| {
        diag.severity == DiagnosticSeverity::Error
            && matches!(
                diag.category,
                DiagnosticCategory::Integrity | DiagnosticCategory::Metrics
            )
    }) {
        return Some(fatal.message.clone());
    }
    None
}
