//! Scan cleanup settings panel: Document and Page rows, actions, findings, and mixed-scope edits.

use super::super::Viewer;
use super::{
    Act, EditScope, Row, Side, ZoneKind, ZoneToolMode,
    overlays::{NUDGE, clamp_split_x, zone_layer_key},
    preview::{PREVIEW_ZOOM_MAX, PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_STEP},
    text,
};
use crate::{
    ocr::session::fill,
    scan::{
        findings::{self, FindingAnswer},
        settings::{
            AUTO_DEWARP_DEPTH_MAX, AUTO_DEWARP_DEPTH_MIN, Alignment, Binarization, CopyScope,
            Despeckle, Half, LayoutMode, MANUAL_SKEW_MAX_DEGREES, MANUAL_SKEW_MIN_DEGREES,
            MARGIN_MAX_MM, Margins, Options, OutputMode, PageLayout, PageOverride, PictureZone,
            PictureZoneLayer, ReadingOrder, Split, ZonePolygon,
        },
    },
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, MouseButton, MouseDownEvent, Role, SharedString, Window,
    div, prelude::*, px,
};
use serde_json::json;
use std::sync::Arc;

pub(super) const RAIL: f32 = 320.;
pub(super) const NARROW_SETTINGS_HEIGHT: f32 = 192.;
/// Manual deskew step size in degrees (`Act::PageSkew`, PR-S09).
pub(super) const SKEW_STEP_DEGREES: f64 = 0.5;
/// Keyboard step for auto-dewarp depth (`Act::DewarpDepth`, PR-S09).
pub(super) const DEWARP_DEPTH_STEP: f64 = 0.5;

/// Settings-panel-private GPUI control entities owned by `controls.rs`.
#[derive(Default)]
pub(super) struct ScanControlsUi {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ScopeValue<T> {
    Empty,
    Uniform(T),
    Mixed,
}

pub(super) fn resolve_mixed<T: PartialEq>(values: impl IntoIterator<Item = T>) -> ScopeValue<T> {
    let mut iter = values.into_iter();
    let Some(first) = iter.next() else {
        return ScopeValue::Empty;
    };
    if iter.all(|v| v == first) {
        ScopeValue::Uniform(first)
    } else {
        ScopeValue::Mixed
    }
}

pub(super) fn round_tenth(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

pub(super) fn step_dewarp_depth(current: Option<f64>, delta: i32) -> f64 {
    let base = current.unwrap_or(1.0);
    round_tenth(
        (base + f64::from(delta) * DEWARP_DEPTH_STEP)
            .clamp(AUTO_DEWARP_DEPTH_MIN, AUTO_DEWARP_DEPTH_MAX),
    )
}

pub(super) fn step_manual_skew(current: Option<f64>, delta: i32) -> f64 {
    round_tenth(
        (current.unwrap_or(0.0) + f64::from(delta) * SKEW_STEP_DEGREES)
            .clamp(MANUAL_SKEW_MIN_DEGREES, MANUAL_SKEW_MAX_DEGREES),
    )
}

pub(super) fn output_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.autoDescription",
        OutputMode::Bw => "scanCleanup.output.bw",
        OutputMode::Mixed => "scanCleanup.output.mixed",
        OutputMode::Grayscale => "scanCleanup.output.grayscale",
        OutputMode::Color => "scanCleanup.output.color",
    }
}

pub(super) fn short_mode_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.autoShort",
        OutputMode::Bw => "scanCleanup.output.bwShort",
        OutputMode::Mixed => "scanCleanup.output.mixedShort",
        OutputMode::Grayscale => "scanCleanup.output.grayscaleShort",
        OutputMode::Color => "scanCleanup.output.colorShort",
    }
}

pub(super) fn binarization_key(method: Binarization) -> &'static str {
    match method {
        Binarization::Auto => "scanCleanup.advanced.binarization.auto",
        Binarization::Otsu => "scanCleanup.advanced.binarization.otsu",
        Binarization::Sauvola => "scanCleanup.advanced.binarization.sauvola",
        Binarization::Wolf => "scanCleanup.advanced.binarization.wolf",
    }
}

pub(super) fn layout_key(mode: LayoutMode) -> &'static str {
    match mode {
        LayoutMode::Auto => "scanCleanup.layout.auto",
        LayoutMode::ForceSingle => "scanCleanup.layout.single",
        LayoutMode::ForceTwoPage => "scanCleanup.layout.twoPage",
    }
}

pub(super) fn alignment_key(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Ink => "scanCleanup.pageSize.ink",
        Alignment::TopLeft => "scanCleanup.pageSize.topLeft",
        Alignment::TopCenter => "scanCleanup.pageSize.topCenter",
        Alignment::TopRight => "scanCleanup.pageSize.topRight",
        Alignment::CenterLeft => "scanCleanup.pageSize.centerLeft",
        Alignment::Center => "scanCleanup.pageSize.center",
        Alignment::CenterRight => "scanCleanup.pageSize.centerRight",
        Alignment::BottomLeft => "scanCleanup.pageSize.bottomLeft",
        Alignment::BottomCenter => "scanCleanup.pageSize.bottomCenter",
        Alignment::BottomRight => "scanCleanup.pageSize.bottomRight",
    }
}

pub(super) fn despeckle_key(level: Despeckle) -> &'static str {
    match level {
        Despeckle::Off => "scanCleanup.advanced.despeckle.off",
        Despeckle::Cautious => "scanCleanup.advanced.despeckle.cautious",
        Despeckle::Normal => "scanCleanup.advanced.despeckle.normal",
        Despeckle::Aggressive => "scanCleanup.advanced.despeckle.aggressive",
    }
}

pub(super) fn copy_scope_key(scope: CopyScope) -> &'static str {
    match scope {
        CopyScope::All => "scanCleanup.settings.applyScopes.allPages",
        CopyScope::Selected => "scanCleanup.settings.applyScopes.selectedPages",
        CopyScope::FromHere => "scanCleanup.settings.applyScopes.fromHere",
        CopyScope::EveryOther => "scanCleanup.settings.applyScopes.everyOther",
    }
}

pub(super) fn page_layout_key(layout: PageLayout) -> &'static str {
    match layout {
        PageLayout::Auto => "scanCleanup.pages.override.auto",
        PageLayout::Single => "scanCleanup.pages.override.single",
        PageLayout::Spread => "scanCleanup.pages.override.spread",
        PageLayout::KeepLeft => "scanCleanup.pages.override.keepLeft",
        PageLayout::KeepRight => "scanCleanup.pages.override.keepRight",
    }
}

pub(super) fn half_key(half: Half) -> &'static str {
    match half {
        Half::Full => "scanCleanup.preview.outputHalf.full",
        Half::Left => "scanCleanup.preview.outputHalf.left",
        Half::Right => "scanCleanup.preview.outputHalf.right",
    }
}

/// The value after `current` in `all`, `delta` steps on, wrapping.
pub(super) fn cycle<T: Copy + PartialEq>(all: &[T], current: T, delta: i32) -> T {
    let index = all.iter().position(|v| *v == current).unwrap_or(0) as i32;
    let len = all.len() as i32;
    all[(index + delta).rem_euclid(len) as usize]
}

impl Viewer {
    /// The control rows, in keyboard order.
    pub(super) fn scan_rows(&self, cx: &App) -> Vec<Row> {
        let Some(shared) = self.shared() else {
            return Vec::new();
        };
        let document = shared.read(cx);
        let review = &document.scan;
        let options = &review.options;
        let strings = &cx.global::<Settings>().active.strings;
        let t = |key: &'static str| strings.text(key).to_owned();
        let on_off = |on: bool| {
            t(if on {
                "scanCleanup.settingsBadges.values.enabled"
            } else {
                "scanCleanup.settingsBadges.values.disabled"
            })
        };
        let page = self.scan.page;
        let page_override = options.page(page);
        let selected_pages = self.scan_selected_pages();
        let scope_overrides = self.scan_scope_overrides(options);
        let mixed_label = t("scanCleanup.settings.mixed");
        let row = |act, label: String, value: String| Row {
            act,
            label,
            value,
            toggled: None,
            enabled: true,
            section: None,
            notice: None,
        };
        let toggle = |act, label: String, on: bool| Row {
            toggled: Some(if on {
                accesskit::Toggled::True
            } else {
                accesskit::Toggled::False
            }),
            value: on_off(on),
            ..row(act, label, String::new())
        };
        let mut rows = vec![
            row(Act::Back, t("common.back"), String::new()),
            Row {
                enabled: review.can_undo(),
                ..row(Act::Undo, t("toolbar.undo"), String::new())
            },
            Row {
                enabled: review.can_redo(),
                ..row(Act::Redo, t("toolbar.redo"), String::new())
            },
            Row {
                enabled: self.scan.zoom > PREVIEW_ZOOM_MIN + 0.001,
                ..row(
                    Act::ZoomOut,
                    t("scanCleanup.preview.zoomOut"),
                    String::new(),
                )
            },
            row(
                Act::ZoomReset,
                if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
                    t("scanCleanup.preview.zoomFit")
                } else {
                    fill(
                        strings.text("scanCleanup.preview.zoomValue"),
                        &[("zoom", (self.scan.zoom * 100.0).round().to_string())],
                    )
                },
                String::new(),
            ),
            Row {
                enabled: self.scan.zoom < PREVIEW_ZOOM_MAX - 0.001,
                ..row(Act::ZoomIn, t("scanCleanup.preview.zoomIn"), String::new())
            },
        ];
        let generation = document.generation;
        let detecting = review.detecting.is_some();
        if review.run.is_some() || review.has_queued_run() {
            rows.push(row(Act::StopRun, t("common.cancel"), String::new()));
        } else {
            rows.push(row(Act::CleanUp, t("scanCleanup.cleanUp"), String::new()));
            let clean_pages_label = if selected_pages.len() >= 2 {
                fill(
                    strings.text("scanCleanup.cleanUpPages"),
                    &[("count", selected_pages.len().to_string())],
                )
            } else {
                let target_page = selected_pages.first().copied().unwrap_or(self.scan.page);
                fill(
                    strings.text("scanCleanup.cleanUpPage"),
                    &[("page", target_page.to_string())],
                )
            };
            rows.push(row(Act::CleanUpPage, clean_pages_label, String::new()));
        }
        if detecting || review.ended(generation).is_some() {
            rows.push(row(
                Act::Detection,
                t(if detecting {
                    "scanCleanup.detectAll.cancelDetection"
                } else {
                    "scanCleanup.detectAll.action"
                }),
                String::new(),
            ));
        }
        rows.extend([
            Row {
                section: Some(t("scanCleanup.settings.tabs.document")),
                ..row(
                    Act::Output,
                    t("scanCleanup.output.label"),
                    t(output_key(options.output_mode)),
                )
            },
            row(
                Act::Binarization,
                t("scanCleanup.advanced.binarization.label"),
                t(binarization_key(options.binarization)),
            ),
            row(
                Act::Layout,
                t("scanCleanup.layout.label"),
                t(layout_key(options.layout_mode)),
            ),
            row(
                Act::ReadingOrder,
                t("scanCleanup.layout.readingOrder"),
                t(match options.reading_order {
                    ReadingOrder::Ltr => "scanCleanup.layout.leftToRight",
                    ReadingOrder::Rtl => "scanCleanup.layout.rightToLeft",
                }),
            ),
            toggle(Act::Crop, t("scanCleanup.crop.label"), options.crop),
            toggle(
                Act::SkipBlank,
                t("scanCleanup.crop.skipBlank"),
                options.skip_blank_pages,
            ),
            toggle(
                Act::MatchSize,
                t("scanCleanup.pageSize.match"),
                options.match_page_size,
            ),
            row(
                Act::Alignment,
                t("scanCleanup.settings.contentPlacement"),
                t(alignment_key(options.page_alignment)),
            ),
        ]);
        let margins = options.margins_mm;
        for side in Side::ALL {
            let mm = match side {
                Side::Left => margins.left_mm,
                Side::Top => margins.top_mm,
                Side::Right => margins.right_mm,
                Side::Bottom => margins.bottom_mm,
            };
            rows.push(row(
                Act::Margin(side),
                t(side.margin_key()),
                format!("{mm}"),
            ));
        }
        rows.extend([
            toggle(
                Act::Lossless,
                t("scanCleanup.output.preserveOriginalQuality"),
                options.preserve_original_quality,
            ),
            Row {
                enabled: !options.preserve_original_quality,
                ..toggle(
                    Act::Illumination,
                    t("scanCleanup.advanced.normalizeIllumination"),
                    options.normalize_illumination,
                )
            },
            Row {
                enabled: !options.preserve_original_quality,
                ..toggle(
                    Act::Dewarp,
                    t("scanCleanup.advanced.autoDewarp"),
                    options.auto_dewarp,
                )
            },
        ]);
        if options.auto_dewarp && !options.preserve_original_quality {
            let depth_val = options.auto_dewarp_depth.map_or_else(
                || t("scanCleanup.advanced.autoDewarpDepthAutomatic"),
                |depth| format!("{depth:.1}"),
            );
            rows.push(Row {
                notice: (options.page_alignment == Alignment::Ink)
                    .then(|| t("scanCleanup.settings.inkNeedsContentBoxes")),
                ..row(
                    Act::DewarpDepth,
                    t("scanCleanup.advanced.autoDewarpDepth"),
                    depth_val,
                )
            });
        }
        rows.extend([
            row(
                Act::Despeckle,
                t("scanCleanup.advanced.despeckle.label"),
                t(despeckle_key(options.despeckle_level)),
            ),
            row(
                Act::Thickness,
                t("scanCleanup.advanced.bwThreshold.label"),
                options.thickness.to_string(),
            ),
            Row {
                enabled: *options != Options::default(),
                ..row(
                    Act::ResetDocument,
                    t("scanCleanup.settingsBadges.reset"),
                    String::new(),
                )
            },
        ]);

        let page_section_heading = match self.scan.scope {
            EditScope::All => t("scanCleanup.settings.applyScopes.allPages"),
            EditScope::Selected => fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            ),
            EditScope::Page if selected_pages.len() >= 2 => fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            ),
            EditScope::Page => fill(
                strings.text("scanCleanup.settings.tabs.page"),
                &[("page", page.to_string())],
            ),
        };
        rows.push(Row {
            section: Some(page_section_heading),
            ..row(
                Act::Page,
                t("scanCleanup.pages.title"),
                fill(
                    strings.text("scanCleanup.preview.page"),
                    &[
                        ("page", page.to_string()),
                        ("total", self.scan_page_count().to_string()),
                    ],
                ),
            )
        });

        let records = review.current(generation);
        let flagged = findings::flagged_pages(
            self.scan_page_count(),
            records.map(Arc::as_ref),
            options,
            &review.acknowledged_size_pages,
        );
        if !flagged.is_empty() {
            let needs_review = fill(
                strings.text("scanCleanup.pages.needsReview"),
                &[("count", flagged.len().to_string())],
            );
            rows.push(row(
                Act::PrevFlagged,
                format!("← {needs_review}"),
                String::new(),
            ));
            rows.push(row(
                Act::NextFlagged,
                format!("→ {needs_review}"),
                String::new(),
            ));
        }

        let current_record = records.and_then(|r| r.page(page));
        let current_size = options
            .match_page_size
            .then(|| records.and_then(|r| r.size_review(page)))
            .flatten();
        let current_findings = findings::page_findings(
            current_record,
            &page_override,
            current_size,
            review.acknowledged_size_pages.contains(&page),
        );
        for finding in current_findings {
            let hint = findings::hint_text(finding, current_record, current_size, strings);
            let mut notice = Some(format!(
                "{} — {hint}",
                t(findings::summary_key(finding, current_size))
            ));
            for answer in findings::answers(finding, current_record, current_size) {
                rows.push(Row {
                    notice: notice.take(),
                    ..row(
                        Act::FindingAction(answer),
                        t(findings::answer_label_key(
                            answer,
                            current_record,
                            current_size,
                        )),
                        String::new(),
                    )
                });
            }
        }

        let scope_value = match self.scan.scope {
            EditScope::Page => fill(
                strings.text("scanCleanup.settings.tabs.page"),
                &[("page", page.to_string())],
            ),
            EditScope::Selected => fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            ),
            EditScope::All => t("scanCleanup.settings.applyScopes.allPages"),
        };
        rows.push(row(
            Act::PageScope,
            t("scanCleanup.settings.override"),
            scope_value,
        ));
        rows.push(row(
            Act::CopyToScope,
            t("scanCleanup.settings.applyThisPageTo"),
            t(copy_scope_key(self.scan.copy_scope)),
        ));

        let rotation_val = match resolve_mixed(scope_overrides.iter().map(|p| p.rotation_degrees)) {
            ScopeValue::Uniform(deg) => fill(
                strings.text("scanCleanup.settings.rotationDegrees"),
                &[("value", deg.to_string())],
            ),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let layout_val = match resolve_mixed(scope_overrides.iter().map(|p| p.layout_override)) {
            ScopeValue::Uniform(layout) => t(page_layout_key(layout)),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let output_val = match resolve_mixed(scope_overrides.iter().map(|p| p.output_mode_override))
        {
            ScopeValue::Uniform(None) => t("scanCleanup.pages.outputModeFollowDocument"),
            ScopeValue::Uniform(Some(mode)) => t(output_key(mode)),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let (include_toggled, include_val) =
            match resolve_mixed(scope_overrides.iter().map(|p| !p.excluded)) {
                ScopeValue::Uniform(included) => (
                    if included {
                        accesskit::Toggled::True
                    } else {
                        accesskit::Toggled::False
                    },
                    on_off(included),
                ),
                ScopeValue::Mixed | ScopeValue::Empty => {
                    (accesskit::Toggled::Mixed, mixed_label.clone())
                }
            };

        let skew_val = match resolve_mixed(scope_overrides.iter().map(|p| p.manual_skew_degrees)) {
            ScopeValue::Uniform(None) => t("scanCleanup.settings.automatic"),
            ScopeValue::Uniform(Some(deg)) => format!("{deg:+.1}°"),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };

        rows.extend([
            row(
                Act::Rotation,
                t("scanCleanup.settings.rotation"),
                rotation_val,
            ),
            Row {
                enabled: !options.preserve_original_quality,
                ..row(
                    Act::PageSkew,
                    t("scanCleanup.settings.manualSkew"),
                    skew_val,
                )
            },
            row(Act::PageLayout, t("scanCleanup.layout.label"), layout_val),
        ]);
        let cutter_x =
            self.scan_cutter_x(self.scan_current_preview(), &page_override, current_record);
        if let Some(x) = cutter_x {
            let mode_label = t(if page_override.manual_split.is_some() {
                "scanCleanup.settings.manual"
            } else {
                "scanCleanup.settings.automatic"
            });
            rows.push(row(
                Act::ManualSplit,
                t("scanCleanup.settings.manualSplit"),
                format!("{:.1}% · {mode_label}", x * 100.0),
            ));
        }
        rows.extend([
            row(
                Act::PageOutput,
                t("scanCleanup.output.pageLabel"),
                output_val,
            ),
            Row {
                toggled: Some(include_toggled),
                ..row(
                    Act::Include,
                    t("scanCleanup.pages.includeInOutput"),
                    include_val,
                )
            },
        ]);
        for side in Side::ALL {
            let side_val = match resolve_mixed(scope_overrides.iter().map(|p| {
                let m = p.margins_mm.unwrap_or(options.margins_mm);
                match side {
                    Side::Left => m.left_mm,
                    Side::Top => m.top_mm,
                    Side::Right => m.right_mm,
                    Side::Bottom => m.bottom_mm,
                }
            })) {
                ScopeValue::Uniform(mm) => format!("{mm}"),
                ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
            };
            rows.push(row(Act::PageMargin(side), t(side.margin_key()), side_val));
        }
        let has_page_margins = scope_overrides.iter().any(|p| p.margins_mm.is_some());
        if has_page_margins {
            rows.push(row(
                Act::ResetPageMargins,
                t("scanCleanup.settings.resetToDocument"),
                String::new(),
            ));
        }
        let placement_halves: Vec<Half> = self
            .scan_current_preview()
            .filter(|shown| !shown.outputs.is_empty())
            .map(|shown| shown.outputs.iter().map(|o| o.half).collect())
            .unwrap_or_else(|| vec![Half::Full]);
        for half in placement_halves {
            let placement_val = match resolve_mixed(
                scope_overrides
                    .iter()
                    .map(|p| p.placement_overrides.get(half).copied()),
            ) {
                ScopeValue::Uniform(None) => t("scanCleanup.pages.outputModeFollowDocument"),
                ScopeValue::Uniform(Some(alignment)) => t(alignment_key(alignment)),
                ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
            };
            rows.push(row(
                Act::PagePlacement(half),
                format!(
                    "{} · {}",
                    t("scanCleanup.settings.contentPlacement"),
                    t(half_key(half))
                ),
                placement_val,
            ));
        }
        let effective_output = page_override
            .output_mode_override
            .unwrap_or(options.output_mode);
        let zone_mode_val = match self.scan.zone_mode {
            ZoneToolMode::Off => t("scanCleanup.settingsBadges.values.disabled"),
            ZoneToolMode::Picture => t("scanCleanup.zones.picture"),
            ZoneToolMode::Fill => t("scanCleanup.zones.fill"),
        };
        let zone_notice = if !page_override.manual_zones.picture.is_empty()
            && !matches!(effective_output, OutputMode::Mixed | OutputMode::Auto)
        {
            Some(t("scanCleanup.zones.mixedNote"))
        } else if self.scan.zone_mode != ZoneToolMode::Off && page_override.manual_zones.is_empty()
        {
            Some(t("scanCleanup.zones.emptyHint"))
        } else {
            None
        };
        rows.push(Row {
            enabled: !options.preserve_original_quality,
            notice: zone_notice,
            ..row(Act::ZoneMode, t("scanCleanup.zones.toggle"), zone_mode_val)
        });
        if !options.preserve_original_quality
            && (self.scan.zone_mode == ZoneToolMode::Picture
                || !page_override.manual_zones.picture.is_empty())
        {
            let active_layer = match self.scan.selected_zone {
                Some((ZoneKind::Picture, idx)) => page_override
                    .manual_zones
                    .picture
                    .get(idx)
                    .map_or(self.scan.zone_layer, |z| z.layer),
                _ => self.scan.zone_layer,
            };
            rows.push(row(
                Act::ZoneLayer,
                t("scanCleanup.zones.advanced.layerLabel"),
                t(zone_layer_key(active_layer)),
            ));
        }
        if !options.preserve_original_quality && self.scan.zone_mode != ZoneToolMode::Off {
            let kind_label = match self.scan.zone_mode {
                ZoneToolMode::Picture => t("scanCleanup.zones.picture"),
                ZoneToolMode::Fill => t("scanCleanup.zones.fill"),
                ZoneToolMode::Off => String::new(),
            };
            rows.push(row(
                Act::AddZone,
                format!("+ {} · {kind_label}", t("scanCleanup.zones.kindLabel")),
                String::new(),
            ));
        }
        for (idx, zone) in page_override.manual_zones.picture.iter().enumerate() {
            let label = fill(
                strings.text("scanCleanup.zones.zoneLabel"),
                &[
                    ("number", (idx + 1).to_string()),
                    ("kind", t("scanCleanup.zones.picture")),
                ],
            );
            rows.push(row(
                Act::ZoneItem(ZoneKind::Picture, idx),
                label,
                t(zone_layer_key(zone.layer)),
            ));
        }
        let pic_count = page_override.manual_zones.picture.len();
        for idx in 0..page_override.manual_zones.fill.len() {
            let label = fill(
                strings.text("scanCleanup.zones.zoneLabel"),
                &[
                    ("number", (pic_count + idx + 1).to_string()),
                    ("kind", t("scanCleanup.zones.fill")),
                ],
            );
            rows.push(row(
                Act::ZoneItem(ZoneKind::Fill, idx),
                label,
                String::new(),
            ));
        }
        if !page_override.manual_zones.is_empty() {
            rows.push(row(
                Act::DeleteZone,
                t("scanCleanup.zones.delete"),
                String::new(),
            ));
        }
        if let Some(shown) = self.scan_current_preview() {
            for output in &shown.outputs {
                if output.content.is_none() {
                    continue;
                }
                let half = output.half;
                let half_text = t(half_key(half));
                let manual = page_override.manual_content_boxes.get(half).is_some();
                rows.push(row(
                    Act::ContentBox(half),
                    format!("{} · {half_text}", t("scanCleanup.settings.contentBox")),
                    t(if manual {
                        "scanCleanup.settings.manual"
                    } else {
                        "scanCleanup.settings.automatic"
                    }),
                ));
                let area = self.scan_box(shown, output, &page_override);
                for side in Side::ALL {
                    let label = fill(
                        strings.text("scanCleanup.preview.resizeContent"),
                        &[
                            ("half", half_text.clone()),
                            ("direction", t(side.direction_key())),
                        ],
                    );
                    let value = area.map_or_else(String::new, |area| {
                        format!("{:.1}%", area.side(side) * 100.0)
                    });
                    rows.push(Row {
                        enabled: area.is_some(),
                        ..row(Act::Edge(half, side), label, value)
                    });
                }
            }
        }
        let (reset_label, reset_enabled) = match self.scan_scope_pages() {
            None => (
                t("scanCleanup.settings.resetPage"),
                !options.page_override_defaults.is_default() || !options.page_overrides.is_empty(),
            ),
            Some(pages) if pages.len() >= 2 => (
                fill(
                    strings.text("scanCleanup.settings.resetPages"),
                    &[("count", pages.len().to_string())],
                ),
                pages.iter().any(|p| options.page_overrides.contains_key(p)),
            ),
            Some(_) => (
                t("scanCleanup.settings.resetPage"),
                options.page_overrides.contains_key(&page),
            ),
        };
        rows.push(Row {
            enabled: reset_enabled,
            ..row(Act::ResetPage, reset_label, String::new())
        });
        rows
    }

    /// Applies a row: `delta` is -1 or 1 for Left and Right, 0 for Enter, Space or a click.
    pub(super) fn scan_apply(
        &mut self,
        act: Act,
        delta: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let forward = if delta == 0 { 1 } else { delta };
        let page = self.scan.page;
        match act {
            Act::Back => {
                if delta == 0 {
                    self.close_scan(window, cx)
                }
            }
            Act::Undo | Act::Redo => {
                if delta == 0 {
                    self.scan_step(act == Act::Redo, cx)
                }
            }
            Act::ZoomOut => {
                if delta == 0 {
                    self.scan_set_zoom(self.scan.zoom - PREVIEW_ZOOM_STEP, cx);
                }
            }
            Act::ZoomReset => {
                if delta == 0 {
                    let target = if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
                        2.0
                    } else {
                        PREVIEW_ZOOM_MIN
                    };
                    self.scan_set_zoom(target, cx);
                }
            }
            Act::ZoomIn => {
                if delta == 0 {
                    self.scan_set_zoom(self.scan.zoom + PREVIEW_ZOOM_STEP, cx);
                }
            }
            Act::Detection => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    let pages = self.scan_page_count();
                    shared.update(cx, |document, cx| {
                        if document.scan.detecting.is_some() {
                            document.stop_scan_detection(cx);
                        } else {
                            document.scan.retry();
                            document.ensure_scan_detection(pages, cx);
                        }
                    });
                }
            }
            Act::CleanUp | Act::CleanUpPage => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    let total = self.scan_page_count();
                    let pages = (act == Act::CleanUpPage).then(|| self.scan_selected_pages());
                    let source = cx.weak_entity();
                    let started = shared.update(cx, |document, cx| {
                        document.start_scan_run(pages.clone(), total, source, cx)
                    });
                    self.record(json!({"event": "scan-run", "pages": pages,
                        "refused": started.err()}));
                    self.scan.refused = started.err();
                }
            }
            Act::StopRun => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    shared.update(cx, |document, cx| document.stop_scan_run(cx));
                }
            }
            Act::Output => self.scan_edit(
                |o| o.output_mode = cycle(OutputMode::ALL, o.output_mode, forward),
                cx,
            ),
            Act::Binarization => self.scan_edit(
                |o| o.binarization = cycle(Binarization::ALL, o.binarization, forward),
                cx,
            ),
            Act::Layout => self.scan_edit(
                |o| o.layout_mode = cycle(LayoutMode::ALL, o.layout_mode, forward),
                cx,
            ),
            Act::ReadingOrder => self.scan_edit(
                |o| o.reading_order = cycle(ReadingOrder::ALL, o.reading_order, forward),
                cx,
            ),
            Act::Crop => self.scan_edit(|o| o.crop = !o.crop, cx),
            Act::SkipBlank => self.scan_edit(|o| o.skip_blank_pages = !o.skip_blank_pages, cx),
            Act::MatchSize => self.scan_edit(|o| o.match_page_size = !o.match_page_size, cx),
            Act::Alignment => self.scan_edit(
                |o| o.page_alignment = cycle(Alignment::ALL, o.page_alignment, forward),
                cx,
            ),
            Act::Margin(side) => {
                if delta != 0 {
                    self.scan_edit(
                        |o| {
                            let m = &mut o.margins_mm;
                            let value = match side {
                                Side::Left => &mut m.left_mm,
                                Side::Top => &mut m.top_mm,
                                Side::Right => &mut m.right_mm,
                                Side::Bottom => &mut m.bottom_mm,
                            };
                            *value = (value.round() + f64::from(delta)).clamp(0.0, MARGIN_MAX_MM);
                            *m = Margins::clamped(*m);
                        },
                        cx,
                    )
                }
            }
            Act::Lossless => self.scan_edit(
                |o| o.preserve_original_quality = !o.preserve_original_quality,
                cx,
            ),
            Act::Illumination => {
                self.scan_edit(|o| o.normalize_illumination = !o.normalize_illumination, cx)
            }
            Act::Dewarp => self.scan_edit(|o| o.auto_dewarp = !o.auto_dewarp, cx),
            Act::DewarpDepth => {
                if delta == 0 {
                    self.scan_edit(|o| o.auto_dewarp_depth = None, cx);
                } else {
                    self.scan_edit(
                        |o| {
                            o.auto_dewarp_depth =
                                Some(step_dewarp_depth(o.auto_dewarp_depth, delta))
                        },
                        cx,
                    );
                }
            }
            Act::Despeckle => self.scan_edit(
                |o| o.despeckle_level = cycle(Despeckle::ALL, o.despeckle_level, forward),
                cx,
            ),
            Act::Thickness => {
                if delta != 0 {
                    self.scan_edit(
                        |o| o.thickness = (o.thickness + delta as i8).clamp(-5, 5),
                        cx,
                    )
                }
            }
            Act::ResetDocument => {
                if delta == 0 {
                    self.scan_edit(|o| *o = Options::default(), cx)
                }
            }
            Act::Page => self.scan_page_to(page.saturating_add_signed(forward), cx),
            Act::PrevFlagged | Act::NextFlagged => {
                if delta == 0
                    && let Some(shared) = self.shared()
                {
                    let document = shared.read(cx);
                    let flagged = findings::flagged_pages(
                        self.scan_page_count(),
                        document.scan.current(document.generation).map(Arc::as_ref),
                        &document.scan.options,
                        &document.scan.acknowledged_size_pages,
                    );
                    if let Some(target) =
                        findings::step_flagged_page(page, &flagged, act == Act::NextFlagged)
                    {
                        self.scan_page_to(target, cx);
                    }
                }
            }
            Act::FindingAction(answer) => {
                if delta == 0 {
                    match answer {
                        FindingAnswer::CheckCrop(half) => {
                            let rows = self.scan_rows(cx);
                            if let Some(target_row) = rows
                                .iter()
                                .position(|r| r.act == Act::ContentBox(half))
                                .or_else(|| {
                                    rows.iter()
                                        .position(|r| r.act == Act::Edge(half, Side::Left))
                                })
                            {
                                self.scan.row = target_row;
                                self.record(json!({"event": "scan-finding-check-crop", "page": page, "half": half.id()}));
                            }
                        }
                        FindingAnswer::KeepThisSize => {
                            if let Some(shared) = self.shared().cloned() {
                                shared.update(cx, |document, cx| {
                                    if document.scan.acknowledge_size_page(page) {
                                        cx.notify();
                                    }
                                });
                                self.record(
                                    json!({"event": "scan-finding-keep-size", "page": page}),
                                );
                            }
                        }
                        other => {
                            let record = self.shared().and_then(|shared| {
                                let doc = shared.read(cx);
                                doc.scan
                                    .current(doc.generation)
                                    .and_then(|r| r.page(page))
                                    .cloned()
                            });
                            self.scan_edit(
                                |options| {
                                    options.edit_page(page, |p| {
                                        findings::apply_override_answer(other, record.as_ref(), p);
                                    })
                                },
                                cx,
                            );
                            self.record(json!({"event": "scan-finding-answer", "page": page, "answer": format!("{other:?}")}));
                        }
                    }
                }
            }
            Act::PageScope => {
                self.scan.scope = cycle(EditScope::ALL, self.scan.scope, forward);
                self.record(
                    json!({"event": "scan-scope", "scope": format!("{:?}", self.scan.scope)}),
                );
            }
            Act::CopyToScope => {
                if delta != 0 {
                    self.scan.copy_scope = cycle(CopyScope::ALL, self.scan.copy_scope, delta);
                } else {
                    let total = self.scan_page_count();
                    let selected = self.scan_selected_pages();
                    let copy_scope = self.scan.copy_scope;
                    self.scan_edit(
                        |o| o.copy_page_to_scope(page, total, &selected, copy_scope),
                        cx,
                    );
                    self.record(json!({"event": "scan-copy-scope", "page": page, "scope": format!("{copy_scope:?}")}));
                }
            }
            Act::Rotation => {
                let options = self.scan_options(cx);
                let current = options.page(page).rotation_degrees;
                let turn = (i32::from(current) + 90 * forward).rem_euclid(360) as u16;
                self.scan_edit_scope(|p| p.rotate_to(turn), cx);
            }
            Act::PageSkew => {
                if delta == 0 {
                    self.scan_edit_scope(|p| p.manual_skew_degrees = None, cx);
                } else {
                    let options = self.scan_options(cx);
                    let next = step_manual_skew(options.page(page).manual_skew_degrees, delta);
                    self.scan_edit_scope(|p| p.manual_skew_degrees = Some(next), cx);
                }
            }
            Act::PageLayout => {
                let options = self.scan_options(cx);
                let next = cycle(PageLayout::ALL, options.page(page).layout_override, forward);
                self.scan_edit_scope(|p| p.layout_override = next, cx);
            }
            Act::ManualSplit => {
                if delta == 0 {
                    self.scan_edit(|o| o.edit_page(page, |p| p.manual_split = None), cx);
                    self.record(json!({"event": "scan-cutter-reset", "page": page}));
                } else {
                    let options = self.scan_options(cx);
                    let own = options.page(page);
                    let record = self.shared().and_then(|shared| {
                        let doc = shared.read(cx);
                        doc.scan
                            .current(doc.generation)
                            .and_then(|r| r.page(page))
                            .cloned()
                    });
                    let base = self
                        .scan_cutter_x(self.scan_current_preview(), &own, record.as_ref())
                        .unwrap_or(0.5);
                    let next_x = clamp_split_x(base + NUDGE * f64::from(delta));
                    let rotation = own.rotation_degrees;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| {
                                p.manual_split = Some(Split {
                                    x_normalized: next_x,
                                    rotation_degrees: rotation,
                                });
                            })
                        },
                        cx,
                    );
                    self.record(json!({"event": "scan-cutter", "page": page, "x": next_x}));
                }
            }
            Act::PageOutput => {
                let options = self.scan_options(cx);
                let all: Vec<Option<OutputMode>> = std::iter::once(None)
                    .chain(OutputMode::ALL[1..].iter().copied().map(Some))
                    .collect();
                let next = cycle(&all, options.page(page).output_mode_override, forward);
                self.scan_edit_scope(|p| p.output_mode_override = next, cx);
            }
            Act::Include => {
                let options = self.scan_options(cx);
                let scope_overrides = self.scan_scope_overrides(&options);
                let next_excluded = match resolve_mixed(scope_overrides.iter().map(|p| !p.excluded))
                {
                    ScopeValue::Uniform(included) => included,
                    ScopeValue::Mixed | ScopeValue::Empty => false,
                };
                self.scan_edit_scope(|p| p.excluded = next_excluded, cx);
            }
            Act::PageMargin(side) => {
                if delta != 0 {
                    let doc_margins = self.scan_options(cx).margins_mm;
                    self.scan_edit_scope(
                        |p| {
                            let mut m = p.margins_mm.unwrap_or(doc_margins);
                            let value = match side {
                                Side::Left => &mut m.left_mm,
                                Side::Top => &mut m.top_mm,
                                Side::Right => &mut m.right_mm,
                                Side::Bottom => &mut m.bottom_mm,
                            };
                            *value = (value.round() + f64::from(delta)).clamp(0.0, MARGIN_MAX_MM);
                            p.margins_mm = Some(m.clamped());
                        },
                        cx,
                    );
                }
            }
            Act::ResetPageMargins => {
                if delta == 0 {
                    self.scan_edit_scope(|p| p.margins_mm = None, cx);
                }
            }
            Act::PagePlacement(half) => {
                let options = self.scan_options(cx);
                let all: Vec<Option<Alignment>> = std::iter::once(None)
                    .chain(Alignment::ALL.iter().copied().map(Some))
                    .collect();
                let current = options.page(page).placement_overrides.get(half).copied();
                let next = cycle(&all, current, forward);
                self.scan_edit_scope(|p| p.placement_overrides.set(half, next), cx);
            }
            Act::ZoneMode => {
                self.scan.zone_mode = cycle(ZoneToolMode::ALL, self.scan.zone_mode, forward);
                self.scan.zone_drag = None;
                self.record(
                    json!({"event": "scan-zone-mode", "mode": format!("{:?}", self.scan.zone_mode)}),
                );
            }
            Act::ZoneLayer => {
                let next = cycle(PictureZoneLayer::ALL, self.scan.zone_layer, forward);
                self.scan.zone_layer = next;
                if let Some((ZoneKind::Picture, idx)) = self.scan.selected_zone {
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| {
                                if let Some(zone) = p.manual_zones.picture.get_mut(idx) {
                                    zone.layer = next;
                                }
                            })
                        },
                        cx,
                    );
                }
            }
            Act::AddZone => {
                if delta == 0 && self.scan.zone_mode != ZoneToolMode::Off {
                    let options = self.scan_options(cx);
                    let rotation = options.page(page).rotation_degrees;
                    let poly = ZonePolygon::rectangle(0.25, 0.25, 0.5, 0.5, rotation);
                    let mode = self.scan.zone_mode;
                    let layer = self.scan.zone_layer;
                    let mut new_sel = None;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| match mode {
                                ZoneToolMode::Picture => {
                                    p.manual_zones.picture.push(PictureZone {
                                        polygon: poly.clone(),
                                        layer,
                                    });
                                    new_sel =
                                        Some((ZoneKind::Picture, p.manual_zones.picture.len() - 1));
                                }
                                ZoneToolMode::Fill => {
                                    p.manual_zones.fill.push(poly.clone());
                                    new_sel = Some((ZoneKind::Fill, p.manual_zones.fill.len() - 1));
                                }
                                ZoneToolMode::Off => {}
                            })
                        },
                        cx,
                    );
                    self.scan.selected_zone = new_sel;
                    self.record(json!({"event": "scan-zone-added", "page": page, "mode": format!("{mode:?}")}));
                }
            }
            Act::ZoneItem(kind, idx) => {
                if delta == 0 {
                    self.scan.selected_zone = Some((kind, idx));
                    if kind == ZoneKind::Picture
                        && let Some(layer) = self
                            .scan_options(cx)
                            .page(page)
                            .manual_zones
                            .picture
                            .get(idx)
                            .map(|z| z.layer)
                    {
                        self.scan.zone_layer = layer;
                    }
                }
            }
            Act::DeleteZone => {
                if delta == 0 {
                    let selected = self.scan.selected_zone;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| match selected {
                                Some((ZoneKind::Picture, idx))
                                    if idx < p.manual_zones.picture.len() =>
                                {
                                    p.manual_zones.picture.remove(idx);
                                }
                                Some((ZoneKind::Fill, idx)) if idx < p.manual_zones.fill.len() => {
                                    p.manual_zones.fill.remove(idx);
                                }
                                _ => {
                                    if !p.manual_zones.fill.is_empty() {
                                        p.manual_zones.fill.pop();
                                    } else {
                                        p.manual_zones.picture.pop();
                                    }
                                }
                            })
                        },
                        cx,
                    );
                    self.scan.selected_zone = None;
                    self.record(json!({"event": "scan-zone-deleted", "page": page}));
                }
            }
            Act::ContentBox(half) => {
                if delta == 0 {
                    self.scan_edit(
                        |o| o.edit_page(page, |p| p.manual_content_boxes.set(half, None)),
                        cx,
                    )
                }
            }
            Act::Edge(half, side) => {
                if delta == 0 {
                    return;
                }
                let Some(shown) = self.scan_current_preview() else {
                    return;
                };
                let Some(output) = shown.outputs.iter().find(|o| o.half == half) else {
                    return;
                };
                let options = self.scan_options(cx);
                let Some(area) = self.scan_box(shown, output, &options.page(page)) else {
                    return;
                };
                let moved = area.with_side(
                    side,
                    area.side(side) + NUDGE * f64::from(delta),
                    output.region,
                );
                self.scan_commit_box(half, moved, cx);
            }
            Act::ResetPage => {
                if delta == 0 {
                    let target = self.scan_scope_pages();
                    self.scan_edit(
                        |o| match &target {
                            None => {
                                o.page_override_defaults = PageOverride::default();
                                o.page_overrides.clear();
                            }
                            Some(pages) => o.reset_pages(pages.iter().copied()),
                        },
                        cx,
                    )
                }
            }
        }
        cx.notify();
    }

    pub(super) fn scan_rail(
        &self,
        rows: Vec<Row>,
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.scan.row.min(rows.len().saturating_sub(1));
        let mut rail = div()
            .id("scan-settings")
            .role(Role::List)
            .aria_label(SharedString::from(text(cx, "scanCleanup.settings.title")))
            .flex()
            .flex_col()
            .map(|s| {
                if self.scan.narrow {
                    s.flex_1().min_h(px(NARROW_SETTINGS_HEIGHT)).border_t_1()
                } else {
                    s.flex_none().w(px(RAIL)).h_full().min_h_0().border_r_1()
                }
            })
            .gap_1()
            .p_2()
            .border_color(theme.border)
            .overflow_y_scroll();
        for (index, row) in rows.into_iter().enumerate() {
            if matches!(
                row.act,
                Act::Back
                    | Act::Undo
                    | Act::Redo
                    | Act::ZoomOut
                    | Act::ZoomReset
                    | Act::ZoomIn
                    | Act::Detection
                    | Act::CleanUp
                    | Act::CleanUpPage
                    | Act::StopRun
            ) {
                continue;
            }
            if let Some(section) = row.section.clone() {
                rail = rail.child(
                    div()
                        .id(("scan-section", index))
                        .role(Role::Heading)
                        .pt_2()
                        .text_sm()
                        .text_color(theme.muted)
                        .child(section),
                );
            }
            if let Some(notice) = row.notice.clone() {
                rail = rail.child(
                    div()
                        .id(("scan-finding-notice", index))
                        .role(Role::Status)
                        .aria_label(SharedString::from(notice.clone()))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.warning)
                        .text_xs()
                        .text_color(theme.warning)
                        .whitespace_normal()
                        .child(notice),
                );
            }
            rail = rail.child(self.scan_row(index, row, focused && index == selected, theme, cx));
        }
        rail.into_any_element()
    }

    pub(super) fn scan_row(
        &self,
        index: usize,
        row: Row,
        current: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let act = row.act;
        let steps = !matches!(
            act,
            Act::Back
                | Act::Undo
                | Act::Redo
                | Act::ZoomOut
                | Act::ZoomReset
                | Act::ZoomIn
                | Act::Detection
                | Act::CleanUp
                | Act::CleanUpPage
                | Act::StopRun
                | Act::ResetDocument
                | Act::ResetPage
                | Act::ResetPageMargins
                | Act::PrevFlagged
                | Act::NextFlagged
                | Act::FindingAction(_)
                | Act::AddZone
                | Act::ZoneItem(_, _)
                | Act::DeleteZone
                | Act::ContentBox(_)
        ) && row.toggled.is_none();
        let aria = if row.value.is_empty() {
            row.label.clone()
        } else {
            format!("{} {}", row.label, row.value)
        };
        let role = if row.toggled.is_some() {
            Role::CheckBox
        } else if steps {
            Role::SpinButton
        } else {
            Role::Button
        };
        let arrow = |id: &'static str, glyph: &'static str, delta: i32| {
            div()
                .id(SharedString::from(format!("{}-{id}", act.id())))
                .role(Role::Button)
                .aria_label(SharedString::from(text(
                    cx,
                    if delta < 0 {
                        "common.decrement"
                    } else {
                        "common.increment"
                    },
                )))
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(move |s| s.bg(theme.selected))
                .child(glyph)
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.scan.row = index;
                    viewer.scan_apply(act, delta, window, cx);
                    cx.stop_propagation();
                }))
        };
        let mut value = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .ml_auto()
            .max_w_full()
            .text_color(theme.primary);
        if steps && row.enabled {
            value = value.child(arrow("less", "‹", -1));
        }
        value = value.child(div().min_w_0().whitespace_normal().child(row.value));
        if steps && row.enabled {
            value = value.child(arrow("more", "›", 1));
        }
        div()
            .id(act.id())
            .role(role)
            .aria_label(SharedString::from(aria))
            .aria_selected(current)
            .when_some(row.toggled, |s, toggled| s.aria_toggled(toggled))
            .when(current, |s| s.bg(theme.selected).aria_active_descendant())
            .flex()
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap_x_2()
            .gap_y_0p5()
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .when(!row.enabled, |s| s.opacity(0.45))
            .child(div().max_w_full().whitespace_normal().child(row.label))
            .child(value)
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                window.prevent_default()
            })
            .when(row.enabled, |s| {
                s.cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.scan.active_placement = None;
                        viewer.scan.row = index;
                        if !steps
                            || matches!(
                                act,
                                Act::Output
                                    | Act::Binarization
                                    | Act::Layout
                                    | Act::ReadingOrder
                                    | Act::Alignment
                                    | Act::Despeckle
                                    | Act::DewarpDepth
                                    | Act::PageScope
                                    | Act::CopyToScope
                                    | Act::Rotation
                                    | Act::PageSkew
                                    | Act::PageLayout
                                    | Act::ManualSplit
                                    | Act::PageOutput
                                    | Act::PagePlacement(_)
                                    | Act::ZoneMode
                                    | Act::ZoneLayer
                            )
                        {
                            viewer.scan_apply(act, 0, window, cx);
                        }
                    }))
            })
            .into_any_element()
    }
}
