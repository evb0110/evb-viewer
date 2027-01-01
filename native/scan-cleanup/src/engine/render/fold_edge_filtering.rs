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
    dpi: f64,
    canonical_dpi: f64,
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
    canonical_dpi: f64,
    margin: f64,
    contact: f64,
    minimum_rule_major: usize,
    maximum_major: usize,
    maximum_minor: usize,
    maximum_area: usize,
    components: ComponentMap,
    text_components: std::cell::OnceCell<ComponentMap>,
    text_vicinity_components: std::cell::OnceCell<ComponentMap>,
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
        dpi,
        canonical_dpi,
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
    let components = ComponentMap::from_binary(binary);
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
        canonical_dpi,
        margin,
        contact,
        minimum_rule_major,
        maximum_major,
        maximum_minor,
        maximum_area,
        components,
        text_components: std::cell::OnceCell::new(),
        text_vicinity_components: std::cell::OnceCell::new(),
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
    /// from the facing leaf on `spread_source` via a connected, locally
    /// contrasted trace. Missing `spread_source` is never proof. A genuine small
    /// character beside the binding (even directly across from an unrelated mark
    /// at the same height, or on a gutter shadow) has no connected trace across
    /// the cut, so it stays.
    fn proved_from_facing_page(&self, component: &scan_primitives::Component) -> bool {
        let Some(spread) = self.spread_source else {
            return false;
        };
        let (spread_w, spread_h) = (spread.width(), spread.height());
        if spread_w < 2 || spread_h == 0 {
            return false;
        }
        let fold_source_x = match self.half {
            PageHalf::Left => self.region.right(),
            PageHalf::Right => self.region.x,
            PageHalf::Full => return false,
        };
        let cut_col = fold_source_x.round().clamp(0.0, spread_w as f64) as usize;
        let Some(facing_cut_col) = (match self.half {
            PageHalf::Right => cut_col.checked_sub(1),
            PageHalf::Left => (cut_col < spread_w).then_some(cut_col),
            PageHalf::Full => None,
        }) else {
            return false;
        };

        // Estimate local output-to-source pixel step so tolerances scale by
        // physical size (canonical_dpi) and resampling factor rather than a
        // hardcoded pixel count.
        let cx = (component.left + component.right) as f64 * 0.5 + 0.5;
        let cy = (component.top + component.bottom) as f64 * 0.5 + 0.5;
        let step_px = self
            .render_plan
            .output_to_source(Point::new(cx, cy))
            .map(|p0| {
                let dx = self
                    .render_plan
                    .output_to_source(Point::new(cx + 1.0, cy))
                    .map_or(1.0, |p1| (p1.x - p0.x).hypot(p1.y - p0.y));
                let dy = self
                    .render_plan
                    .output_to_source(Point::new(cx, cy + 1.0))
                    .map_or(1.0, |p1| (p1.x - p0.x).hypot(p1.y - p0.y));
                dx.max(dy).max(0.25)
            })
            .unwrap_or(1.0);
        let source_px_per_mm = (self.canonical_dpi.max(72.0) / 25.4).max(1.0);
        let contact_tol_px = (source_px_per_mm * FOLD_EDGE_FRAGMENT_CONTACT_MM).max(1.5 * step_px);

        let mut src_x0 = usize::MAX;
        let mut src_x1 = 0usize;
        let mut src_y0 = usize::MAX;
        let mut src_y1 = 0usize;
        let mut min_cut_dist = f64::INFINITY;
        let mut own_seeds: Vec<(usize, usize)> = Vec::new();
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
                let cut_dist = match self.half {
                    PageHalf::Left => (fold_source_x - point.x).max(0.0),
                    PageHalf::Right => (point.x - fold_source_x).max(0.0),
                    PageHalf::Full => f64::INFINITY,
                };
                min_cut_dist = min_cut_dist.min(cut_dist);
                let sx = point.x.floor().clamp(0.0, (spread_w - 1) as f64) as usize;
                let sy = point.y.floor().clamp(0.0, (spread_h - 1) as f64) as usize;
                let on_own_side = match self.half {
                    PageHalf::Right => sx >= cut_col,
                    PageHalf::Left => sx < cut_col,
                    PageHalf::Full => false,
                };
                if on_own_side {
                    src_x0 = src_x0.min(sx);
                    src_x1 = src_x1.max(sx);
                    src_y0 = src_y0.min(sy);
                    src_y1 = src_y1.max(sy);
                    own_seeds.push((sx, sy));
                }
            }
        }
        if own_seeds.is_empty() || min_cut_dist > contact_tol_px {
            return false;
        }

        let max_facing_reach = (source_px_per_mm * 1.5).round().clamp(6.0, 48.0) as usize;
        let min_facing_depth = (source_px_per_mm * 0.15).round().max(2.0) as usize;
        let own_margin = (contact_tol_px.ceil() as usize).max(2);
        let roi_x0 = match self.half {
            PageHalf::Right => facing_cut_col.saturating_sub(max_facing_reach - 1),
            PageHalf::Left => src_x0.min(cut_col.saturating_sub(own_margin)),
            PageHalf::Full => return false,
        };
        let roi_x1 = match self.half {
            PageHalf::Right => src_x1.max((cut_col + own_margin).min(spread_w - 1)),
            PageHalf::Left => (facing_cut_col + max_facing_reach - 1).min(spread_w - 1),
            PageHalf::Full => return false,
        };
        let roi_y0 = src_y0.saturating_sub(max_facing_reach);
        let roi_y1 = (src_y1 + max_facing_reach).min(spread_h - 1);
        let roi_w = roi_x1 - roi_x0 + 1;
        let roi_h = roi_y1 - roi_y0 + 1;

        // Estimate each column's local paper/gutter level vertically (80th
        // percentile over an extended vertical strip) so a vertically uniform
        // gutter shadow never counts as ink while real crossing strokes stand
        // out clearly against their own column's background.
        let bg_pad = (source_px_per_mm * 1.2).round().clamp(6.0, 24.0) as usize;
        let bg_y0 = roi_y0.saturating_sub(bg_pad);
        let bg_y1 = (roi_y1 + bg_pad).min(spread_h - 1);
        let mut col_bg = vec![255u8; roi_w];
        let mut col_samples = Vec::with_capacity(bg_y1 - bg_y0 + 1);
        for (dx, bg_slot) in col_bg.iter_mut().enumerate() {
            let x = roi_x0 + dx;
            col_samples.clear();
            for y in bg_y0..=bg_y1 {
                col_samples.push(spread.get(x, y));
            }
            let idx = (col_samples.len().saturating_sub(1) * 4) / 5;
            let (_, nth, _) = col_samples.select_nth_unstable(idx);
            *bg_slot = *nth;
        }

        let mut comp_contrast = 0u8;
        for &(sx, sy) in &own_seeds {
            if sx >= roi_x0 && sx <= roi_x1 {
                let contrast = col_bg[sx - roi_x0].saturating_sub(spread.get(sx, sy));
                comp_contrast = comp_contrast.max(contrast);
            }
        }
        if comp_contrast < 14 {
            return false;
        }
        let contrast_min = (comp_contrast / 4).clamp(14, 30);

        let is_trace_pixel = |x: usize, y: usize| -> bool {
            let bg = col_bg[x - roi_x0];
            bg.saturating_sub(spread.get(x, y)) >= contrast_min
        };

        // 8-connected BFS starting strictly on own-side locally contrasted
        // pixels of the component, walking through locally contrasted trace
        // pixels across the cut into the facing leaf (diagonals allowed).
        let mut visited = vec![false; roi_w * roi_h];
        let mut queue = std::collections::VecDeque::new();
        for (sx, sy) in own_seeds {
            if sx < roi_x0 || sx > roi_x1 || sy < roi_y0 || sy > roi_y1 {
                continue;
            }
            if !is_trace_pixel(sx, sy) {
                continue;
            }
            let idx = (sy - roi_y0) * roi_w + (sx - roi_x0);
            if !visited[idx] {
                visited[idx] = true;
                queue.push_back((sx, sy));
            }
        }
        if queue.is_empty() {
            return false;
        }

        let mut max_facing_depth = 0usize;
        let mut facing_pixels = 0usize;
        while let Some((x, y)) = queue.pop_front() {
            let facing_depth = match self.half {
                PageHalf::Right if x < cut_col => cut_col - x,
                PageHalf::Left if x >= cut_col => x - cut_col + 1,
                _ => 0,
            };
            if facing_depth > 0 {
                max_facing_depth = max_facing_depth.max(facing_depth);
                facing_pixels += 1;
                if max_facing_depth >= min_facing_depth && facing_pixels >= min_facing_depth {
                    return true;
                }
            }
            let ny0 = y.saturating_sub(1).max(roi_y0);
            let ny1 = (y + 1).min(roi_y1);
            let nx0 = x.saturating_sub(1).max(roi_x0);
            let nx1 = (x + 1).min(roi_x1);
            for ny in ny0..=ny1 {
                for nx in nx0..=nx1 {
                    if nx == x && ny == y {
                        continue;
                    }
                    let nidx = (ny - roi_y0) * roi_w + (nx - roi_x0);
                    if visited[nidx] || !is_trace_pixel(nx, ny) {
                        continue;
                    }
                    visited[nidx] = true;
                    queue.push_back((nx, ny));
                }
            }
        }
        false
    }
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
                dpi,
                canonical_dpi,
            });
            let kept = retain_fragments(&filter_context);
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

fn retain_fragments(context: &FilterContext<'_>) -> BinaryImage {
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
        // Do not treat the physical outer/top/bottom edges as fold edges. This
        // is intentionally checked on the rendered raster as well as against
        // the mapped fold line: a crop margin can move the fold away from the
        // payload boundary without changing which payload edge is outer.
        if context
            .manual_protected_mask
            .is_some_and(|mask| context.overlaps_mask(component, mask))
        {
            return true;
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
        if picture_ownership || text_ownership || content_ownership {
            return true;
        }
        if !small_fragment {
            return true;
        }
        if near_boundary && context.proved_from_facing_page(component) {
            return false;
        }
        true
    })
}

#[cfg(test)]
#[path = "fold_edge_filtering_tests.rs"]
mod tests;
