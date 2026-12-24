use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use skrifa::prelude::{LocationRef, Size};
use skrifa::raw::types::{GlyphId, MajorMinor};
use skrifa::raw::{ReadError, TableProvider};
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

use super::localized_string;
use crate::errors::{BackendError, BackendResult, FormatBackendError};
use crate::font_source::{
    FontDirectory, FontImporter, FontReadError, FontSource, GlyphIndex, ProjectedGlyph, malformed,
};
use crate::{FontFormat, FontImport, distinct_named_instances};
use shift_font::{
    Axis, AxisMapping, AxisMappingPoint, DesignLocation, ExternalLocation, Font as ShiftFont,
    Location, NamedInstance, StandardMetrics,
};

/// Retained bytes and indexes for one OpenType TTF, OTF, or variable font.
pub struct OpenTypeFont {
    pub(super) path: PathBuf,
    bytes: Arc<[u8]>,
    pub(super) directory: FontDirectory,
    pub(super) header: ShiftFont,
    pub(super) avar_version: Option<MajorMinor>,
    pub(super) has_cff2: bool,
    pub(super) duplicate_glyph_name_count: usize,
}

impl OpenTypeFont {
    /// Opens a TrueType or OpenType file for random access.
    ///
    /// # Errors
    ///
    /// Returns [`FontReadError::Io`] when the file cannot be read, and
    /// [`FontReadError::MalformedSource`] when it is not a valid font.
    pub fn open(path: &Path) -> Result<Self, FontReadError> {
        let bytes: Arc<[u8]> = std::fs::read(path)
            .map_err(|source| FontReadError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .into();
        let font = FontRef::new(bytes.as_ref())
            .map_err(|error| malformed(path, format!("failed to parse font: {error}")))?;
        let has_cff2 = font.cff2().is_ok();
        let (directory, header, avar_version, duplicate_glyph_name_count) =
            binary_directory(path, &font)?;
        Ok(Self {
            path: path.to_path_buf(),
            bytes,
            directory,
            header,
            avar_version,
            has_cff2,
            duplicate_glyph_name_count,
        })
    }

    pub(crate) fn bytes(&self) -> &Arc<[u8]> {
        &self.bytes
    }

    /// Returns `true` when this compiled font declares variation axes (`fvar`).
    #[must_use]
    pub fn is_variable(&self) -> bool {
        !self.header.axes().is_empty()
    }

    /// Returns `true` when this compiled font is a static TTF or static OTF
    /// supported for editable import into a Shift project.
    #[must_use]
    pub fn is_static_editable(&self) -> bool {
        !self.is_variable() && !self.has_cff2
    }
}

impl FontSource for OpenTypeFont {
    fn directory(&self) -> &FontDirectory {
        &self.directory
    }

    fn glyph(&self, glyph: GlyphIndex) -> Result<ProjectedGlyph, FontReadError> {
        super::inputs::project_binary_glyph(self, glyph)
    }
}

impl FontImporter for OpenTypeFont {
    fn begin_import(&self) -> BackendResult<FontImport> {
        if !self.is_static_editable() {
            return Err(BackendError::load(
                self.directory.format,
                self.path.clone(),
                FormatBackendError::Binary(
                    "variable compiled fonts are view-only and cannot be imported as editable Shift projects yet"
                        .into(),
                ),
            ));
        }
        let (header, stream, report) =
            super::reader::stream_open_type_font(self).map_err(|source| {
                BackendError::load(self.directory.format, self.path.clone(), source)
            })?;
        Ok(FontImport::new(
            header,
            Box::new(stream),
            report,
            self.directory.format,
            self.path.clone(),
        ))
    }
}

fn binary_directory(
    path: &Path,
    font: &FontRef<'_>,
) -> Result<(FontDirectory, ShiftFont, Option<MajorMinor>, usize), FontReadError> {
    let format = format_from_font_ref(path, font)?;
    font.hmtx()
        .map_err(|error| malformed(path, format!("failed to read hmtx table: {error}")))?;
    let glyph_count = font
        .maxp()
        .map_err(|error| malformed(path, format!("failed to read maxp table: {error}")))?
        .num_glyphs() as usize;
    let mut unicodes = vec![Vec::new(); glyph_count];
    for (unicode, glyph_id) in font.charmap().mappings() {
        if let Some(values) = unicodes.get_mut(glyph_id.to_u32() as usize) {
            values.push(unicode);
        }
    }
    let names = font.glyph_names();
    let mut seen_names = BTreeSet::new();
    let mut duplicate_glyph_name_count = 0usize;
    let glyphs = unicodes
        .into_iter()
        .enumerate()
        .map(|(index, unicodes)| {
            let raw_id = GlyphId::new(u32::try_from(index)?);
            let raw_name = names
                .get(raw_id)
                .map_or_else(|| format!("gid{index}"), |name| name.to_string());
            let unique_name = disambiguate_glyph_name(
                raw_name,
                index,
                &mut seen_names,
                &mut duplicate_glyph_name_count,
            );
            Ok((unique_name, unicodes.into_boxed_slice()))
        })
        .collect::<Result<Vec<_>, FontReadError>>()?;
    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    // The typographic family (ID 16) when the font has one: a style outside
    // Regular, Italic, Bold and Bold Italic carries its weight in name ID 1
    // ("Foo SemiBold"), so ID 1 alone would make it a family of its own.
    let family_name = localized_string(font, StringId::TYPOGRAPHIC_FAMILY_NAME)
        .or_else(|| localized_string(font, StringId::FAMILY_NAME));
    let style_name = localized_string(font, StringId::SUBFAMILY_NAME);
    let mut header = ShiftFont::new();
    populate_header_metadata(font, &mut header, family_name, style_name.clone());
    header.metrics_mut().units_per_em = metrics.units_per_em as f64;

    let default_source_id = header
        .default_source_id()
        .expect("new font should have a default source");
    header
        .set_standard_metrics(
            default_source_id,
            StandardMetrics {
                ascender: Some(metrics.ascent as f64),
                descender: Some(metrics.descent as f64),
                cap_height: metrics.cap_height.map(|value| value as f64),
                x_height: metrics.x_height.map(|value| value as f64),
                baseline: None,
            },
        )
        .expect("new font should contain its default source");
    let default_source = header
        .source_mut(default_source_id)
        .expect("new font should contain its default source");
    default_source.set_name(style_name.unwrap_or_else(|| "Default".to_string()));
    default_source.set_line_gap(Some(metrics.leading as f64));
    if let Ok(post) = font.post() {
        default_source.set_italic_angle(Some(f64::from(post.italic_angle().to_f32())));
        default_source.set_underline_position(Some(f64::from(post.underline_position().to_i16())));
        default_source
            .set_underline_thickness(Some(f64::from(post.underline_thickness().to_i16())));
    }

    let mut axis_ids = Vec::new();
    let mut default_location = DesignLocation::new();
    for source_axis in font.axes().iter() {
        let mut axis = Axis::new(
            source_axis.tag().to_string(),
            localized_string(font, source_axis.name_id())
                .unwrap_or_else(|| source_axis.tag().to_string()),
            source_axis.min_value() as f64,
            source_axis.default_value() as f64,
            source_axis.max_value() as f64,
        );
        axis.set_hidden(source_axis.is_hidden());
        let axis_id = axis.id();
        default_location.set(axis_id, source_axis.default_value() as f64);
        header
            .add_axis(axis)
            .map_err(|error| malformed(path, error.to_string()))?;
        axis_ids.push(axis_id);
    }
    header
        .source_mut(default_source_id)
        .expect("new font should contain its default source")
        .set_location(default_location);

    let avar_version = match font.avar() {
        Ok(avar) if avar.version() == MajorMinor::VERSION_1_0 => {
            if avar.axis_count() as usize != axis_ids.len() {
                return Err(malformed(
                    path,
                    "avar axis count does not match fvar".into(),
                ));
            }
            let mappings = avar
                .axis_segment_maps()
                .iter()
                .enumerate()
                .map(|(index, mapping)| {
                    let mapping = mapping.map_err(|error| {
                        malformed(path, format!("failed to read avar segment map: {error}"))
                    })?;
                    let axis = &header.axes()[index];
                    let axis_id = axis_ids[index];
                    let minimum = axis.minimum();
                    let default = axis.default();
                    let maximum = axis.maximum();
                    let user_value = |normalized: f64| {
                        if normalized < 0.0 {
                            default + normalized * (default - minimum)
                        } else {
                            default + normalized * (maximum - default)
                        }
                    };
                    let mut values: Vec<(f64, f64)> = mapping
                        .axis_value_maps()
                        .iter()
                        .map(|value| {
                            (
                                user_value(f64::from(value.from_coordinate().to_f32())),
                                user_value(f64::from(value.to_coordinate().to_f32())),
                            )
                        })
                        .collect();
                    // Every segment map holds -1, 0, and 1. When the default
                    // is also the minimum or maximum, two of them name the
                    // same user value, which a mapping cannot repeat.
                    values.dedup_by(|(input, _), (previous, _)| input == previous);
                    let user_location = |value| Location::from([(axis_id, value)]);
                    Ok(AxisMapping::new(
                        format!("{} mapping", axis.name()),
                        vec![axis_id],
                        vec![axis_id],
                        values
                            .into_iter()
                            .map(|(input, output)| AxisMappingPoint {
                                description: None,
                                input: user_location(input),
                                output: user_location(output),
                            })
                            .collect(),
                    ))
                })
                .collect::<Result<Vec<_>, FontReadError>>()?;
            header
                .set_axis_mappings(mappings)
                .map_err(|error| malformed(path, error.to_string()))?;
            Some(avar.version())
        }
        Ok(avar) => Some(avar.version()),
        Err(ReadError::TableIsMissing(_)) => None,
        Err(error) => {
            return Err(malformed(
                path,
                format!("failed to read avar table: {error}"),
            ));
        }
    };

    let instances = font
        .named_instances()
        .iter()
        .enumerate()
        .map(|(index, instance)| {
            let location = ExternalLocation::from_map(
                axis_ids
                    .iter()
                    .copied()
                    .zip(instance.user_coords().map(|coordinate| coordinate as f64)),
            );
            NamedInstance::new(
                localized_string(font, instance.subfamily_name_id())
                    .unwrap_or_else(|| format!("Instance {}", index + 1)),
                location,
                instance
                    .postscript_name_id()
                    .and_then(|id| localized_string(font, id)),
            )
        })
        .collect();
    let (instances, _) = distinct_named_instances(instances);
    header
        .set_named_instances(instances)
        .map_err(|error| malformed(path, error.to_string()))?;

    let (directory, _) = FontDirectory::from_font(format, &header, glyphs)?;
    Ok((directory, header, avar_version, duplicate_glyph_name_count))
}

fn disambiguate_glyph_name(
    raw_name: String,
    index: usize,
    seen_names: &mut BTreeSet<String>,
    duplicate_count: &mut usize,
) -> String {
    if seen_names.insert(raw_name.clone()) {
        return raw_name;
    }
    *duplicate_count += 1;
    let base = format!("{raw_name}.gid{index}");
    if seen_names.insert(base.clone()) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if seen_names.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn populate_header_metadata(
    font: &FontRef<'_>,
    header: &mut ShiftFont,
    family_name: Option<String>,
    style_name: Option<String>,
) {
    let meta = header.metadata_mut();
    meta.family_name = family_name;
    meta.style_name = style_name;
    meta.copyright = localized_string(font, StringId::COPYRIGHT_NOTICE);
    meta.trademark = localized_string(font, StringId::TRADEMARK);
    meta.designer = localized_string(font, StringId::DESIGNER);
    meta.designer_url = localized_string(font, StringId::DESIGNER_URL);
    meta.manufacturer = localized_string(font, StringId::MANUFACTURER);
    meta.manufacturer_url = localized_string(font, StringId::VENDOR_URL);
    meta.license = localized_string(font, StringId::LICENSE_DESCRIPTION);
    meta.license_url = localized_string(font, StringId::LICENSE_URL);
    meta.description = localized_string(font, StringId::DESCRIPTION);
    if let Ok(head) = font.head() {
        let rev = head.font_revision().to_f32();
        let (major, minor) = parse_version_numbers(rev);
        meta.version_major = Some(major);
        meta.version_minor = Some(minor);
    }
}

fn parse_version_numbers(rev: f32) -> (i32, i32) {
    #[allow(clippy::cast_possible_truncation)]
    let major = rev.trunc() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let minor = ((rev - rev.trunc()).abs() * 1000.0).round() as i32;
    (major, minor)
}

fn format_from_font_ref(path: &Path, font: &FontRef<'_>) -> Result<FontFormat, FontReadError> {
    if font.glyf().is_ok() {
        return Ok(FontFormat::Ttf);
    }
    if font.cff().is_ok() || font.cff2().is_ok() {
        return Ok(FontFormat::Otf);
    }
    match FontFormat::of_path(path) {
        Some(format @ (FontFormat::Ttf | FontFormat::Otf)) => Ok(format),
        _ => Err(FontReadError::UnsupportedFormat {
            path: path.to_path_buf(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font_source::GlyphPointKind;
    use shift_font::test_support::fixtures;

    #[test]
    fn avar_on_an_axis_whose_default_is_its_minimum_imports_a_valid_mapping() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/editor/src/ui/assets/fonts/Inter-VariableFont.ttf");
        let font = OpenTypeFont::open(&path).unwrap();
        let axes = font.header.axes();
        let optical_size = axes.iter().find(|axis| axis.tag() == "opsz").unwrap();
        assert_eq!(optical_size.minimum(), optical_size.default());

        shift_text::shaper_font::to_ir_axes(axes, font.header.axis_mappings()).unwrap();
        let optical_size_mapping = font
            .header
            .axis_mappings()
            .iter()
            .find(|mapping| mapping.outputs() == [optical_size.id()])
            .unwrap();
        let inputs: Vec<f64> = optical_size_mapping
            .points()
            .iter()
            .filter_map(|point| point.input.get(optical_size.id()))
            .collect();
        assert_eq!(inputs, vec![14.0, 32.0]);
    }

    #[test]
    fn retained_true_type_projection_infers_smooth_points() {
        let font = OpenTypeFont::open(&fixtures::font("mutatorsans/MutatorSans.ttf")).unwrap();
        let glyph = font
            .directory()
            .glyphs
            .iter()
            .find(|glyph| glyph.name == "S")
            .expect("fixture should contain S");
        let projected = font.glyph(glyph.index).unwrap();

        assert!(
            projected
                .root
                .fallback
                .contours
                .iter()
                .flat_map(|contour| contour.points.iter())
                .any(|point| point.kind == GlyphPointKind::OnCurve && point.smooth)
        );
    }
}
