use std::path::PathBuf;

use shift_backends::font_loader::FontLoader;
use shift_backends::formats::opentype::{
    CompiledFontFormat, inspect_compiled_font, safe_correction_ids,
};
use shift_backends::{ExportFormat, FontExportRequest, FontExporter};
use shift_font::test_support::fixtures;
use shift_font::{FontIntentSet, SetXAdvance};
use shift_workspace::{AcquireScope, FontWorkspace};

fn mutatorsans_otf() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/fonts/mutatorsans/MutatorSans.otf")
}

#[test]
fn static_ttf_import_edit_save_reopen_and_export_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let working_store = temp.path().join("working.shift");
    let shift_path = temp.path().join("MutatorSans-imported.shift");
    let save_recovery = temp.path().join("save-recovery.shift");
    let reopen_recovery = temp.path().join("reopen-recovery.shift");
    let export_path = temp.path().join("MutatorSans-exported.ttf");

    let source_path = fixtures::mutatorsans_ttf();
    let mut workspace = FontWorkspace::open(&source_path, &working_store).unwrap();

    // Acquire all glyphs so we can inspect & edit them
    let glyph_ids: Vec<_> = workspace
        .font()
        .glyphs()
        .map(shift_font::Glyph::id)
        .collect();
    workspace
        .acquire_glyphs(&glyph_ids, AcquireScope::Glyphs)
        .unwrap();

    let default_source_id = workspace.font().default_source_id().unwrap();
    let glyph_a = workspace.font().glyph_by_name("A").unwrap();
    let layer_id = glyph_a.layer_for_source(default_source_id).unwrap().id();
    let original_width = glyph_a.layer_for_source(default_source_id).unwrap().width();

    // Edit advance width via FontIntent
    let edited_width = original_width + 42.0;
    workspace
        .apply(
            &FontIntentSet::from(SetXAdvance {
                layer_id,
                width: edited_width,
            }),
            None,
        )
        .unwrap();
    assert_eq!(
        workspace
            .font()
            .glyph_by_name("A")
            .unwrap()
            .layer_for_source(default_source_id)
            .unwrap()
            .width(),
        edited_width
    );

    // Undo and redo work cleanly
    workspace.undo().unwrap();
    assert_eq!(
        workspace
            .font()
            .glyph_by_name("A")
            .unwrap()
            .layer_for_source(default_source_id)
            .unwrap()
            .width(),
        original_width
    );
    workspace.redo().unwrap();
    assert_eq!(
        workspace
            .font()
            .glyph_by_name("A")
            .unwrap()
            .layer_for_source(default_source_id)
            .unwrap()
            .width(),
        edited_width
    );

    // Save as .shift and reopen without data loss
    workspace
        .save_as_document(&shift_path, &save_recovery)
        .unwrap();
    assert!(shift_path.is_file());

    let mut reopened = FontWorkspace::open_document(&shift_path, &reopen_recovery).unwrap();
    let reopened_ids: Vec<_> = reopened
        .font()
        .glyphs()
        .map(shift_font::Glyph::id)
        .collect();
    reopened
        .acquire_glyphs(&reopened_ids, AcquireScope::Glyphs)
        .unwrap();
    let reopened_default = reopened.font().default_source_id().unwrap();
    let reopened_a = reopened.font().glyph_by_name("A").unwrap();
    assert_eq!(
        reopened_a
            .layer_for_source(reopened_default)
            .unwrap()
            .width(),
        edited_width
    );
    assert_eq!(
        reopened.font().glyph_count(),
        workspace.font().glyph_count()
    );

    // Export through FontExporter and verify independently with skrifa::FontRef
    let export_font = reopened.store().load_font_state().unwrap();
    FontExporter::new()
        .export(
            &export_font,
            FontExportRequest {
                path: export_path.clone(),
                format: ExportFormat::Ttf,
            },
        )
        .unwrap();

    let exported_inspection = inspect_compiled_font(&export_path).unwrap();
    assert_eq!(exported_inspection.format, CompiledFontFormat::StaticTtf);
    assert!(exported_inspection.can_import_editable);

    let exported = FontLoader::new()
        .read_font(export_path.to_str().unwrap())
        .unwrap();
    let exported_default = exported.default_source_id().unwrap();
    let exported_a = exported.glyph_by_name("A").expect("A should be exported");
    assert_eq!(
        exported_a
            .layer_for_source(exported_default)
            .unwrap()
            .width(),
        edited_width
    );
}

#[test]
fn static_otf_import_save_and_export_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let working_store = temp.path().join("working-otf.shift");
    let shift_path = temp.path().join("MutatorSans-otf.shift");
    let save_recovery = temp.path().join("save-otf-recovery.shift");
    let reopen_recovery = temp.path().join("reopen-otf-recovery.shift");
    let export_path = temp.path().join("MutatorSans-otf-exported.ttf");

    let source_path = mutatorsans_otf();
    let mut workspace = FontWorkspace::open(&source_path, &working_store).unwrap();
    let glyph_ids: Vec<_> = workspace
        .font()
        .glyphs()
        .map(shift_font::Glyph::id)
        .collect();
    workspace
        .acquire_glyphs(&glyph_ids, AcquireScope::Glyphs)
        .unwrap();

    workspace
        .save_as_document(&shift_path, &save_recovery)
        .unwrap();
    let reopened = FontWorkspace::open_document(&shift_path, &reopen_recovery).unwrap();
    let export_font = reopened.store().load_font_state().unwrap();

    FontExporter::new()
        .export(
            &export_font,
            FontExportRequest {
                path: export_path.clone(),
                format: ExportFormat::Ttf,
            },
        )
        .unwrap();

    let exported_inspection = inspect_compiled_font(&export_path).unwrap();
    assert_eq!(exported_inspection.format, CompiledFontFormat::StaticTtf);
    let exported = FontLoader::new()
        .read_font(export_path.to_str().unwrap())
        .unwrap();
    assert!(exported.glyph_by_name("A").is_some());
}

#[test]
fn compiled_import_corrections_decline_all_is_noop_and_apply_is_single_undoable_transaction() {
    let temp = tempfile::tempdir().unwrap();
    let working_store = temp.path().join("corrections.shift");

    let source_path = fixtures::mutatorsans_ttf();
    let inspection = inspect_compiled_font(&source_path).unwrap();
    let mut workspace = FontWorkspace::open(&source_path, &working_store).unwrap();

    let planned = workspace
        .plan_compiled_import_corrections(&inspection)
        .unwrap();
    let before = workspace.store().load_font_state().unwrap();

    // Decline all => zero mutations, zero applied entries
    let empty_audit = workspace
        .apply_compiled_import_corrections(&inspection, &[])
        .unwrap();
    assert_eq!(empty_audit.applied_count, 0);
    assert_eq!(workspace.store().load_font_state().unwrap(), before);

    // Selecting safe corrections (if any) applies in a single undoable transaction
    let safe_ids = safe_correction_ids(&planned);
    let audit = workspace
        .apply_compiled_import_corrections(&inspection, &safe_ids)
        .unwrap();
    assert_eq!(audit.applied_count, safe_ids.len());
    if !safe_ids.is_empty() {
        workspace.undo().unwrap();
        assert_eq!(workspace.store().load_font_state().unwrap(), before);
    }
}
