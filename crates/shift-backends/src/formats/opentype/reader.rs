use std::collections::{BTreeSet, HashMap};
use std::{path::Path, sync::Arc};

use crate::{
    ImportLoss, ImportLossKind, ImportReport, SourceIds,
    errors::{FormatBackendError, FormatBackendResult},
    font_source::{FontSource, OpenTypeFont, inferred_smooth_point_indices},
    import::{GlyphDirectoryEntry, GlyphStream, ImportBatchLimit, collect_streamed_font},
    kerning_import::{KerningImport, NamedKerningSide},
};
use rayon::prelude::*;
use shift_font::{
    Component, ComponentId, Contour, ContourId, DecomposedTransform, Font, Glyph,
    GlyphId as ShiftGlyphId, GlyphLayer, GlyphName, LayerId, PointId, PointType, SourceId,
    Transform,
};
use skrifa::{
    FontRef, MetadataProvider,
    outline::{DrawSettings, OutlineGlyphCollection, OutlinePen},
    prelude::{LocationRef, Size},
    raw::{
        TableProvider,
        tables::{
            glyf::{
                Anchor as GlyfAnchor, CompositeGlyphFlags, Glyf, Glyph as GlyfGlyph, PointFlags,
            },
            hmtx::Hmtx,
            kern::SubtableKind,
            loca::Loca,
            vmtx::Vmtx,
        },
        types::{GlyphId, Point as RawPoint},
    },
};

use super::inspect::{ComponentIssueKind, inspect_compiled_font_bytes};
use super::variable::{approximate_hypot, component_transform};

pub(super) fn read_font_file(path: &str) -> FormatBackendResult<Font> {
    let (header, mut stream) = stream_font_file(path)?;
    collect_streamed_font(header, &mut stream)
}

struct ShiftPen {
    glyph_id: u32,
    next_contour_index: usize,
    next_point_index: usize,
    contours: Vec<Contour>,
}

impl ShiftPen {
    fn new(glyph_id: GlyphId) -> Self {
        Self {
            glyph_id: glyph_id.to_u32(),
            next_contour_index: 0,
            next_point_index: 0,
            contours: Vec::new(),
        }
    }

    fn next_contour_id(&mut self) -> ContourId {
        let index = self.next_contour_index;
        self.next_contour_index += 1;
        ContourId::from_raw(format!("b{:x}_{index:x}", self.glyph_id))
    }

    fn next_point_id(&mut self) -> PointId {
        let index = self.next_point_index;
        self.next_point_index += 1;
        PointId::from_raw(format!("b{:x}_{index:x}", self.glyph_id))
    }

    /// Returns the contour currently being built.
    /// Panics if called before `move_to` — skrifa guarantees `move_to` is called first.
    fn current_contour(&mut self) -> &mut Contour {
        self.contours
            .last_mut()
            .expect("move_to must be called before other pen methods")
    }

    pub(crate) fn contours(self) -> Vec<Contour> {
        self.contours
    }
}

impl OutlinePen for ShiftPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let contour_id = self.next_contour_id();
        self.contours.push(Contour::with_id(contour_id));
        let point_id = self.next_point_id();
        self.current_contour().add_point_with_id(
            point_id,
            x as f64,
            y as f64,
            PointType::OnCurve,
            false,
        );
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let point_id = self.next_point_id();
        self.current_contour().add_point_with_id(
            point_id,
            x as f64,
            y as f64,
            PointType::OnCurve,
            false,
        );
    }

    /// Preserves the source quadratic as one control and one qcurve endpoint.
    /// The canonical layer codec and wire retain this distinction so clients
    /// can edit quadratic segments without cubic expansion.
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let control_id = self.next_point_id();
        let endpoint_id = self.next_point_id();
        let contour = self.current_contour();
        contour.add_point_with_id(
            control_id,
            cx0 as f64,
            cy0 as f64,
            PointType::OffCurve,
            false,
        );
        contour.add_point_with_id(endpoint_id, x as f64, y as f64, PointType::QCurve, false);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let control_0_id = self.next_point_id();
        let control_1_id = self.next_point_id();
        let endpoint_id = self.next_point_id();
        let contour = self.current_contour();
        contour.add_point_with_id(
            control_0_id,
            cx0 as f64,
            cy0 as f64,
            PointType::OffCurve,
            false,
        );
        contour.add_point_with_id(
            control_1_id,
            cx1 as f64,
            cy1 as f64,
            PointType::OffCurve,
            false,
        );
        contour.add_point_with_id(endpoint_id, x as f64, y as f64, PointType::OnCurve, false);
    }

    /// Closes the current contour. skrifa ends contours whose final segment
    /// is a curve with an explicit on-curve at the start point; closing a
    /// contour in the IR already implies returning to the first point, so
    /// that duplicate is dropped to avoid a degenerate zero-length segment.
    fn close(&mut self) {
        if let Some(contour) = self.contours.last_mut() {
            if contour.len() > 1 {
                let first = contour.first_point().expect("contour is non-empty");
                let last = contour.last_point().expect("contour is non-empty");
                if last.is_on_curve() && last.x() == first.x() && last.y() == first.y() {
                    let closes_quadratic = last.point_type() == PointType::QCurve;
                    contour.points_mut().pop();
                    if closes_quadratic {
                        contour.points_mut()[0].set_point_type(PointType::QCurve);
                    }
                }
            }
            contour.close();
        }
    }
}

fn detect_smooth_points(contours: &mut [Contour]) {
    for contour in contours {
        let smooth = inferred_smooth_point_indices(
            contour.points(),
            contour.is_closed(),
            |point| (point.x(), point.y()),
            shift_font::Point::is_on_curve,
        );
        for index in smooth {
            contour
                .get_point_at_mut(index)
                .expect("smooth point index came from this contour")
                .set_smooth(true);
        }
    }
}

#[derive(Clone)]
struct BinaryGlyphRecord {
    raw_id: GlyphId,
    shift_id: ShiftGlyphId,
    name: GlyphName,
    unicodes: Vec<u32>,
}

pub(crate) struct BinaryGlyphStream {
    bytes: Arc<[u8]>,
    source_id: SourceId,
    glyphs: Vec<BinaryGlyphRecord>,
    next_glyph: usize,
}

pub(crate) fn stream_font_file(path: &str) -> FormatBackendResult<(Font, BinaryGlyphStream)> {
    let (header, stream, _report) = stream_font_file_with_report(path)?;
    Ok((header, stream))
}

pub(crate) fn stream_font_file_with_report(
    path: &str,
) -> FormatBackendResult<(Font, BinaryGlyphStream, ImportReport)> {
    let retained = OpenTypeFont::open(Path::new(path))
        .map_err(|error| FormatBackendError::Binary(error.to_string()))?;
    stream_open_type_font(&retained)
}

pub(crate) fn stream_open_type_font(
    retained: &OpenTypeFont,
) -> FormatBackendResult<(Font, BinaryGlyphStream, ImportReport)> {
    let mut header = retained.header.clone();
    let source_id = header.default_source_id().ok_or_else(|| {
        FormatBackendError::Binary("binary font header is missing its default source".into())
    })?;
    let glyphs: Vec<BinaryGlyphRecord> = retained
        .directory()
        .glyphs
        .iter()
        .map(|glyph| BinaryGlyphRecord {
            raw_id: GlyphId::new(glyph.index.to_u32()),
            // Compiled fonts carry stable glyph order but no Shift IDs, so
            // deterministic GID-derived identities make re-import repeatable.
            // These identities are minted only when authored import begins.
            shift_id: ShiftGlyphId::from_raw(format!("binary{}", glyph.index.to_u32())),
            name: GlyphName::from(glyph.name.clone()),
            unicodes: glyph.unicodes.to_vec(),
        })
        .collect();

    let mut report = build_import_report(retained);
    import_legacy_kern(retained, source_id, &glyphs, &mut header, &mut report);

    Ok((
        header,
        BinaryGlyphStream {
            bytes: Arc::clone(retained.bytes()),
            source_id,
            glyphs,
            next_glyph: 0,
        },
        report,
    ))
}

fn build_import_report(retained: &OpenTypeFont) -> ImportReport {
    let mut report = ImportReport::default();
    let inspection = inspect_compiled_font_bytes(retained.bytes(), &retained.path);

    if retained.duplicate_glyph_name_count > 0 {
        report.losses.push(ImportLoss {
            kind: ImportLossKind::Converted,
            message: format!(
                "{} duplicate glyph name(s) were disambiguated with `.gidN` suffixes.",
                retained.duplicate_glyph_name_count
            ),
        });
    }
    if !inspection.tables.layout_tables.is_empty() {
        report.losses.push(ImportLoss {
            kind: ImportLossKind::Omitted,
            message: format!(
                "OpenType layout tables ({}) are not decompiled into editable FEA.",
                inspection.tables.layout_tables.join(", ")
            ),
        });
    }
    if !inspection.tables.hinting_tables.is_empty() || inspection.tables.hinted_glyph_count > 0 {
        report.losses.push(ImportLoss {
            kind: ImportLossKind::Omitted,
            message: format!(
                "Hinting instructions ({} hinted glyph(s)) are omitted during outline import.",
                inspection.tables.hinted_glyph_count
            ),
        });
    }
    if !inspection.tables.color_tables.is_empty() {
        report.losses.push(ImportLoss {
            kind: ImportLossKind::Omitted,
            message: format!(
                "Color font tables ({}) are not imported.",
                inspection.tables.color_tables.join(", ")
            ),
        });
    }
    if inspection.components.invalid_ref_count > 0 {
        report.losses.push(ImportLoss {
            kind: ImportLossKind::Omitted,
            message: format!(
                "{} composite component reference(s) targeted out-of-range glyph IDs and were omitted.",
                inspection.components.invalid_ref_count
            ),
        });
    }
    if inspection.components.point_matched_component_count > 0 {
        report.losses.push(ImportLoss {
            kind: ImportLossKind::Converted,
            message: format!(
                "{} point-matched TrueType component anchor(s) were resolved into static (x, y) translations.",
                inspection.components.point_matched_component_count
            ),
        });
    }
    let approx_count = inspection
        .components
        .issues
        .iter()
        .filter(|issue| {
            matches!(
                issue.kind,
                ComponentIssueKind::ApproximateTransform | ComponentIssueKind::SingularTransform
            )
        })
        .count();
    if approx_count > 0 {
        report.losses.push(ImportLoss {
            kind: ImportLossKind::Approximated,
            message: format!(
                "{approx_count} component transform(s) could not be decomposed losslessly into Shift's affine decomposition."
            ),
        });
    }

    report
}

fn import_legacy_kern(
    retained: &OpenTypeFont,
    source_id: SourceId,
    glyphs: &[BinaryGlyphRecord],
    header: &mut Font,
    report: &mut ImportReport,
) {
    let Ok(font) = FontRef::new(retained.bytes()) else {
        return;
    };
    let Ok(kern) = font.kern() else {
        return;
    };
    let glyph_ids: HashMap<String, ShiftGlyphId> = glyphs
        .iter()
        .map(|record| (record.name.as_str().to_string(), record.shift_id))
        .collect();
    let source_ids = SourceIds::for_path(&retained.path);
    let mut import = KerningImport::new(&glyph_ids, &source_ids);
    let mut imported_any = false;

    for subtable in kern.subtables().flatten() {
        if !subtable.is_horizontal() || subtable.is_cross_stream() {
            continue;
        }
        if let Ok(SubtableKind::Format0(format0)) = subtable.kind() {
            for pair in format0.pairs() {
                let left = pair.left().to_u16() as usize;
                let right = pair.right().to_u16() as usize;
                let value = f64::from(pair.value());
                if let (Some(left_rec), Some(right_rec)) = (glyphs.get(left), glyphs.get(right)) {
                    import.add_pair(
                        source_id,
                        NamedKerningSide::Glyph(left_rec.name.as_str()),
                        NamedKerningSide::Glyph(right_rec.name.as_str()),
                        value,
                    );
                    imported_any = true;
                }
            }
        }
    }

    if imported_any {
        *header.kerning_mut() = import.finish(report);
    }
}

impl GlyphStream for BinaryGlyphStream {
    fn directory(&self) -> Vec<GlyphDirectoryEntry> {
        self.glyphs
            .iter()
            .map(|glyph| GlyphDirectoryEntry {
                glyph_id: glyph.shift_id,
                name: glyph.name.clone(),
            })
            .collect()
    }

    fn glyph_count(&self) -> usize {
        self.glyphs.len()
    }

    fn next_batch(&mut self, limit: ImportBatchLimit) -> FormatBackendResult<Vec<Glyph>> {
        if self.next_glyph == self.glyphs.len() {
            return Ok(Vec::new());
        }

        let batch_glyphs = limit.max_glyphs().min(limit.max_layers());
        let end = self
            .next_glyph
            .saturating_add(batch_glyphs)
            .min(self.glyphs.len());
        let font = FontRef::new(self.bytes.as_ref()).map_err(|error| {
            FormatBackendError::Binary(format!("failed to reopen retained font: {error}"))
        })?;
        let hmtx = font.hmtx().map_err(|error| {
            FormatBackendError::Binary(format!("failed to read hmtx table: {error}"))
        })?;
        let vmtx = font.vmtx().ok();
        let glyf_tables = font.loca(None).ok().zip(font.glyf().ok());
        let outlines = font.outline_glyphs();
        let source_id = self.source_id;
        let all_glyphs = &self.glyphs;
        let glyphs = self.glyphs[self.next_glyph..end]
            .par_iter()
            .map(|record| {
                glyph_from_skrifa(
                    &hmtx,
                    vmtx.as_ref(),
                    glyf_tables.as_ref(),
                    &outlines,
                    all_glyphs,
                    source_id,
                    record,
                )
            })
            .collect::<FormatBackendResult<Vec<_>>>()?;
        self.next_glyph = end;
        Ok(glyphs)
    }
}

fn glyph_from_skrifa(
    hmtx: &Hmtx<'_>,
    vmtx: Option<&Vmtx<'_>>,
    glyf_tables: Option<&(Loca<'_>, Glyf<'_>)>,
    outlines: &OutlineGlyphCollection<'_>,
    all_glyphs: &[BinaryGlyphRecord],
    source_id: SourceId,
    record: &BinaryGlyphRecord,
) -> FormatBackendResult<Glyph> {
    let advance_width = hmtx.advance(record.raw_id).ok_or_else(|| {
        FormatBackendError::Binary(format!("missing advance width for glyph {}", record.raw_id))
    })?;
    let mut layer = GlyphLayer::with_width(
        LayerId::from_raw(format!("binary{}", record.raw_id.to_u32())),
        source_id,
        f64::from(advance_width),
    );
    if let Some(vmtx) = vmtx
        && let Some(advance_height) = vmtx.advance(record.raw_id)
    {
        layer.set_height(Some(f64::from(advance_height)));
    }

    if let Some((loca, glyf)) = glyf_tables {
        match loca.get_glyf(record.raw_id, glyf) {
            Ok(Some(GlyfGlyph::Composite(composite))) => {
                import_composite_components(
                    &composite,
                    loca,
                    glyf,
                    all_glyphs,
                    record.raw_id,
                    &mut layer,
                );
            }
            Ok(Some(GlyfGlyph::Simple(_))) => {
                draw_outline_into_layer(outlines, record.raw_id, &mut layer)?;
            }
            Ok(None) => {
                // Empty/whitespace glyph: keep empty layer with its advance width.
            }
            Err(error) => {
                return Err(FormatBackendError::Binary(format!(
                    "failed to read glyf entry for glyph {}: {error}",
                    record.raw_id
                )));
            }
        }
    } else {
        draw_outline_into_layer(outlines, record.raw_id, &mut layer)?;
    }

    let mut glyph = Glyph::with_id(record.shift_id, record.name.clone());
    glyph.set_unicodes(record.unicodes.clone());
    glyph.set_layer(layer);
    Ok(glyph)
}

fn draw_outline_into_layer(
    outlines: &OutlineGlyphCollection<'_>,
    raw_id: GlyphId,
    layer: &mut GlyphLayer,
) -> FormatBackendResult<()> {
    if let Some(outline) = outlines.get(raw_id) {
        let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
        let mut pen = ShiftPen::new(raw_id);
        outline.draw(settings, &mut pen).map_err(|error| {
            FormatBackendError::Binary(format!(
                "failed to draw outline for glyph {raw_id}: {error}"
            ))
        })?;
        let mut contours = pen.contours();
        detect_smooth_points(&mut contours);
        for contour in contours {
            layer.add_contour(contour);
        }
    }
    Ok(())
}

fn import_composite_components(
    composite: &skrifa::raw::tables::glyf::CompositeGlyph<'_>,
    loca: &Loca<'_>,
    glyf: &Glyf<'_>,
    all_glyphs: &[BinaryGlyphRecord],
    parent_gid: GlyphId,
    layer: &mut GlyphLayer,
) {
    let mut accumulated_points: Option<Vec<(f64, f64)>> = None;

    for (component_index, component) in composite.components().enumerate() {
        let base_index = component.glyph.to_u32() as usize;
        let Some(base_record) = all_glyphs.get(base_index) else {
            // Invalid out-of-range GID is already recorded in ImportReport & inspection.
            continue;
        };

        let linear = component_transform(&component);
        let (dx, dy) = match component.anchor {
            GlyfAnchor::Offset { x, y } => {
                let mut tx = f64::from(x);
                let mut ty = f64::from(y);
                if component
                    .flags
                    .contains(CompositeGlyphFlags::SCALED_COMPONENT_OFFSET)
                    && !component
                        .flags
                        .contains(CompositeGlyphFlags::UNSCALED_COMPONENT_OFFSET)
                {
                    tx *= approximate_hypot(linear.xx, linear.xy);
                    ty *= approximate_hypot(linear.yy, linear.yx);
                }
                (tx, ty)
            }
            GlyfAnchor::Point {
                base: base_pt_idx,
                component: comp_pt_idx,
            } => {
                let acc = accumulated_points.get_or_insert_with(|| {
                    collect_composite_points_prefix(
                        composite,
                        component_index,
                        loca,
                        glyf,
                        parent_gid,
                    )
                });
                let mut visited = BTreeSet::new();
                visited.insert(parent_gid.to_u32());
                let child_points = collect_glyf_points(component.glyph, loca, glyf, &mut visited);
                let base_pt = acc.get(base_pt_idx as usize).copied();
                let comp_pt = child_points
                    .get(comp_pt_idx as usize)
                    .copied()
                    .map(|(px, py)| apply_linear(linear, px, py));
                match (base_pt, comp_pt) {
                    (Some((bx, by)), Some((cx, cy))) => (bx - cx, by - cy),
                    _ => (0.0, 0.0),
                }
            }
        };

        let transform = Transform {
            xx: linear.xx,
            xy: linear.xy,
            yx: linear.yx,
            yy: linear.yy,
            dx,
            dy,
        };
        if let Some(acc) = &mut accumulated_points {
            let mut visited = BTreeSet::new();
            visited.insert(parent_gid.to_u32());
            let child_points = collect_glyf_points(component.glyph, loca, glyf, &mut visited);
            acc.extend(
                child_points
                    .into_iter()
                    .map(|(px, py)| apply_affine(transform, px, py)),
            );
        }

        let comp_id =
            ComponentId::from_raw(format!("b{:x}_c{:x}", parent_gid.to_u32(), component_index));
        let shift_component = Component::with_id(
            comp_id,
            base_record.shift_id,
            base_record.name.clone(),
            DecomposedTransform::from_matrix(&transform),
        );
        layer.add_component(shift_component);
    }
}

fn collect_composite_points_prefix(
    composite: &skrifa::raw::tables::glyf::CompositeGlyph<'_>,
    limit_index: usize,
    loca: &Loca<'_>,
    glyf: &Glyf<'_>,
    parent_gid: GlyphId,
) -> Vec<(f64, f64)> {
    let mut points = Vec::new();
    for component in composite.components().take(limit_index) {
        let linear = component_transform(&component);
        let mut visited = BTreeSet::new();
        visited.insert(parent_gid.to_u32());
        let child_points = collect_glyf_points(component.glyph, loca, glyf, &mut visited);
        let (dx, dy) = match component.anchor {
            GlyfAnchor::Offset { x, y } => {
                let mut tx = f64::from(x);
                let mut ty = f64::from(y);
                if component
                    .flags
                    .contains(CompositeGlyphFlags::SCALED_COMPONENT_OFFSET)
                    && !component
                        .flags
                        .contains(CompositeGlyphFlags::UNSCALED_COMPONENT_OFFSET)
                {
                    tx *= approximate_hypot(linear.xx, linear.xy);
                    ty *= approximate_hypot(linear.yy, linear.yx);
                }
                (tx, ty)
            }
            GlyfAnchor::Point {
                base: base_pt_idx,
                component: comp_pt_idx,
            } => {
                let base_pt = points.get(base_pt_idx as usize).copied();
                let comp_pt = child_points
                    .get(comp_pt_idx as usize)
                    .copied()
                    .map(|(px, py)| apply_linear(linear, px, py));
                match (base_pt, comp_pt) {
                    (Some((bx, by)), Some((cx, cy))) => (bx - cx, by - cy),
                    _ => (0.0, 0.0),
                }
            }
        };
        let transform = Transform {
            xx: linear.xx,
            xy: linear.xy,
            yx: linear.yx,
            yy: linear.yy,
            dx,
            dy,
        };
        points.extend(
            child_points
                .into_iter()
                .map(|(px, py)| apply_affine(transform, px, py)),
        );
    }
    points
}

fn collect_glyf_points(
    gid: GlyphId,
    loca: &Loca<'_>,
    glyf: &Glyf<'_>,
    visited: &mut BTreeSet<u32>,
) -> Vec<(f64, f64)> {
    if !visited.insert(gid.to_u32()) {
        return Vec::new();
    }
    let result = match loca.get_glyf(gid, glyf) {
        Ok(Some(GlyfGlyph::Simple(simple))) => {
            let count = simple.num_points();
            let mut raw_points = vec![RawPoint::<i32>::default(); count];
            let mut flags = vec![PointFlags::default(); count];
            if simple.read_points_fast(&mut raw_points, &mut flags).is_ok() {
                raw_points
                    .into_iter()
                    .map(|pt| (f64::from(pt.x), f64::from(pt.y)))
                    .collect()
            } else {
                Vec::new()
            }
        }
        Ok(Some(GlyfGlyph::Composite(composite))) => {
            let mut points = Vec::new();
            for component in composite.components() {
                let linear = component_transform(&component);
                let child_points = collect_glyf_points(component.glyph, loca, glyf, visited);
                let (dx, dy) = match component.anchor {
                    GlyfAnchor::Offset { x, y } => {
                        let mut tx = f64::from(x);
                        let mut ty = f64::from(y);
                        if component
                            .flags
                            .contains(CompositeGlyphFlags::SCALED_COMPONENT_OFFSET)
                            && !component
                                .flags
                                .contains(CompositeGlyphFlags::UNSCALED_COMPONENT_OFFSET)
                        {
                            tx *= approximate_hypot(linear.xx, linear.xy);
                            ty *= approximate_hypot(linear.yy, linear.yx);
                        }
                        (tx, ty)
                    }
                    GlyfAnchor::Point {
                        base: base_pt_idx,
                        component: comp_pt_idx,
                    } => {
                        let base_pt = points.get(base_pt_idx as usize).copied();
                        let comp_pt = child_points
                            .get(comp_pt_idx as usize)
                            .copied()
                            .map(|(px, py)| apply_linear(linear, px, py));
                        match (base_pt, comp_pt) {
                            (Some((bx, by)), Some((cx, cy))) => (bx - cx, by - cy),
                            _ => (0.0, 0.0),
                        }
                    }
                };
                let transform = Transform {
                    xx: linear.xx,
                    xy: linear.xy,
                    yx: linear.yx,
                    yy: linear.yy,
                    dx,
                    dy,
                };
                points.extend(
                    child_points
                        .into_iter()
                        .map(|(px, py)| apply_affine(transform, px, py)),
                );
            }
            points
        }
        _ => Vec::new(),
    };
    visited.remove(&gid.to_u32());
    result
}

fn apply_linear(transform: Transform, x: f64, y: f64) -> (f64, f64) {
    (
        transform.xx * x + transform.xy * y,
        transform.yx * x + transform.yy * y,
    )
}

fn apply_affine(transform: Transform, x: f64, y: f64) -> (f64, f64) {
    (
        transform.xx * x + transform.xy * y + transform.dx,
        transform.yx * x + transform.yy * y + transform.dy,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font_source::geometry::SMOOTH_ANGLE_TOLERANCE;
    use shift_font::test_support::fixtures;
    use shift_font::{CurveSegment, StandardMetrics};
    use skrifa::outline::pen::PathElement;

    #[test]
    fn canonical_retained_directory_matches_authored_header_metadata() {
        let retained = OpenTypeFont::open(&fixtures::mutatorsans_ttf()).unwrap();
        let directory = retained.directory();
        let header = retained.header.clone();
        let default_source_id = header.default_source_id().unwrap();
        let default_source = header
            .source(default_source_id)
            .expect("authored header should contain its default source");

        assert_eq!(header.metadata().family_name, directory.family_name);
        assert_eq!(header.metadata().style_name, directory.style_name);
        assert_eq!(
            header.metrics().units_per_em,
            directory.metrics.units_per_em
        );
        assert_eq!(header.axes().len(), directory.axes.len());
        assert_eq!(header.named_instances().len(), directory.instances.len());
        assert_eq!(default_source.line_gap(), Some(directory.metrics.line_gap));
        let metrics = StandardMetrics::of(default_source, header.metric_definitions());
        assert_eq!(metrics.ascender, Some(directory.metrics.ascender));
        assert_eq!(metrics.descender, Some(directory.metrics.descender));
        assert_eq!(metrics.cap_height, directory.metrics.cap_height);
        assert_eq!(metrics.x_height, directory.metrics.x_height);
    }

    fn point_types(contour: &Contour) -> Vec<PointType> {
        contour
            .points()
            .iter()
            .map(shift_font::Point::point_type)
            .collect()
    }

    fn deterministic_pen_contours() -> Vec<Contour> {
        let mut pen = ShiftPen::new(GlyphId::new(0x2a));
        pen.move_to(0.0, 0.0);
        pen.line_to(100.0, 0.0);
        pen.quad_to(100.0, 100.0, 0.0, 0.0);
        pen.close();
        pen.move_to(10.0, 20.0);
        pen.contours()
    }

    #[test]
    fn binary_pen_mints_deterministic_positional_ids() {
        let contours = deterministic_pen_contours();
        assert_eq!(contours, deterministic_pen_contours());
        assert_eq!(contours[0].id().as_str(), "contour_b2a_0");
        assert_eq!(contours[1].id().as_str(), "contour_b2a_1");
        assert_eq!(contours[0].points()[0].id().as_str(), "point_b2a_0");
        assert_eq!(contours[0].points()[1].id().as_str(), "point_b2a_1");
        assert_eq!(contours[0].points()[2].id().as_str(), "point_b2a_2");
        assert_eq!(
            contours[1].points()[0].id().as_str(),
            "point_b2a_4",
            "the removed closing endpoint keeps its consumed positional index"
        );
    }

    #[test]
    fn quad_preserves_control_and_endpoint() {
        let mut pen = ShiftPen::new(GlyphId::new(0x2a));
        pen.move_to(10.0, 20.0);
        pen.quad_to(50.0, 90.0, 100.0, 20.0);

        let contours = pen.contours();
        let points = contours[0].points();
        assert_eq!(
            point_types(&contours[0]),
            vec![PointType::OnCurve, PointType::OffCurve, PointType::QCurve]
        );
        assert_eq!((points[1].x(), points[1].y()), (50.0, 90.0));
        assert_eq!((points[2].x(), points[2].y()), (100.0, 20.0));
    }

    #[test]
    fn close_drops_duplicate_start_point_from_closing_curve() {
        let mut pen = ShiftPen::new(GlyphId::new(0x2a));
        pen.move_to(0.0, 0.0);
        pen.line_to(100.0, 0.0);
        pen.quad_to(100.0, 100.0, 0.0, 0.0);
        pen.close();

        let contours = pen.contours();
        let contour = &contours[0];
        assert!(contour.is_closed());
        assert_eq!(
            point_types(contour),
            vec![PointType::QCurve, PointType::OnCurve, PointType::OffCurve],
            "closing qcurve endpoint should move to the wrapped start point"
        );
    }

    #[test]
    fn close_keeps_distinct_last_point() {
        let mut pen = ShiftPen::new(GlyphId::new(0x2a));
        pen.move_to(0.0, 0.0);
        pen.line_to(100.0, 0.0);
        pen.line_to(100.0, 100.0);
        pen.close();

        let contours = pen.contours();
        assert!(contours[0].is_closed());
        assert_eq!(contours[0].len(), 3);
    }

    #[test]
    fn line_after_quad_composes() {
        let mut pen = ShiftPen::new(GlyphId::new(0x2a));
        pen.move_to(0.0, 0.0);
        pen.quad_to(50.0, 100.0, 100.0, 0.0);
        pen.line_to(200.0, 0.0);
        pen.close();

        let contours = pen.contours();
        assert_eq!(
            point_types(&contours[0]),
            vec![
                PointType::OnCurve,
                PointType::OffCurve,
                PointType::QCurve,
                PointType::OnCurve
            ]
        );
    }

    #[test]
    fn imported_quadratics_match_source_segments() {
        let path = fixtures::mutatorsans_ttf();
        let bytes = std::fs::read(&path).expect("MutatorSans.ttf fixture should exist");
        let font_ref = FontRef::new(&bytes).unwrap();

        let glyph_id = font_ref
            .charmap()
            .map('O')
            .expect("MutatorSans should map 'O'");
        let mut elements: Vec<PathElement> = Vec::new();
        font_ref
            .outline_glyphs()
            .get(glyph_id)
            .unwrap()
            .draw(
                DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                &mut elements,
            )
            .unwrap();

        let font = read_font_file(path.to_str().unwrap()).unwrap();
        let glyph = font
            .glyphs_by_unicode('O' as u32)
            .next()
            .expect("imported font should contain 'O'");
        let layer = glyph
            .layers()
            .values()
            .next()
            .expect("glyph should have a layer");

        let quadratics = layer
            .contours_iter()
            .flat_map(|contour| contour.segments())
            .filter_map(|segment| match segment {
                CurveSegment::Quad(start, control, end) => Some([
                    (start.x(), start.y()),
                    (control.x(), control.y()),
                    (end.x(), end.y()),
                ]),
                CurveSegment::Line(..) | CurveSegment::Cubic(..) => None,
            })
            .collect::<Vec<_>>();

        let mut current = (0.0, 0.0);
        let mut quads_checked = 0;
        for element in elements {
            match element {
                PathElement::MoveTo { x, y }
                | PathElement::LineTo { x, y }
                | PathElement::CurveTo { x, y, .. } => {
                    current = (x as f64, y as f64);
                }
                PathElement::QuadTo { cx0, cy0, x, y } => {
                    let expected = [current, (cx0 as f64, cy0 as f64), (x as f64, y as f64)];
                    assert!(
                        quadratics.contains(&expected),
                        "missing imported quadratic {expected:?}"
                    );
                    quads_checked += 1;
                    current = expected[2];
                }
                PathElement::Close => {}
            }
        }
        assert!(
            quads_checked > 0,
            "MutatorSans.ttf 'O' should contain quadratic segments"
        );
    }

    fn make_closed_contour(points: Vec<(f64, f64, PointType)>) -> Contour {
        let mut contour = Contour::new();
        for (x, y, pt) in points {
            contour.add_point(x, y, pt, false);
        }
        contour.close();
        contour
    }

    #[test]
    fn smooth_point_with_collinear_handles() {
        let mut contours = vec![make_closed_contour(vec![
            (0.0, 0.0, PointType::OffCurve),
            (100.0, 0.0, PointType::OnCurve),
            (200.0, 0.0, PointType::OffCurve),
            (300.0, 100.0, PointType::OnCurve),
        ])];

        detect_smooth_points(&mut contours);

        let contour = &contours[0];
        assert!(
            contour.get_point_at(1).unwrap().is_smooth(),
            "on-curve point with collinear handles should be smooth"
        );
    }

    #[test]
    fn corner_point_not_smooth() {
        let mut contours = vec![make_closed_contour(vec![
            (0.0, 100.0, PointType::OffCurve),
            (100.0, 0.0, PointType::OnCurve),
            (200.0, 100.0, PointType::OffCurve),
            (300.0, 0.0, PointType::OnCurve),
        ])];

        detect_smooth_points(&mut contours);

        let contour = &contours[0];
        assert!(
            !contour.get_point_at(1).unwrap().is_smooth(),
            "on-curve point with angled handles should not be smooth"
        );
    }

    #[test]
    fn line_segment_not_marked_smooth() {
        let mut contours = vec![make_closed_contour(vec![
            (0.0, 0.0, PointType::OnCurve),
            (100.0, 0.0, PointType::OnCurve),
            (100.0, 100.0, PointType::OnCurve),
            (0.0, 100.0, PointType::OnCurve),
        ])];

        detect_smooth_points(&mut contours);

        let contour = &contours[0];
        for i in 0..4 {
            assert!(
                !contour.get_point_at(i).unwrap().is_smooth(),
                "point {i} should not be smooth (line segment)"
            );
        }
    }

    #[test]
    fn off_curve_points_never_smooth() {
        let mut contours = vec![make_closed_contour(vec![
            (0.0, 0.0, PointType::OffCurve),
            (100.0, 0.0, PointType::OnCurve),
            (200.0, 0.0, PointType::OffCurve),
            (300.0, 100.0, PointType::OnCurve),
        ])];

        detect_smooth_points(&mut contours);

        let contour = &contours[0];
        assert!(
            !contour.get_point_at(0).unwrap().is_smooth(),
            "off-curve points should never be smooth"
        );
        assert!(
            !contour.get_point_at(2).unwrap().is_smooth(),
            "off-curve points should never be smooth"
        );
    }

    #[test]
    fn smooth_within_tolerance() {
        let small_angle = SMOOTH_ANGLE_TOLERANCE / 2.0;
        let offset = 100.0 * small_angle.sin();

        let mut contours = vec![make_closed_contour(vec![
            (-100.0, 0.0, PointType::OffCurve),
            (0.0, 0.0, PointType::OnCurve),
            (100.0, offset, PointType::OffCurve),
            (200.0, 100.0, PointType::OnCurve),
        ])];

        detect_smooth_points(&mut contours);

        let contour = &contours[0];
        assert!(
            contour.get_point_at(1).unwrap().is_smooth(),
            "point with angle within tolerance should be smooth"
        );
    }

    #[test]
    fn not_smooth_outside_tolerance() {
        let large_angle = SMOOTH_ANGLE_TOLERANCE * 2.0;
        let offset = 100.0 * large_angle.sin();

        let mut contours = vec![make_closed_contour(vec![
            (-100.0, 0.0, PointType::OffCurve),
            (0.0, 0.0, PointType::OnCurve),
            (100.0, offset, PointType::OffCurve),
            (200.0, 100.0, PointType::OnCurve),
        ])];

        detect_smooth_points(&mut contours);

        let contour = &contours[0];
        assert!(
            !contour.get_point_at(1).unwrap().is_smooth(),
            "point with angle outside tolerance should not be smooth"
        );
    }

    #[test]
    fn contour_too_small_ignored() {
        let mut contours = vec![{
            let mut c = Contour::new();
            c.add_point(0.0, 0.0, PointType::OnCurve, false);
            c.add_point(100.0, 0.0, PointType::OnCurve, false);
            c.close();
            c
        }];

        detect_smooth_points(&mut contours);

        assert!(
            !contours[0].get_point_at(0).unwrap().is_smooth(),
            "contours with less than 3 points should be skipped"
        );
    }

    #[test]
    fn open_contour_endpoints_not_smooth() {
        let mut contours = vec![{
            let mut c = Contour::new();
            c.add_point(0.0, 0.0, PointType::OffCurve, false);
            c.add_point(100.0, 0.0, PointType::OnCurve, false);
            c.add_point(200.0, 0.0, PointType::OffCurve, false);
            c
        }];

        detect_smooth_points(&mut contours);

        let contour = &contours[0];
        assert!(
            contour.get_point_at(1).unwrap().is_smooth(),
            "middle point of open contour should be smooth if collinear"
        );
    }

    #[test]
    fn mixed_curve_and_line_segments() {
        let mut contours = vec![make_closed_contour(vec![
            (0.0, 0.0, PointType::OnCurve),
            (50.0, 50.0, PointType::OffCurve),
            (100.0, 100.0, PointType::OnCurve),
            (200.0, 100.0, PointType::OnCurve),
        ])];

        detect_smooth_points(&mut contours);

        let contour = &contours[0];
        assert!(
            !contour.get_point_at(2).unwrap().is_smooth(),
            "on-curve point between curve and line should not be smooth (both neighbors on-curve check)"
        );
    }
}
