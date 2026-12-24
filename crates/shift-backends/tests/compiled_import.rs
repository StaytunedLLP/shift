use std::fs;
use std::path::{Path, PathBuf};

use shift_backends::font_loader::FontLoader;
use shift_backends::formats::opentype::{
    CompatibilityStatus, CompiledFontFormat, DiagnosticSeverity, inspect_compiled_font,
    inspect_compiled_font_bytes, intents_for_selected_corrections,
    plan_compiled_import_corrections,
};
use shift_font::test_support::fixtures;
use shift_font::{Font, GlyphLayer, KerningPair, KerningSide};
use skrifa::MetadataProvider;
use skrifa::raw::{TableProvider, types::Tag};
use write_fonts::FontBuilder;

fn mutatorsans_otf() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/fonts/mutatorsans/MutatorSans.otf")
}

fn inter_variable_ttf() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/editor/src/ui/assets/fonts/Inter-VariableFont.ttf")
}

fn rotated_skewed_composite_ttf() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/fonts/mutatorsans/RotatedSkewedComposite.ttf")
}

fn noto_naskh_arabic_ttf() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/fonts/noto-naskh-arabic/NotoNaskhArabic-Regular.ttf")
}

fn host_grotesk_variable_ttf() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/src/renderer/src/assets/fonts/HostGrotesk-VariableFont_wght.ttf")
}

fn load_font_from_bytes(bytes: &[u8], file_name: &str) -> Font {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(file_name);
    fs::write(&path, bytes).unwrap();
    FontLoader::new().read_font(path.to_str().unwrap()).unwrap()
}

/// Replaces or adds raw tables in an existing SFNT binary.
fn patch_sfnt_tables(base_bytes: &[u8], replacements: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let font = skrifa::FontRef::new(base_bytes).expect("base fixture should parse");
    let mut builder = FontBuilder::new();
    for record in font.table_directory.table_records() {
        let tag = record.tag();
        if replacements
            .iter()
            .any(|(rep_tag, _)| Tag::new(rep_tag) == tag)
        {
            continue;
        }
        if let Some(data) = font.table_data(tag) {
            builder.add_raw(tag, data.as_bytes().to_vec());
        }
    }
    for (tag, data) in replacements {
        builder.add_raw(Tag::new(tag), data.clone());
    }
    builder.build()
}

/// Builds a synthetic `glyf` composite glyph record with the given component entries.
/// Each entry is `(flags, glyph_index, arg1_i16, arg2_i16)`.
fn build_composite_glyf_record(components: &[(u16, u16, i16, i16)]) -> Vec<u8> {
    let mut out = Vec::new();
    // numberOfContours = -1 (composite), bbox = (0, 0, 500, 500)
    out.extend_from_slice(&(-1i16).to_be_bytes());
    out.extend_from_slice(&0i16.to_be_bytes());
    out.extend_from_slice(&0i16.to_be_bytes());
    out.extend_from_slice(&500i16.to_be_bytes());
    out.extend_from_slice(&500i16.to_be_bytes());
    for (idx, &(base_flags, gid, arg1, arg2)) in components.iter().enumerate() {
        let mut flags = base_flags | 0x0001; // ARG_1_AND_2_ARE_WORDS
        if idx + 1 < components.len() {
            flags |= 0x0020; // MORE_COMPONENTS
        }
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&gid.to_be_bytes());
        out.extend_from_slice(&arg1.to_be_bytes());
        out.extend_from_slice(&arg2.to_be_bytes());
    }
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

/// Replaces specific GIDs in a TTF's `glyf` + `loca` (long format, `indexToLocFormat = 1`).
fn replace_glyf_records(base_bytes: &[u8], overrides: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let font = skrifa::FontRef::new(base_bytes).unwrap();
    let num_glyphs = font.maxp().unwrap().num_glyphs() as usize;
    let loca = font.loca(None).unwrap();
    let glyf_data = font.table_data(Tag::new(b"glyf")).unwrap().as_bytes();

    let mut new_glyf = Vec::new();
    let mut new_loca = Vec::with_capacity((num_glyphs + 1) * 4);
    for gid in 0..num_glyphs {
        let offset = u32::try_from(new_glyf.len()).unwrap();
        new_loca.extend_from_slice(&offset.to_be_bytes());
        if let Some((_, custom)) = overrides.iter().find(|(id, _)| *id == gid) {
            new_glyf.extend_from_slice(custom);
        } else {
            let start = loca.get_raw(gid).unwrap() as usize;
            let end = loca.get_raw(gid + 1).unwrap() as usize;
            new_glyf.extend_from_slice(&glyf_data[start..end]);
            while new_glyf.len() % 4 != 0 {
                new_glyf.push(0);
            }
        }
    }
    let end_offset = u32::try_from(new_glyf.len()).unwrap();
    new_loca.extend_from_slice(&end_offset.to_be_bytes());

    let mut head = font
        .table_data(Tag::new(b"head"))
        .unwrap()
        .as_bytes()
        .to_vec();
    head[50..52].copy_from_slice(&1i16.to_be_bytes()); // indexToLocFormat = 1 (long)

    patch_sfnt_tables(
        base_bytes,
        &[(b"head", head), (b"loca", new_loca), (b"glyf", new_glyf)],
    )
}

#[test]
fn detects_formats_by_content_regardless_of_extension() {
    let ttf_bytes = fs::read(fixtures::mutatorsans_ttf()).unwrap();
    let otf_bytes = fs::read(mutatorsans_otf()).unwrap();

    // Renamed static TTF with wrong extension (.bin)
    let ttf_report = inspect_compiled_font_bytes(&ttf_bytes, Path::new("misleading.bin"));
    assert_eq!(ttf_report.format, CompiledFontFormat::StaticTtf);
    assert!(ttf_report.can_import_editable);
    assert!(ttf_report.blocking_reason.is_none());
    assert!(ttf_report.identity.glyph_count > 0);
    assert!(ttf_report.identity.units_per_em.is_some());

    // Renamed static OTF with .ttf extension
    let otf_report = inspect_compiled_font_bytes(&otf_bytes, Path::new("actually_cff.ttf"));
    assert_eq!(otf_report.format, CompiledFontFormat::StaticOtf);
    assert!(otf_report.can_import_editable);
    assert!(otf_report.blocking_reason.is_none());
    assert!(otf_report.identity.glyph_count > 0);
}

#[test]
fn detects_variable_ttf_as_view_only_with_accurate_compatibility_report() {
    for path in [inter_variable_ttf(), host_grotesk_variable_ttf()] {
        assert!(path.exists(), "expected fixture at {}", path.display());
        let report = inspect_compiled_font(&path).unwrap();
        assert_eq!(report.format, CompiledFontFormat::VariableTtf);
        assert!(!report.can_import_editable);
        assert!(report.blocking_reason.is_some());
        assert!(!report.identity.axes.is_empty());
        assert!(
            report
                .compatibility
                .iter()
                .any(|item| item.status == CompatibilityStatus::NotSupported
                    && item.feature.to_lowercase().contains("variable"))
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|diag| diag.code == "CF401" && diag.severity == DiagnosticSeverity::Warning)
        );
    }
}

#[test]
fn detects_variable_cff2_collections_woff_unsupported_and_malformed() {
    // Synthetic variable CFF2 (OTTO + CFF2 + fvar)
    let otf_bytes = fs::read(mutatorsans_otf()).unwrap();
    let var_cff2_bytes = patch_sfnt_tables(
        &otf_bytes,
        &[(b"CFF2", vec![2, 0, 5, 0, 0]), (b"fvar", vec![0; 16])],
    );
    let cff2_report = inspect_compiled_font_bytes(&var_cff2_bytes, Path::new("Var.otf"));
    assert_eq!(cff2_report.format, CompiledFontFormat::VariableCff2);
    assert!(!cff2_report.can_import_editable);
    assert!(cff2_report.diagnostics.iter().any(|d| d.code == "CF401"));

    // Font collection (ttcf)
    let ttc_report = inspect_compiled_font_bytes(
        b"ttcf\x00\x01\x00\x00\x00\x00\x00\x01",
        Path::new("Fam.ttc"),
    );
    assert_eq!(ttc_report.format, CompiledFontFormat::FontCollection);
    assert!(!ttc_report.can_import_editable);
    assert!(ttc_report.diagnostics.iter().any(|d| d.code == "CF002"));

    // WOFF 1.0
    let woff1_report = inspect_compiled_font_bytes(
        b"wOFF\x00\x01\x00\x00\x00\x00\x00\x2c",
        Path::new("Web.woff"),
    );
    assert_eq!(woff1_report.format, CompiledFontFormat::Woff1);
    assert!(!woff1_report.can_import_editable);
    assert!(woff1_report.diagnostics.iter().any(|d| d.code == "CF003"));

    // WOFF 2.0
    let woff2_report = inspect_compiled_font_bytes(
        b"wOF2\x00\x01\x00\x00\x00\x00\x00\x30",
        Path::new("Web.woff2"),
    );
    assert_eq!(woff2_report.format, CompiledFontFormat::Woff2);
    assert!(!woff2_report.can_import_editable);
    assert!(woff2_report.diagnostics.iter().any(|d| d.code == "CF003"));

    // Unsupported / unrecognized random file
    let unsupported =
        inspect_compiled_font_bytes(b"not a font file at all", Path::new("notes.ttf"));
    assert!(matches!(
        unsupported.format,
        CompiledFontFormat::Unsupported | CompiledFontFormat::Malformed
    ));
    assert!(!unsupported.can_import_editable);
    assert!(unsupported.diagnostics.iter().any(|d| d.code == "CF001"));

    // Malformed / truncated SFNT
    let mut truncated = fs::read(fixtures::mutatorsans_ttf()).unwrap();
    truncated.truncate(64);
    let malformed = inspect_compiled_font_bytes(&truncated, Path::new("broken.ttf"));
    assert_eq!(malformed.format, CompiledFontFormat::Malformed);
    assert!(!malformed.can_import_editable);
    assert!(malformed.diagnostics.iter().any(|d| d.code == "CF001"));
}

#[test]
fn static_ttf_and_otf_import_editable_glyphs_metrics_and_order() {
    for path in [fixtures::mutatorsans_ttf(), mutatorsans_otf()] {
        let font = FontLoader::new().read_font(path.to_str().unwrap()).unwrap();
        let default_source_id = font.default_source_id().unwrap();
        assert!(font.glyph_count() > 0);
        assert!(font.metrics().units_per_em > 0.0);

        let a = font.glyph_by_name("A").expect("A glyph should exist");
        assert!(a.unicodes().contains(&('A' as u32)));
        let layer = a.layer_for_source(default_source_id).unwrap();
        assert!(layer.width() > 0.0);
        assert!(
            !layer.contours().is_empty(),
            "glyph A should have editable contours"
        );

        if let Some(space) = font.glyph_by_name("space") {
            let space_layer = space.layer_for_source(default_source_id).unwrap();
            assert!(space_layer.contours().is_empty());
            assert!(space_layer.components().is_empty());
            assert!(space_layer.width() > 0.0);
        }
    }
}

#[test]
fn preserves_glyf_components_with_affine_transforms_without_silently_decomposing() {
    let path = rotated_skewed_composite_ttf();
    assert!(path.exists(), "missing fixture {}", path.display());

    let report = inspect_compiled_font(&path).unwrap();
    assert_eq!(report.format, CompiledFontFormat::StaticTtf);
    assert!(report.can_import_editable);
    assert!(
        report.components.composite_glyph_count > 0,
        "fixture should report composite glyphs"
    );
    assert!(
        report.components.total_component_refs > 0,
        "fixture should report component refs"
    );

    let font = FontLoader::new().read_font(path.to_str().unwrap()).unwrap();
    let default_source_id = font.default_source_id().unwrap();

    let composite_layers: Vec<&GlyphLayer> = font
        .glyphs()
        .filter_map(|glyph| glyph.layer_for_source(default_source_id))
        .filter(|layer| !layer.components().is_empty())
        .collect();

    assert!(
        !composite_layers.is_empty(),
        "composite glyphs must preserve editable component references rather than silently decomposing"
    );
    assert!(
        composite_layers
            .iter()
            .all(|layer| layer.contours().is_empty()),
        "pure composite glyphs should remain component-based"
    );
    let has_non_identity_transform = composite_layers.iter().any(|layer| {
        layer.components().iter().any(|(_, comp)| {
            let m = comp.matrix();
            (m.xx - 1.0).abs() > 1e-4
                || m.xy.abs() > 1e-4
                || m.yx.abs() > 1e-4
                || (m.yy - 1.0).abs() > 1e-4
        })
    });
    assert!(
        has_non_identity_transform,
        "rotated/skewed composite should preserve its 2x2 affine transform"
    );
}

#[test]
fn handles_nested_repeated_point_matched_invalid_and_circular_glyf_components_safely() {
    let base = fs::read(fixtures::mutatorsans_ttf()).unwrap();
    let parsed = skrifa::FontRef::new(&base).unwrap();
    let num_glyphs = parsed.maxp().unwrap().num_glyphs();
    let a_gid = u16::try_from(parsed.charmap().map('A').unwrap().to_u32()).unwrap();
    let b_gid = u16::try_from(parsed.charmap().map('B').unwrap().to_u32()).unwrap();
    let c_gid = u16::try_from(parsed.charmap().map('C').unwrap().to_u32()).unwrap();
    let d_gid = u16::try_from(parsed.charmap().map('D').unwrap().to_u32()).unwrap();
    let e_gid = u16::try_from(parsed.charmap().map('E').unwrap().to_u32()).unwrap();

    // B = repeated reference to A at (0,0) and (200,50)
    let comp_repeated =
        build_composite_glyf_record(&[(0x0002, a_gid, 0, 0), (0x0002, a_gid, 200, 50)]);
    // C = nested composite referencing B + point-matched A (ARGS_ARE_XY_VALUES = 0)
    let comp_nested_and_anchor =
        build_composite_glyf_record(&[(0x0002, b_gid, 10, 20), (0x0000, a_gid, 0, 0)]);
    // D = circular ref to E + invalid out-of-range GID
    let comp_d =
        build_composite_glyf_record(&[(0x0002, e_gid, 0, 0), (0x0002, num_glyphs + 50, 0, 0)]);
    // E = circular ref back to D
    let comp_e = build_composite_glyf_record(&[(0x0002, d_gid, 0, 0)]);

    let patched = replace_glyf_records(
        &base,
        &[
            (b_gid as usize, comp_repeated),
            (c_gid as usize, comp_nested_and_anchor),
            (d_gid as usize, comp_d),
            (e_gid as usize, comp_e),
        ],
    );

    let report = inspect_compiled_font_bytes(&patched, Path::new("ComplexComposites.ttf"));
    assert!(report.components.composite_glyph_count >= 4);
    assert!(report.components.nested_composite_count >= 1);
    assert!(report.components.point_matched_component_count >= 1);
    assert!(report.components.invalid_ref_count >= 1);
    assert!(report.components.circular_ref_count >= 1);
    assert!(report.diagnostics.iter().any(|d| d.code == "CF201"));
    assert!(report.diagnostics.iter().any(|d| d.code == "CF202"));

    // Import must not panic or recurse infinitely, and must preserve valid components
    let font = load_font_from_bytes(&patched, "ComplexComposites.ttf");
    let default_source_id = font.default_source_id().unwrap();
    let glyph_b = font.glyph_by_name("B").unwrap();
    let layer_b = glyph_b.layer_for_source(default_source_id).unwrap();
    assert_eq!(
        layer_b.components().len(),
        2,
        "repeated component refs on B should both be preserved"
    );
    let glyph_c = font.glyph_by_name("C").unwrap();
    let layer_c = glyph_c.layer_for_source(default_source_id).unwrap();
    assert_eq!(
        layer_c.components().len(),
        2,
        "nested + point-matched components on C should be preserved"
    );
}

#[test]
fn noto_naskh_arabic_reports_opentype_layout_tables_and_imports_cleanly() {
    let path = noto_naskh_arabic_ttf();
    assert!(path.exists(), "missing fixture {}", path.display());

    let report = inspect_compiled_font(&path).unwrap();
    assert_eq!(report.format, CompiledFontFormat::StaticTtf);
    assert!(report.can_import_editable);
    assert!(
        report
            .tables
            .layout_tables
            .iter()
            .any(|t| t == "GSUB" || t == "GPOS"),
        "expected GSUB/GPOS in layout_tables"
    );
    assert!(report.diagnostics.iter().any(|diag| diag.code == "CF501"));
    assert!(
        report
            .compatibility
            .iter()
            .any(|item| item.tables.iter().any(|t| t == "GSUB" || t == "GPOS"))
    );

    let font = FontLoader::new().read_font(path.to_str().unwrap()).unwrap();
    assert_eq!(font.glyph_count(), report.identity.glyph_count);
}

#[test]
fn imports_legacy_kern_format0_pairs_and_vmtx_heights() {
    let base = fs::read(fixtures::mutatorsans_ttf()).unwrap();
    let parsed = skrifa::FontRef::new(&base).unwrap();
    let glyph_count = parsed.maxp().unwrap().num_glyphs();
    let a_gid = u16::try_from(parsed.charmap().map('A').unwrap().to_u32()).unwrap();
    let v_gid = u16::try_from(parsed.charmap().map('V').unwrap().to_u32()).unwrap();

    // Build a minimal legacy kern table (version 0, 1 format-0 subtable, 1 pair: A + V = -80)
    let mut kern = Vec::new();
    kern.extend_from_slice(&0u16.to_be_bytes()); // version
    kern.extend_from_slice(&1u16.to_be_bytes()); // nTables
    // Subtable header: version=0, length=20, coverage=0x0001 (horizontal, format 0)
    kern.extend_from_slice(&0u16.to_be_bytes());
    kern.extend_from_slice(&20u16.to_be_bytes());
    kern.extend_from_slice(&0x0001u16.to_be_bytes());
    // Format 0 header: nPairs=1, searchRange=6, entrySelector=0, rangeShift=0
    kern.extend_from_slice(&1u16.to_be_bytes());
    kern.extend_from_slice(&6u16.to_be_bytes());
    kern.extend_from_slice(&0u16.to_be_bytes());
    kern.extend_from_slice(&0u16.to_be_bytes());
    // Pair: (a_gid, v_gid, -80)
    kern.extend_from_slice(&a_gid.to_be_bytes());
    kern.extend_from_slice(&v_gid.to_be_bytes());
    kern.extend_from_slice(&(-80i16).to_be_bytes());

    // Build minimal vhea (version 1.0, 36 bytes) + vmtx (advanceHeight=1100, tsb=50 for every glyph)
    let mut vhea = vec![0u8; 36];
    vhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    vhea[34..36].copy_from_slice(&glyph_count.to_be_bytes()); // numberOfVMetrics
    let mut vmtx = Vec::with_capacity(glyph_count as usize * 4);
    for _ in 0..glyph_count {
        vmtx.extend_from_slice(&1100u16.to_be_bytes());
        vmtx.extend_from_slice(&50i16.to_be_bytes());
    }

    let patched = patch_sfnt_tables(&base, &[(b"kern", kern), (b"vhea", vhea), (b"vmtx", vmtx)]);
    let report = inspect_compiled_font_bytes(&patched, Path::new("WithKernVmtx.ttf"));
    assert_eq!(report.tables.legacy_kern_pair_count, 1);
    assert!(report.tables.has_vertical_metrics);

    let font = load_font_from_bytes(&patched, "WithKernVmtx.ttf");
    let default_source_id = font.default_source_id().unwrap();
    let a = font.glyph_by_name("A").unwrap();
    let v = font.glyph_by_name("V").unwrap();
    let layer = a.layer_for_source(default_source_id).unwrap();
    assert_eq!(layer.height(), Some(1100.0));

    let pair = KerningPair::new(KerningSide::Glyph(a.id()), KerningSide::Glyph(v.id()));
    let kern_value = font
        .kerning()
        .source(default_source_id)
        .and_then(|src| src.value(&pair));
    assert_eq!(kern_value, Some(-80.0));
}

#[test]
fn disambiguates_duplicate_glyph_names_deterministically_and_plans_opt_in_corrections() {
    let base = fs::read(fixtures::mutatorsans_ttf()).unwrap();
    let parsed = skrifa::FontRef::new(&base).unwrap();
    let glyph_count = parsed.maxp().unwrap().num_glyphs();

    // Build a post v2.0 table where GID 1 and GID 2 both map to the same Pascal string "dup"
    let mut post = Vec::new();
    post.extend_from_slice(&0x0002_0000u32.to_be_bytes()); // version 2.0
    post.extend_from_slice(&0u32.to_be_bytes()); // italicAngle
    post.extend_from_slice(&0i16.to_be_bytes()); // underlinePosition
    post.extend_from_slice(&0i16.to_be_bytes()); // underlineThickness
    post.extend_from_slice(&0u32.to_be_bytes()); // isFixedPitch
    post.extend_from_slice(&0u32.to_be_bytes()); // minMemType42
    post.extend_from_slice(&0u32.to_be_bytes()); // maxMemType42
    post.extend_from_slice(&0u32.to_be_bytes()); // minMemType1
    post.extend_from_slice(&0u32.to_be_bytes()); // maxMemType1
    post.extend_from_slice(&glyph_count.to_be_bytes());
    for gid in 0..glyph_count {
        let name_index: u16 = match gid {
            0 => 0,       // .notdef
            1 | 2 => 258, // duplicate "dup"
            _ => 259 + (gid - 3),
        };
        post.extend_from_slice(&name_index.to_be_bytes());
    }
    // Custom string 258 = "dup"
    post.push(3);
    post.extend_from_slice(b"dup");
    // Custom strings 259.. for remaining glyphs
    for gid in 3..glyph_count {
        let label = format!("g{gid}");
        post.push(u8::try_from(label.len()).unwrap());
        post.extend_from_slice(label.as_bytes());
    }

    let patched = patch_sfnt_tables(&base, &[(b"post", post)]);
    let report = inspect_compiled_font_bytes(&patched, Path::new("DupNames.ttf"));
    assert!(report.diagnostics.iter().any(|d| d.code == "CF101"));

    let font = load_font_from_bytes(&patched, "DupNames.ttf");
    assert_eq!(font.glyph_count(), glyph_count as usize);
    assert!(font.glyph_by_name("dup").is_some());
    assert!(font.glyph_by_name("dup.gid2").is_some());

    // Decline-all produces zero intents and zero applied entries
    let planned = plan_compiled_import_corrections(&font, &report);
    let (intents, audit) = intents_for_selected_corrections(&planned, &[]);
    assert!(intents.is_empty());
    assert_eq!(audit.applied_count, 0);
}

#[test]
fn exported_ttf_from_imported_static_ttf_and_otf_parses_independently_with_skrifa() {
    use shift_backends::{ExportFormat, FontExportRequest, FontExporter};

    for (label, path) in [
        ("ttf", fixtures::mutatorsans_ttf()),
        ("otf", mutatorsans_otf()),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let export_path = temp.path().join(format!("exported-{label}.ttf"));
        let font = FontLoader::new().read_font(path.to_str().unwrap()).unwrap();
        let default_source = font.default_source_id().unwrap();
        let expected_a_width = font
            .glyph_by_name("A")
            .unwrap()
            .layer_for_source(default_source)
            .unwrap()
            .width();

        FontExporter::new()
            .export(
                &font,
                FontExportRequest {
                    path: export_path.clone(),
                    format: ExportFormat::Ttf,
                },
            )
            .unwrap();

        let bytes = fs::read(&export_path).unwrap();
        let compiled = skrifa::FontRef::new(&bytes).expect("exported TTF should parse with skrifa");
        assert!(compiled.glyf().is_ok());
        assert!(compiled.hmtx().is_ok());
        let gid_a = compiled.charmap().map('A').expect("A should be in cmap");
        let advance_a = compiled.hmtx().unwrap().advance(gid_a).unwrap();
        assert_eq!(f64::from(advance_a), expected_a_width);
    }
}
