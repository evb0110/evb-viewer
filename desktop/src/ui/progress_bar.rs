#![allow(dead_code)] // Shared UI primitive for Tracks D, H, J, and K.
//! Determinate and indeterminate progress bar: Stable's `AppProgressBar`
//! (`inline` pill bar and `edge` 2 px hairline bar, light and dark).
//!
//! Fixed height across determinate and indeterminate states so switching from
//! indeterminate preparation to counted progress never shifts layout.

use super::tokens::{self, DROP_INDICATOR_HEIGHT, RADIUS_FULL, RANGE_TRACK_HEIGHT};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    App, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels, RenderOnce, Role,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
    relative, rgba,
};

/// Presentation matching Stable's `AppProgressBar`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProgressBarVariant {
    /// Rounded 4 px bar inside a dialog, card, or panel.
    #[default]
    Inline,
    /// Rounded 8 px bar that stands alone where a button was.
    Wide,
    /// Flat 2 px hairline along the top edge of a toolbar or preview surface.
    Edge,
}

/// Stable's `AppProgressBar` (`value = Some(0.0..=1.0)` determinate, `None` indeterminate).
#[derive(IntoElement)]
pub struct ProgressBar {
    id: ElementId,
    label: SharedString,
    value: Option<f32>,
    variant: ProgressBarVariant,
    width: Option<Pixels>,
}

impl ProgressBar {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value: None,
            variant: ProgressBarVariant::Inline,
            width: None,
        }
    }

    /// Sets determinate fraction in `0.0..=1.0`, or `None` for indeterminate.
    pub fn value(mut self, value: Option<f32>) -> Self {
        self.value = value.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
        self
    }

    pub fn variant(mut self, variant: ProgressBarVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }
}

impl RenderOnce for ProgressBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let s = |v: f32| px(v * scale);

        let (height, radius, track_bg, indicator_bg): (Pixels, Pixels, Hsla, Hsla) =
            match self.variant {
                ProgressBarVariant::Inline | ProgressBarVariant::Wide => (
                    s(if self.variant == ProgressBarVariant::Wide {
                        2.0 * RANGE_TRACK_HEIGHT
                    } else {
                        RANGE_TRACK_HEIGHT
                    }),
                    s(RADIUS_FULL),
                    rgba(palette.progress_track).into(),
                    rgba(palette.progress_indicator).into(),
                ),
                ProgressBarVariant::Edge => (
                    s(DROP_INDICATOR_HEIGHT),
                    px(0.),
                    theme.primary.opacity(if dark { 0.14 } else { 0.10 }),
                    rgba(palette.progress_indicator).into(),
                ),
            };

        // 100 is said only of a full bar.
        let percent = self.value.map(|v| {
            let percent = f64::from((v * 100.0).round());
            if v < 1.0 { percent.min(99.0) } else { percent }
        });

        let indicator = match self.value {
            Some(fraction) => super::motion::glide(
                div()
                    .debug_selector(|| format!("{}-fill", self.id))
                    .h_full()
                    .rounded(radius)
                    .bg(indicator_bg),
                "fill",
                fraction,
                |fill, fraction| fill.w(relative(fraction)),
            )
            .into_any_element(),
            None if cx.reduce_motion() => div()
                .size_full()
                .rounded(radius)
                .bg(indicator_bg)
                .opacity(tokens::OPACITY_MUTED)
                .into_any_element(),
            None => {
                let soft = self.variant == ProgressBarVariant::Edge;
                super::motion::sweep(track_bg, indicator_bg, radius, soft).into_any_element()
            }
        };
        let sweeps = self.value.is_none() && !cx.reduce_motion();

        div()
            .id(self.id.clone())
            .debug_selector(|| self.id.to_string())
            .role(Role::ProgressIndicator)
            .aria_label(self.label)
            .when_some(percent, |bar, pct| {
                bar.aria_min_numeric_value(0.)
                    .aria_max_numeric_value(100.)
                    .aria_numeric_value(pct)
            })
            .relative()
            .overflow_hidden()
            .when_some(self.width, |el, w| el.w(w))
            .when(self.width.is_none(), |el| el.w_full())
            .h(height)
            .rounded(radius)
            .when(!sweeps, |bar| bar.bg(track_bg))
            .child(indicator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, TestAppContext, VisualTestContext, size};

    struct ProgressHarness {
        value: Option<f32>,
    }

    impl Render for ProgressHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.))
                .w(px(240.))
                .child(ProgressBar::new("prog-inline", "Cleaning pages").value(self.value))
                .child(
                    ProgressBar::new("prog-edge", "Refreshing preview")
                        .variant(ProgressBarVariant::Edge)
                        .value(self.value),
                )
        }
    }

    #[gpui::test]
    fn progress_bar_keeps_constant_height_between_indeterminate_and_determinate(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let handle = cx.open_window(size(px(280.), px(80.)), |_, _| ProgressHarness {
            value: None,
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let inline_indet = cx.debug_bounds("prog-inline").unwrap();
        let edge_indet = cx.debug_bounds("prog-edge").unwrap();
        assert_eq!(inline_indet.size.height, px(RANGE_TRACK_HEIGHT));
        assert_eq!(edge_indet.size.height, px(DROP_INDICATOR_HEIGHT));

        view.update(&mut cx, |h, cx| {
            h.value = Some(0.5);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let inline_det = cx.debug_bounds("prog-inline").unwrap();
        let edge_det = cx.debug_bounds("prog-edge").unwrap();
        assert_eq!(inline_det, inline_indet);
        assert_eq!(edge_det, edge_indet);

        let fill = cx.debug_bounds("prog-inline-fill").unwrap();
        assert!((f32::from(fill.size.width) - f32::from(inline_det.size.width) * 0.5).abs() < 1.0);
    }

    #[gpui::test]
    fn the_fill_glides_to_a_new_value_and_then_rests(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Settings::load(None)));
        for reduce in [false, true] {
            cx.update(|cx| cx.set_reduce_motion(reduce));
            let handle = cx.open_window(size(px(280.), px(80.)), |_, _| ProgressHarness {
                value: Some(0.2),
            });
            let view = handle.entity(cx).unwrap();
            let mut cx = VisualTestContext::from_window(handle.into(), cx);
            cx.run_until_parked();
            // Frames asked for, and how far the bar is filled once they are drawn.
            let frame = |cx: &mut VisualTestContext| {
                cx.background_executor
                    .advance_clock(std::time::Duration::from_millis(16));
                let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.run_until_parked();
                let mut width = |id| f32::from(cx.debug_bounds(id).unwrap().size.width);
                (asked, width("prog-inline-fill") / width("prog-inline"))
            };
            let near = |a: f32, b: f32| (a - b).abs() < 0.01;
            let (asked, filled) = frame(&mut cx);
            assert!(
                asked == 0 && near(filled, 0.2),
                "it starts in place: {filled}"
            );

            view.update(&mut cx, |bar, cx| {
                bar.value = Some(0.8);
                cx.notify();
            });
            cx.run_until_parked();
            let steps: Vec<f32> = (0..30).map(|_| frame(&mut cx).1).collect();
            assert!(steps.is_sorted());
            let between = steps.iter().filter(|&&at| at > 0.21 && at < 0.79).count();
            assert_eq!(between > 5, !reduce, "{steps:?}");
            let (asked, filled) = frame(&mut cx);
            assert!(
                asked == 0 && near(filled, 0.8),
                "it rests: {asked}, {filled}"
            );
        }
    }
}
