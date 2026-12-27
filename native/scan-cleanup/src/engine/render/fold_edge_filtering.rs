//! Acquisition rails on full pages and foreign fragments at a spread's fold.

use super::*;
use crate::engine::edge_band::rail_removal_optional;

pub(crate) struct Input<'a> {
    pub binary: Cow<'a, BinaryImage>,
    pub spread_source: Option<&'a GrayImage>,
    pub picture_mask: Option<&'a BinaryImage>,
    pub text_mask: Option<&'a BinaryImage>,
    pub text_vicinity_mask: Option<&'a BinaryImage>,
    pub acquisition_edge_mask: Option<&'a BinaryImage>,
    pub manual_protected_mask: Option<&'a BinaryImage>,
    pub half: PageHalf,
    pub split: &'a SplitResult,
    pub region: Rect,
    pub render_plan: &'a ComposedRenderPlan,
    pub source_content_box: Option<Rect>,
    pub blank_leaf: bool,
    pub dpi: f64,
    pub canonical_dpi: f64,
}

pub(crate) struct Output {
    pub kept: BinaryImage,
    pub removed: Option<BinaryImage>,
    pub acquisition_removed: Option<BinaryImage>,
}

struct FoldGeometryInput<'a> {
    half: PageHalf,
    region: Rect,
    render_plan: &'a ComposedRenderPlan,
    source_content_box: Option<Rect>,
}

struct FoldGeometry {
    samples: Vec<(f64, f64)>,
    rendered_content_rect: Option<Rect>,
}

impl FoldGeometry {
    fn edge_x_at(&self, output_y: f64) -> f64 {
        if self.samples.len() == 1 {
            return self.samples[0].1;
        }
        let segment = self.samples.windows(2).find(|window| {
            output_y >= window[0].0.min(window[1].0) && output_y <= window[0].0.max(window[1].0)
        });
        let Some(segment) = segment else {
            return if output_y < self.samples[0].0 {
                self.samples[0].1
            } else {
                self.samples.last().map_or(0.0, |sample| sample.1)
            };
        };
        let delta_y = segment[1].0 - segment[0].0;
        if delta_y.abs() <= f64::EPSILON {
            return segment[0].1.min(segment[1].1);
        }
        let fraction = ((output_y - segment[0].0) / delta_y).clamp(0.0, 1.0);
        segment[0].1 + (segment[1].1 - segment[0].1) * fraction
    }
}

struct FilterContextInput<'a> {
    binary: &'a BinaryImage,
    spread_source: Option<&'a GrayImage>,
    picture_mask: Option<&'a BinaryImage>,
    text_mask: Option<&'a BinaryImage>,
    text_vicinity_mask: Option<&'a BinaryImage>,
    manual_protected_mask: Option<&'a BinaryImage>,
    half: PageHalf,
    region: Rect,
    render_plan: &'a ComposedRenderPlan,
    fold_geometry: &'a FoldGeometry,
    blank_leaf: bool,
    dpi: f64,
    split: &'a SplitResult,
}

struct FilterContext<'a> {
    binary: &'a BinaryImage,
    spread_source: Option<&'a GrayImage>,
    picture_mask: Option<&'a BinaryImage>,
    text_mask: Option<&'a BinaryImage>,
    text_vicinity_mask: Option<&'a BinaryImage>,
    manual_protected_mask: Option<&'a BinaryImage>,
    half: PageHalf,
    region: Rect,
    render_plan: &'a ComposedRenderPlan,
    fold_geometry: &'a FoldGeometry,
    blank_leaf: bool,
    dpi: f64,
    margin: f64,
    contact: f64,
    minimum_rule_major: usize,
    maximum_major: usize,
    maximum_minor: usize,
    maximum_area: usize,
    blank_maximum_major: usize,
    blank_maximum_minor: usize,
    blank_maximum_area: usize,
    components: ComponentMap,
    text_components: std::cell::OnceCell<ComponentMap>,
    text_vicinity_components: std::cell::OnceCell<ComponentMap>,
    measured_gutter_band: bool,
    rail_max_width: usize,
    rail_alignment: f64,
    rail_min_single_height: usize,
    rail_min_chain_span: usize,
    rail_min_chain_coverage: usize,
}

fn prepare_filter_context(input: FilterContextInput<'_>) -> FilterContext<'_> {
    let FilterContextInput {
        binary,
        spread_source,
        picture_mask,
        text_mask,
        text_vicinity_mask,
        manual_protected_mask,
        half,
        region,
        render_plan,
        fold_geometry,
        blank_leaf,
        dpi,
        split,
    } = input;
    let margin = (binary.width() as f64 * FOLD_EDGE_FRAGMENT_MARGIN_FRACTION)
        .ceil()
        .max(1.0);
    let contact = (dpi.max(1.0) * FOLD_EDGE_FRAGMENT_CONTACT_MM / 25.4)
        .round()
        .max(1.0);
    let dpi_scale = dpi.max(1.0) / 25.4;
    let maximum_major = (dpi_scale * FOLD_EDGE_FRAGMENT_MAX_MAJOR_MM)
        .round()
        .max(4.0) as usize;
    let maximum_minor = (dpi_scale * FOLD_EDGE_FRAGMENT_MAX_MINOR_MM)
        .round()
        .max(2.0) as usize;
    let maximum_area = (dpi_scale.powi(2) * FOLD_EDGE_FRAGMENT_MAX_AREA_MM2)
        .round()
        .max(8.0) as usize;
    let minimum_rule_major = (dpi_scale * FOLD_EDGE_RULE_MIN_MAJOR_MM).round().max(4.0) as usize;
    let blank_maximum_major = (dpi_scale * FOLD_EDGE_BLANK_SPECK_MAX_MAJOR_MM)
        .round()
        .max(3.0) as usize;
    let blank_maximum_minor = (dpi_scale * FOLD_EDGE_BLANK_SPECK_MAX_MINOR_MM)
        .round()
        .max(2.0) as usize;
    let blank_maximum_area = (dpi_scale.powi(2) * FOLD_EDGE_BLANK_SPECK_MAX_AREA_MM2)
        .round()
        .max(4.0) as usize;
    let components = ComponentMap::from_binary(binary);
    let measured_gutter_band = split
        .cutter_x
        .is_some_and(|cutter| split.diagnostics.fold_band.has_suppression(cutter));
    let rail_max_width = (dpi_scale * FOLD_EDGE_RAIL_MAX_WIDTH_MM).round().max(2.0) as usize;
    let rail_alignment = (dpi_scale * FOLD_EDGE_RAIL_ALIGNMENT_MM).round().max(1.0);
    let rail_min_single_height = (dpi_scale * FOLD_EDGE_RAIL_MIN_SINGLE_HEIGHT_MM)
        .round()
        .max(8.0) as usize;
    let rail_min_chain_span = (dpi_scale * FOLD_EDGE_RAIL_MIN_CHAIN_SPAN_MM)
        .round()
        .max(16.0) as usize;
    let rail_min_chain_coverage = (dpi_scale * FOLD_EDGE_RAIL_MIN_CHAIN_COVERAGE_MM)
        .round()
        .max(8.0) as usize;
    FilterContext {
        binary,
        spread_source,
        picture_mask,
        text_mask,
        text_vicinity_mask,
        manual_protected_mask,
        half,
        region,
        render_plan,
        fold_geometry,
        blank_leaf,
        dpi,
        margin,
        contact,
        minimum_rule_major,
        maximum_major,
        maximum_minor,
        maximum_area,
        blank_maximum_major,
        blank_maximum_minor,
        blank_maximum_area,
        components,
        text_components: std::cell::OnceCell::new(),
        text_vicinity_components: std::cell::OnceCell::new(),
        measured_gutter_band,
        rail_max_width,
        rail_alignment,
        rail_min_single_height,
        rail_min_chain_span,
        rail_min_chain_coverage,
    }
}

impl FilterContext<'_> {
    fn overlaps_mask(&self, component: &scan_primitives::Component, mask: &BinaryImage) -> bool {
        (component.top..=component.bottom).any(|y| {
            (component.left..=component.right)
                .any(|x| self.components.label_at(x, y) == component.label && mask.get(x, y))
        })
    }

    fn component_inside(&self, component: &scan_primitives::Component, rect: Rect) -> bool {
        component.left as f64 >= rect.x
            && component.top as f64 >= rect.y
            && component.right as f64 + 1.0 <= rect.right()
            && component.bottom as f64 + 1.0 <= rect.bottom()
    }

    fn ownership_reaches_leaf_interior(
        &self,
        component: &scan_primitives::Component,
        ownership: &ComponentMap,
    ) -> bool {
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                if self.components.label_at(x, y) != component.label {
                    continue;
                }
                let label = ownership.label_at(x, y);
                if label == 0 {
                    continue;
                }
                let owner = &ownership.components()[label as usize - 1];
                let rows = [owner.top, (owner.top + owner.bottom) / 2, owner.bottom];
                let reaches_interior = rows.into_iter().any(|row| {
                    let edge = self.fold_geometry.edge_x_at(row as f64);
                    match self.half {
                        PageHalf::Left => (owner.left as f64) < edge - self.margin,
                        PageHalf::Right => owner.right as f64 + 1.0 > edge + self.margin,
                        PageHalf::Full => false,
                    }
                });
                if reaches_interior {
                    return true;
                }
            }
        }
        false
    }

    fn component_has_text_ownership(&self, component: &scan_primitives::Component) -> bool {
        let owns_text = self.text_mask.is_some_and(|mask| {
            let components = self
                .text_components
                .get_or_init(|| ComponentMap::from_binary(mask));
            self.ownership_reaches_leaf_interior(component, components)
        });
        owns_text
            || self.text_vicinity_mask.is_some_and(|mask| {
                let components = self
                    .text_vicinity_components
                    .get_or_init(|| ComponentMap::from_binary(mask));
                self.ownership_reaches_leaf_interior(component, components)
            })
    }

    fn fold_geometry(&self, component: &scan_primitives::Component) -> (bool, f64) {
        let sample_rows = [
            component.top,
            (component.top + component.bottom) / 2,
            component.bottom,
        ];
        let mut near_boundary = false;
        let mut inward_depth = 0.0_f64;
        for row in sample_rows {
            let edge = self.fold_geometry.edge_x_at(row as f64);
            let facing_distance = match self.half {
                PageHalf::Left => edge - component.right as f64,
                PageHalf::Right => component.left as f64 - edge,
                PageHalf::Full => f64::INFINITY,
            };
            near_boundary |= facing_distance.abs() <= self.contact
                || match self.half {
                    PageHalf::Left => component.right as f64 >= edge - self.contact,
                    PageHalf::Right => component.left as f64 <= edge + self.contact,
                    PageHalf::Full => false,
                };
            inward_depth = inward_depth.max(match self.half {
                PageHalf::Left => (edge - component.left as f64).max(0.0),
                PageHalf::Right => (component.right as f64 - edge).max(0.0),
                PageHalf::Full => f64::INFINITY,
            });
        }
        (near_boundary, inward_depth)
    }

    fn component_has_content_ownership(&self, component: &scan_primitives::Component) -> bool {
        self.fold_geometry
            .rendered_content_rect
            .is_some_and(|rect| {
                if !self.component_inside(component, rect) {
                    return false;
                }
                let edge = self
                    .fold_geometry
                    .edge_x_at(((component.top + component.bottom) / 2) as f64);
                match self.half {
                    PageHalf::Left => component.right as f64 + 1.0 < edge - self.margin,
                    PageHalf::Right => component.left as f64 > edge + self.margin,
                    PageHalf::Full => true,
                }
            })
    }

    fn touches_non_fold_edge(&self, component: &scan_primitives::Component) -> bool {
        self.touches_horizontal_page_edge(component) || self.touches_outer_leaf_edge(component)
    }

    fn touches_horizontal_page_edge(&self, component: &scan_primitives::Component) -> bool {
        component.top == 0 || component.bottom + 1 == self.binary.height()
    }

    fn touches_outer_leaf_edge(&self, component: &scan_primitives::Component) -> bool {
        match self.half {
            PageHalf::Left => component.left == 0,
            PageHalf::Right => component.right + 1 == self.binary.width(),
            PageHalf::Full => true,
        }
    }

    /// Proves that a near-binding small component actually crosses the fold cut
    /// from the facing leaf on `spread_source`. A genuine small character beside
    /// the binding has plain paper (or only a vertically uniform gutter shadow)
    /// across the cut, so it stays.
    fn proved_from_facing_page(&self, component: &scan_primitives::Component) -> bool {
        let Some(spread) = self.spread_source else {
            return true;
        };
        let (spread_w, spread_h) = (spread.width(), spread.height());
        if spread_w == 0 || spread_h == 0 {
            return false;
        }
        let fold_source_x = match self.half {
            PageHalf::Left => self.region.right(),
            PageHalf::Right => self.region.x,
            PageHalf::Full => return false,
        };
        let mut src_y0 = usize::MAX;
        let mut src_y1 = 0usize;
        let mut min_cut_dist = f64::INFINITY;
        let mut comp_min = u8::MAX;
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                if self.components.label_at(x, y) != component.label {
                    continue;
                }
                let Some(point) = self
                    .render_plan
                    .output_to_source(Point::new(x as f64 + 0.5, y as f64 + 0.5))
                else {
                    continue;
                };
                let sx = point.x.floor().clamp(0.0, (spread_w - 1) as f64) as usize;
                let sy = point.y.floor().clamp(0.0, (spread_h - 1) as f64) as usize;
                src_y0 = src_y0.min(sy);
                src_y1 = src_y1.max(sy);
                let cut_dist = match self.half {
                    PageHalf::Left => (fold_source_x - point.x).max(0.0),
                    PageHalf::Right => (point.x - fold_source_x).max(0.0),
                    PageHalf::Full => f64::INFINITY,
                };
                min_cut_dist = min_cut_dist.min(cut_dist);
                comp_min = comp_min.min(spread.get(sx, sy));
            }
        }
        // A foreign glyph cut by the fold must actually reach the cut boundary.
        if src_y0 > src_y1 || min_cut_dist > 1.5 {
            return false;
        }
        let cut_col = fold_source_x.round().clamp(0.0, spread_w as f64) as usize;
        let facing_cols: [Option<usize>; 2] = match self.half {
            PageHalf::Right => [cut_col.checked_sub(1), cut_col.checked_sub(2)],
            PageHalf::Left => [
                (cut_col < spread_w).then_some(cut_col),
                (cut_col + 1 < spread_w).then_some(cut_col + 1),
            ],
            PageHalf::Full => return false,
        };
        let Some(first_col) = facing_cols[0] else {
            return false;
        };
        let pad = ((self.dpi.max(1.0) * 0.6 / 25.4).round() as usize).clamp(3, 8);
        let above_y = src_y0.saturating_sub(pad);
        let below_y = (src_y1 + pad).min(spread_h - 1);
        let is_facing_ink = |col: usize, y: usize| {
            let col_bg = spread.get(col, above_y).max(spread.get(col, below_y));
            let value = spread.get(col, y);
            let max_allowed =
                u16::from(comp_min) + (u16::from(col_bg.saturating_sub(comp_min)) * 3) / 4;
            col_bg.saturating_sub(value) >= 24 && u16::from(value) <= max_allowed
        };
        (src_y0..=src_y1).any(|y| {
            is_facing_ink(first_col, y)
                && facing_cols[1].is_none_or(|second_col| is_facing_ink(second_col, y))
        })
    }
}

#[derive(Clone, Copy)]
struct RailCandidate {
    label: u32,
    distance: f64,
    top: usize,
    bottom: usize,
    height: usize,
    fill: f64,
}

fn prepare_fold_geometry(input: FoldGeometryInput<'_>) -> Option<FoldGeometry> {
    let FoldGeometryInput {
        half,
        region,
        render_plan,
        source_content_box,
    } = input;
    let fold_source_x = match half {
        PageHalf::Left => region.right(),
        PageHalf::Right => region.x,
        PageHalf::Full => return None,
    };
    let mut samples = (0..=8)
        .filter_map(|index| {
            let fraction = index as f64 / 8.0;
            render_plan
                .source_to_output(Point::new(
                    fold_source_x,
                    region.y + region.height * fraction,
                ))
                .map(|point| (point.y, point.x))
        })
        .collect::<Vec<_>>();
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable_by(|left, right| left.0.total_cmp(&right.0));
    let rendered_content_rect = source_content_box.and_then(|content| {
        let points = [
            Point::new(content.x, content.y),
            Point::new(content.right(), content.y),
            Point::new(content.x, content.bottom()),
            Point::new(content.right(), content.bottom()),
        ]
        .into_iter()
        .filter_map(|point| {
            render_plan.source_to_output(Point::new(point.x + region.x, point.y + region.y))
        })
        .collect::<Vec<_>>();
        (points.len() == 4).then(|| {
            let left = points
                .iter()
                .map(|point| point.x)
                .fold(f64::INFINITY, f64::min);
            let top = points
                .iter()
                .map(|point| point.y)
                .fold(f64::INFINITY, f64::min);
            let right = points
                .iter()
                .map(|point| point.x)
                .fold(f64::NEG_INFINITY, f64::max);
            let bottom = points
                .iter()
                .map(|point| point.y)
                .fold(f64::NEG_INFINITY, f64::max);
            Rect::new(left, top, right - left, bottom - top)
        })
    });
    Some(FoldGeometry {
        samples,
        rendered_content_rect,
    })
}

pub(crate) fn run(input: Input<'_>) -> Output {
    let Input {
        binary,
        spread_source,
        picture_mask,
        text_mask,
        text_vicinity_mask,
        acquisition_edge_mask,
        manual_protected_mask,
        half,
        split,
        region,
        render_plan,
        source_content_box,
        blank_leaf,
        dpi,
        canonical_dpi,
    } = input;
    let (width, height) = (binary.width(), binary.height());
    let (mut kept, removed) = if split.classification != LayoutClassification::TwoPageSpread
        || half == PageHalf::Full
        || width == 0
        || height == 0
    {
        let removed = if half == PageHalf::Full && width > 0 && height > 0 {
            let protected = match (picture_mask, manual_protected_mask) {
                (Some(picture), Some(manual)) => Some(Cow::Owned(picture.or(manual))),
                (Some(picture), None) => Some(Cow::Borrowed(picture)),
                (None, Some(manual)) => Some(Cow::Borrowed(manual)),
                (None, None) => None,
            };
            map_rect_bounds(region, |point| render_plan.source_to_output(point)).and_then(|page| {
                rail_removal_optional(
                    &binary,
                    Some(page),
                    [protected.as_deref(), text_mask, text_vicinity_mask],
                )
            })
        } else {
            None
        };
        match removed {
            Some(removed) => (binary.subtract(&removed), Some(removed)),
            None => (binary.into_owned(), None),
        }
    } else {
        debug_assert!(
            picture_mask.is_none_or(|mask| (mask.width(), mask.height()) == (width, height))
        );
        debug_assert!(text_mask.is_none_or(|mask| (mask.width(), mask.height()) == (width, height)));
        debug_assert!(
            text_vicinity_mask.is_none_or(|mask| (mask.width(), mask.height()) == (width, height))
        );

        if let Some(fold_geometry) = prepare_fold_geometry(FoldGeometryInput {
            half,
            region,
            render_plan,
            source_content_box,
        }) {
            let filter_context = prepare_filter_context(FilterContextInput {
                binary: &binary,
                spread_source,
                picture_mask,
                text_mask,
                text_vicinity_mask,
                manual_protected_mask,
                half,
                region,
                render_plan,
                fold_geometry: &fold_geometry,
                blank_leaf,
                dpi,
                split,
            });
            let rail_labels = classify_rail_candidates(&filter_context);
            let kept = retain_fragments(&filter_context, &rail_labels);
            let removed = binary.subtract(&kept);
            (kept, Some(removed))
        } else {
            (binary.into_owned(), None)
        }
    };
    let mut acquisition_removed = None;
    if let Some(acquisition_mask) = acquisition_edge_mask.filter(|_| width > 0 && height > 0) {
        let (acq_binary_removed, acq_bg_removed) = remove_acquisition_edge_bars(
            &kept,
            acquisition_mask,
            manual_protected_mask,
            dpi,
            canonical_dpi,
        );
        kept = kept.subtract(&acq_binary_removed);
        if acq_bg_removed.count_black() > 0 {
            acquisition_removed = Some(acq_bg_removed);
        }
    }
    Output {
        kept,
        removed,
        acquisition_removed,
    }
}

fn classify_rail_candidates(context: &FilterContext<'_>) -> Vec<bool> {
    let mut rail_labels = vec![false; context.components.components().len() + 1];
    if !context.measured_gutter_band {
        return rail_labels;
    }
    let rail_candidates = context
        .components
        .components()
        .iter()
        .filter_map(|component| {
            let width = component.right - component.left + 1;
            let height = component.bottom - component.top + 1;
            let (near_boundary, inward_depth) = context.fold_geometry(component);
            // The visible end of a binding rail can enter from the top or
            // bottom corner of an otherwise blank leaf. Admit that one
            // geometry to the measured-rail classifier; an outer-edge
            // contact, or the same contact on a nonblank leaf, remains an
            // unconditional preservation boundary.
            if context.touches_outer_leaf_edge(component)
                || (context.touches_horizontal_page_edge(component) && !context.blank_leaf)
                || !near_boundary
                || inward_depth > context.margin
                || width > context.rail_max_width
                || height < width.saturating_mul(2)
                || context
                    .manual_protected_mask
                    .is_some_and(|mask| context.overlaps_mask(component, mask))
                || context
                    .picture_mask
                    .is_some_and(|mask| context.overlaps_mask(component, mask))
                || context.component_has_text_ownership(component)
                || context.component_has_content_ownership(component)
            {
                return None;
            }
            let edge = context
                .fold_geometry
                .edge_x_at(((component.top + component.bottom) / 2) as f64);
            let center = (component.left + component.right) as f64 * 0.5;
            Some(RailCandidate {
                label: component.label,
                distance: (center - edge).abs(),
                top: component.top,
                bottom: component.bottom,
                height,
                fill: component.area as f64 / width.saturating_mul(height).max(1) as f64,
            })
        })
        .collect::<Vec<_>>();
    let mut assigned = vec![false; rail_candidates.len()];
    for anchor in 0..rail_candidates.len() {
        if assigned[anchor] {
            continue;
        }
        let mut group = Vec::new();
        for candidate in anchor..rail_candidates.len() {
            if !assigned[candidate]
                && (rail_candidates[candidate].distance - rail_candidates[anchor].distance).abs()
                    <= context.rail_alignment
            {
                assigned[candidate] = true;
                group.push(rail_candidates[candidate]);
            }
        }
        let mut intervals = group
            .iter()
            .map(|candidate| (candidate.top, candidate.bottom))
            .collect::<Vec<_>>();
        intervals.sort_unstable();
        let mut coverage = 0usize;
        let mut covered: Option<(usize, usize)> = None;
        for (top, bottom) in intervals {
            match covered {
                Some((covered_top, covered_bottom)) if top <= covered_bottom.saturating_add(1) => {
                    covered = Some((covered_top, covered_bottom.max(bottom)));
                }
                Some((covered_top, covered_bottom)) => {
                    coverage += covered_bottom - covered_top + 1;
                    covered = Some((top, bottom));
                }
                None => covered = Some((top, bottom)),
            }
        }
        if let Some((covered_top, covered_bottom)) = covered {
            coverage += covered_bottom - covered_top + 1;
        }
        let top = group
            .iter()
            .map(|candidate| candidate.top)
            .min()
            .unwrap_or(0);
        let bottom = group
            .iter()
            .map(|candidate| candidate.bottom)
            .max()
            .unwrap_or(0);
        let span = bottom.saturating_sub(top) + 1;
        let ragged_single = group.len() == 1
            && group[0].height >= context.rail_min_single_height
            && group[0].fill <= FOLD_EDGE_RAIL_MAX_SINGLE_FILL;
        let broken_chain = group.len() >= 2
            && span >= context.rail_min_chain_span
            && coverage >= context.rail_min_chain_coverage;
        if ragged_single || broken_chain {
            for candidate in group {
                rail_labels[candidate.label as usize] = true;
            }
        }
    }
    rail_labels
}

fn retain_fragments(context: &FilterContext<'_>, rail_labels: &[bool]) -> BinaryImage {
    context.components.retain(|component| {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        let major = width.max(height);
        let minor = width.min(height);
        // A clipped vertical glyph stem is often much longer than it is wide.
        // It is still a glyph-scale fragment; reserve the rule veto for a
        // high-aspect component at least 3 mm long. Long or chained scanner
        // rails remain outside the fragment envelope altogether.
        let line_like = major >= context.minimum_rule_major && major >= minor.saturating_mul(4);
        let small_fragment = component.area <= context.maximum_area
            && major <= context.maximum_major
            && minor <= context.maximum_minor
            && !line_like;
        let blank_speck = context.blank_leaf
            && component.area <= context.blank_maximum_area
            && major <= context.blank_maximum_major
            && minor <= context.blank_maximum_minor
            && !line_like;
        // Do not treat the physical outer/top/bottom edges as fold edges. This
        // is intentionally checked on the rendered raster as well as against
        // the mapped fold line: a crop margin can move the fold away from the
        // payload boundary without changing which payload edge is outer.
        // A corner rail is removable only after the stricter measured-gutter,
        // blank-leaf, ownership, size, alignment, and raggedness gates above
        // claimed it. Every other top/bottom/outer-edge component stays pinned.
        if context
            .manual_protected_mask
            .is_some_and(|mask| context.overlaps_mask(component, mask))
        {
            return true;
        }
        if rail_labels[component.label as usize] {
            return false;
        }
        if context.touches_non_fold_edge(component) {
            return true;
        }
        let (near_boundary, inward_depth) = context.fold_geometry(component);
        let within_fold_margin = inward_depth <= context.margin;
        if !within_fold_margin {
            return true;
        }
        let picture_ownership = context
            .picture_mask
            .is_some_and(|mask| context.overlaps_mask(component, mask));
        // Text masks are detected on the whole spread, so a facing-page line
        // that crosses the cutter can mark its clipped end as "text" on the
        // wrong leaf. It becomes leaf ownership only when the same connected
        // text or text-vicinity component continues beyond the narrow fold
        // corridor. This is the tight-rebind pin: genuine near-binding text
        // connects inward, while a foreign line end terminates at the fold.
        let text_ownership = context.component_has_text_ownership(component);
        // Content crops can themselves be pulled to the fold by the foreign
        // fragment being rejected. Only the part beyond the independently
        // bounded fold corridor is content interior for this filter.
        let content_ownership = context.component_has_content_ownership(component);
        if (picture_ownership && !blank_speck) || text_ownership || content_ownership {
            return true;
        }
        if !small_fragment && !blank_speck {
            return true;
        }
        if near_boundary && small_fragment && context.proved_from_facing_page(component) {
            return false;
        }
        if blank_speck {
            // Blank leaves get one extra cosmetic pass, but only for isolated
            // sub-glyph-scale marks already confined to the fold corridor.
            return false;
        }
        true
    })
}

#[cfg(test)]
#[path = "fold_edge_filtering_tests.rs"]
mod tests;
