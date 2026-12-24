pub mod corrections;
mod geometry;
mod inputs;
pub mod inspect;
mod metrics;
mod preview;
mod reader;
mod source;
mod tables;
mod variable;

pub use corrections::{
    CorrectionAuditEntry, CorrectionAuditTrail, CorrectionCategory, ImportCorrection,
    intents_for_selected_corrections, plan_compiled_import_corrections, safe_correction_ids,
};
pub use inputs::build_binary_atlas_page;
pub use inspect::{
    COMPONENT_TRANSFORM_TOLERANCE, CompatibilityItem, CompatibilityStatus, CompiledFontFormat,
    CompiledFontIdentity, CompiledFontInspection, CompiledImportDiagnostic, ComponentIssue,
    ComponentIssueKind, ComponentSummary, DetectedAxis, DetectedInstance, DiagnosticCategory,
    DiagnosticSeverity, OutlineFlavor, TableInventory, inspect_compiled_font,
    inspect_compiled_font_bytes,
};
pub use preview::DrawnGlyph;
pub use source::OpenTypeFont;

use crate::errors::{FormatBackendError, FormatBackendResult};
use crate::font_loader::FontAdaptor;
use crate::import::PreparedImport;
use shift_font::Font;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

pub struct BytesFontAdaptor;

pub(crate) fn localized_string(font: &FontRef<'_>, id: StringId) -> Option<String> {
    font.localized_strings(id)
        .english_or_first()
        .map(|string| string.to_string())
        .filter(|string| !string.is_empty())
}

impl FontAdaptor for BytesFontAdaptor {
    fn read_font(&self, path: &str) -> FormatBackendResult<Font> {
        reader::read_font_file(path)
    }

    fn write_font(&self, _font: &Font, _path: &str) -> FormatBackendResult<()> {
        Err(FormatBackendError::WriteUnsupported)
    }

    fn stream(&self, path: &str) -> FormatBackendResult<Option<PreparedImport>> {
        let (header, stream, report) = reader::stream_font_file_with_report(path)?;
        Ok(Some((header, Box::new(stream), report)))
    }
}

/// Compiled fonts the format's tests open.
#[cfg(test)]
mod test_fonts {
    use super::OpenTypeFont;
    use shift_font::test_support::fixtures;

    /// Host Grotesk's variable TrueType font: a weight axis with `avar`,
    /// `gvar` deltas, and composite glyphs.
    pub(super) fn host_grotesk() -> OpenTypeFont {
        OpenTypeFont::open(
            &fixtures::repository_root().join(
                "apps/desktop/src/renderer/src/assets/fonts/HostGrotesk-VariableFont_wght.ttf",
            ),
        )
        .unwrap()
    }
}
