//! Stable's motion for surfaces that open: its durations and `--app-ease-out`, as a fade.
//!
//! Stable also scales a surface from 0.95. GPUI cannot transform a painted tree, and moving the
//! element would move its hit areas, so only the opacity changes: layout, hit areas and focus
//! are final from the first frame. GPUI skips all of it under [`App::reduce_motion`], and asks
//! for no more frames once a surface is fully there.

use super::tokens::{DURATION_MENU, DURATION_OVERLAY, EASE_OUT};
use gpui::{
    Animation, AnimationElement, AnimationExt as _, App, Context, Div, ElementId, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SpringAnimation,
    SpringAnimationElement, SpringConfig, Styled, Svg, Task, TimedTransformation, Transformation,
    canvas, div, fill, percentage, point, px, svg,
};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

/// Shared reveal delay for loading indicators across the whole app. Fast
/// operations finishing within 300 ms never flash a loading indicator.
pub(crate) const LOADING_REVEAL_DELAY: Duration = Duration::from_millis(300);

#[cfg(test)]
thread_local! {
    /// Set by a test whose readers send no tiles, so that a slow machine shows no indicator.
    pub(crate) static NO_LOADING_INDICATORS: Cell<bool> = const { Cell::new(false) };
}

/// One shared 300 ms reveal gate for any loading surface (entity or global).
#[derive(Default)]
pub(crate) struct DelayedLoading {
    since: Option<Instant>,
    _timer: Option<Task<()>>,
    /// The elapsed time a test set. It stands still, so a slow machine cannot run past it.
    #[cfg(test)]
    elapsed: Option<Duration>,
}

impl DelayedLoading {
    /// Updates whether an entity's surface is loading and returns `true` once
    /// it has been loading continuously for at least `LOADING_REVEAL_DELAY`.
    pub(crate) fn active<T: 'static>(&mut self, loading: bool, cx: &mut Context<T>) -> bool {
        if !loading {
            self.clear();
            return false;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        if self.is_shown() {
            self._timer = None;
            return true;
        }
        if self._timer.is_none() {
            let remaining = LOADING_REVEAL_DELAY.saturating_sub(since.elapsed());
            self._timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(remaining).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
        }
        false
    }

    /// Global-owner counterpart of [`Self::active`] that refreshes windows once
    /// `LOADING_REVEAL_DELAY` elapses.
    pub(crate) fn active_windows(&mut self, loading: bool, cx: &mut App) -> bool {
        if !loading {
            self.clear();
            return false;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        if self.is_shown() {
            self._timer = None;
            return true;
        }
        if self._timer.is_none() {
            let remaining = LOADING_REVEAL_DELAY.saturating_sub(since.elapsed());
            self._timer = Some(cx.spawn(async move |cx| {
                cx.background_executor().timer(remaining).await;
                cx.update(|cx| cx.refresh_windows());
            }));
        }
        false
    }

    /// Whether calling [`Self::active`] or [`Self::active_windows`] would mutate state,
    /// allowing global owners to avoid spurious `global_mut` observer notifications during render.
    pub(crate) fn needs_sync(&self, loading: bool) -> bool {
        if !loading {
            self.since.is_some() || self._timer.is_some()
        } else if self.is_shown() {
            self._timer.is_some()
        } else {
            self.since.is_none() || self._timer.is_none()
        }
    }

    pub(crate) fn is_shown(&self) -> bool {
        #[cfg(test)]
        if NO_LOADING_INDICATORS.get() {
            return false;
        }
        #[cfg(test)]
        if let Some(elapsed) = self.elapsed {
            return elapsed >= LOADING_REVEAL_DELAY;
        }
        self.since
            .is_some_and(|since| since.elapsed() >= LOADING_REVEAL_DELAY)
    }

    pub(crate) fn clear(&mut self) {
        self.since = None;
        self._timer = None;
        #[cfg(test)]
        {
            self.elapsed = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn force_elapsed_for_test(&mut self, elapsed: Duration) {
        self.since = Instant::now().checked_sub(elapsed).or(Some(Instant::now()));
        self.elapsed = Some(elapsed);
        self._timer = None;
    }
}

/// An icon of the set. The loading circle turns, as Stable's `app-spin`: GPUI moves it in the
/// picture it already has, so no view renders again for it, and it keeps its angle whatever
/// changes around it.
pub fn icon(name: &'static str, size: Pixels, color: Hsla) -> Div {
    let place = div().size(size).flex_none();
    if name != "ph:circle-notch" {
        return place.child(svg().path(name).size_full().text_color(color));
    }
    // Each step presents the whole window again: 30 a second look smooth at this size.
    let turn = TimedTransformation::rotation(Duration::from_secs(1), Transformation::default())
        .with_max_fps(30.);
    // GPUI draws specks along the edges of a turned picture. This one is half as large again
    // around the same circle, so its edges stay outside the clip.
    place.relative().overflow_hidden().child(
        svg()
            .path(name)
            .absolute()
            .top(-size / 4.)
            .left(-size / 4.)
            .size(size * 1.5)
            .text_color(color)
            .with_timed_transformation(turn),
    )
}

/// Fades in a menu, popover, select list or tooltip. `id` must be new for each opening that
/// can follow another without a frame between them.
pub fn menu_in<E: Styled + IntoElement + 'static>(
    surface: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    fade_in(surface, id, DURATION_MENU)
}

/// Fades in a dialog with its backdrop, or a toast.
pub fn overlay_in<E: Styled + IntoElement + 'static>(
    surface: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    fade_in(surface, id, DURATION_OVERLAY)
}

/// Moves a bar or a mark to `target` and follows it when it moves on, where Stable has a short
/// transition. It starts at rest: nothing moves when it first shows.
pub fn glide<E: IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
    target: f32,
    place: impl FnOnce(E, f32) -> E + 'static,
) -> SpringAnimationElement<E> {
    // Critically damped: nine tenths of the way in 130 ms, and never past the target.
    const SETTLE: SpringConfig = SpringConfig::new(900., 60., 1.);
    element.with_spring(id, SpringAnimation::new(SETTLE).to(target), place)
}

/// Turns the caret of a section between right (closed) and down (open).
pub fn caret(icon: Svg, open: bool) -> SpringAnimationElement<Svg> {
    let turn = if open { 0.25 } else { 0. };
    glide(icon.path("ph:caret-right"), "caret", turn, |icon, turn| {
        icon.with_transformation(Transformation::rotate(percentage(turn.clamp(0., 1.))))
    })
}

/// Stable's `app-progress-carousel`: half the bar runs through it every 2 s. GPUI moves it in the
/// picture it already has, so a long job renders nothing for it. The `soft` one fades at its ends.
pub fn sweep(track: Hsla, color: Hsla, radius: Pixels, soft: bool) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            // GPUI leaves out what starts outside the clip, so an empty lead reaches into it.
            const LEAD: Pixels = px(2.);
            let half = bounds.size.width / 2.;
            let size = gpui::size(half + LEAD, bounds.size.height);
            let (half_width, width) = (f32::from(half), f32::from(size.width));
            let height = f32::from(size.height);
            let paint = if soft { "url(#soft)" } else { "#000" };
            let rounding = f32::from(radius.min(size.height / 2.));
            let shape = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}"><linearGradient id="soft"><stop stop-opacity="0"/><stop offset=".3" stop-opacity=".55"/><stop offset=".7"/><stop offset="1" stop-opacity="0"/></linearGradient><rect width="{half_width}" height="{height}" rx="{rounding}" fill="{paint}"/></svg>"##
            );
            let at = |x| Transformation::translate(point(x, px(0.)));
            let mut runner = svg()
                .data(shape.as_bytes())
                .size_full()
                .text_color(color)
                .with_timed_transformation(
                    TimedTransformation::new(Duration::from_secs(2))
                        .from(at(-half))
                        .to(at(bounds.size.width)),
                )
                .into_any_element();
            runner.prepaint_as_root(bounds.origin, size.into(), window, cx);
            runner
        },
        move |bounds, mut runner, window, cx| {
            // One layer keeps the runner above the track wherever it is.
            window.paint_layer(|window| {
                window.paint_quad(fill(bounds, track).corner_radii(radius.min(bounds.size.height / 2.)));
                runner.paint(window, cx);
            });
        },
    )
    .size_full()
}

/// Stable's `snip-flash`: the mark of a captured region fades out over 400 ms.
pub fn flash(mark: Div) -> AnimationElement<Div> {
    mark.with_animation(
        "flash",
        Animation::new(Duration::from_millis(400)),
        |mark, x| {
            mark.opacity(if x < 0.35 {
                1. - 0.3 * ease_out(x / 0.35)
            } else {
                0.7 * (1. - ease_out((x - 0.35) / 0.65))
            })
        },
    )
}

fn fade_in<E: Styled + IntoElement + 'static>(
    surface: E,
    id: impl Into<ElementId>,
    millis: f32,
) -> AnimationElement<E> {
    surface.with_animation(id, animation(millis), |surface, shown| {
        surface.opacity(shown)
    })
}

/// Opens a collapsible section's `body` from no height to its own, clipped, as Stable's
/// `app-collapsible-down`. `height` keeps what the body measured between frames.
pub fn expand(
    body: Div,
    id: impl Into<ElementId>,
    height: Rc<Cell<Pixels>>,
) -> AnimationElement<Div> {
    let measured = height.clone();
    div()
        .debug_selector(|| "unfolding".into())
        .flex()
        .flex_col()
        .w_full()
        .child(body.flex_none())
        .on_children_prepainted(move |bounds, _, _| {
            if let Some(body) = bounds.first() {
                measured.set(body.size.height);
            }
        })
        .with_animation(id, animation(DURATION_OVERLAY), move |section, shown| {
            if shown < 1. {
                section.h(height.get() * shown).overflow_hidden()
            } else {
                section
            }
        })
}

/// The motion starts where its first frame ends, one 60 Hz frame in. A surface that replaces
/// another is then never missing from a frame.
fn animation(millis: f32) -> Animation {
    const FRAME: f32 = 1000. / 60.;
    let first = FRAME / millis;
    Animation::new(Duration::from_secs_f32((millis - FRAME) / 1000.))
        .with_easing(move |x| ease_out(first + x * (1. - first)))
}

/// The y of the `--app-ease-out` curve at x. A cubic Bézier gives both as functions of its own
/// parameter, so the parameter for x is searched first; x only grows with it.
pub fn ease_out(x: f32) -> f32 {
    let [x1, y1, x2, y2] = EASE_OUT;
    let at = |a: f32, b: f32, t: f32| {
        let rest = 1. - t;
        3. * rest * rest * t * a + 3. * rest * t * t * b + t * t * t
    };
    if x <= 0. || x >= 1. {
        return x.clamp(0., 1.);
    }
    let (mut low, mut high) = (0., 1.);
    for _ in 0..16 {
        let middle = (low + high) / 2.;
        if at(x1, x2, middle) < x {
            low = middle;
        } else {
            high = middle;
        }
    }
    at(y1, y2, high)
}

/// Follows the system's "reduce motion" setting. Call it at start and whenever a window comes
/// to the front, which is where a person returns to after changing the setting.
pub fn follow_system(cx: &mut App) {
    // Tests decide for themselves, on any machine.
    if cfg!(test) {
        return;
    }
    #[cfg(target_os = "macos")]
    cx.set_reduce_motion(
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
    );
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };
        let mut animate = 1i32;
        // SAFETY: this query writes one BOOL to the pointer.
        let read = unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut animate).cast(), 0)
        };
        if read != 0 {
            cx.set_reduce_motion(animate == 0);
        }
    }
    #[cfg(target_os = "linux")]
    cx.spawn(async move |cx| {
        if let Some(reduce) = linux::reduce_motion().await {
            cx.update(|cx| cx.set_reduce_motion(reduce));
        }
    })
    .detach();
}

#[cfg(target_os = "linux")]
mod linux {
    use zbus::{
        Connection, Proxy,
        zvariant::{OwnedValue, Value},
    };

    /// The desktop's setting through the settings portal: the shared one, else GNOME's switch,
    /// which GTK and Chromium follow. `None` where no portal answers.
    pub async fn reduce_motion() -> Option<bool> {
        let connection = Connection::session().await.ok()?;
        let portal = Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
        )
        .await
        .ok()?;
        // `Read` wraps the value once more than the newer `ReadOne`, which older portals lack.
        if let Ok(value) = portal
            .call::<_, _, OwnedValue>("Read", &("org.freedesktop.appearance", "reduced-motion"))
            .await
            && let Value::U32(reduce) = inner(&value)
        {
            return Some(*reduce == 1);
        }
        let value = portal
            .call::<_, _, OwnedValue>(
                "Read",
                &("org.gnome.desktop.interface", "enable-animations"),
            )
            .await
            .ok()?;
        match inner(&value) {
            Value::Bool(animate) => Some(!animate),
            _ => None,
        }
    }

    fn inner<'a>(mut value: &'a Value<'a>) -> &'a Value<'a> {
        while let Value::Value(next) = value {
            value = next;
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, TestAppContext, VisualTestContext, Window, prelude::*, px, size};
    use std::cell::RefCell;

    #[test]
    fn the_curve_is_stables_ease_out() {
        // Chromium's cubic-bezier(0, 0, 0.2, 1) at these times.
        for (x, y) in [
            (0., 0.),
            (0.25, 0.5776),
            (0.5, 0.839),
            (0.75, 0.965),
            (1., 1.),
        ] {
            assert!((ease_out(x) - y).abs() < 0.005, "{x}: {}", ease_out(x));
        }
    }

    struct Surface {
        shown: bool,
        renders: Rc<Cell<usize>>,
        opacities: Rc<RefCell<Vec<f32>>>,
    }

    impl Render for Surface {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let opacities = self.opacities.clone();
            div().size_full().when(self.shown, |page| {
                page.child(menu_in(
                    div()
                        .absolute()
                        .top(px(20.))
                        .left(px(30.))
                        .size(px(100.))
                        .debug_selector(|| "surface".into())
                        .map(|surface| Probe(surface, opacities)),
                    "surface-in",
                ))
            })
        }
    }

    /// A surface that notes the opacity it is given.
    struct Probe(gpui::Div, Rc<RefCell<Vec<f32>>>);

    impl Styled for Probe {
        fn style(&mut self) -> &mut gpui::StyleRefinement {
            self.0.style()
        }
    }

    impl IntoElement for Probe {
        type Element = gpui::Div;

        fn into_element(mut self) -> gpui::Div {
            let opacity = self.0.style().opacity.unwrap_or(1.);
            self.1.borrow_mut().push(opacity);
            self.0
        }
    }

    fn frames(cx: &mut VisualTestContext, renders: &Rc<Cell<usize>>) -> usize {
        let before = renders.get();
        for _ in 0..20 {
            cx.background_executor
                .advance_clock(Duration::from_millis(16));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
        renders.get() - before
    }

    #[gpui::test]
    fn a_surface_fades_in_place_and_then_rests(cx: &mut TestAppContext) {
        for reduce in [false, true] {
            cx.update(|cx| cx.set_reduce_motion(reduce));
            let renders = Rc::new(Cell::new(0));
            let opacities = Rc::new(RefCell::new(Vec::new()));
            let handle = cx.open_window(size(px(300.), px(200.)), {
                let (renders, opacities) = (renders.clone(), opacities.clone());
                |_, _| Surface {
                    shown: false,
                    renders,
                    opacities,
                }
            });
            let view = handle.entity(cx).unwrap();
            let mut cx = VisualTestContext::from_window(handle.into(), cx);
            cx.run_until_parked();
            view.update(&mut cx, |view, cx| {
                view.shown = true;
                cx.notify();
            });
            cx.run_until_parked();
            let first = cx.debug_bounds("surface").unwrap();
            assert_eq!(first.origin, gpui::point(px(30.), px(20.)));
            let seen = opacities.borrow()[0];
            if reduce {
                assert_eq!(seen, 1.);
            } else {
                assert!(seen > 0.2 && seen < 0.6, "the first frame shows it: {seen}");
            }

            let drawn = frames(&mut cx, &renders);
            if reduce {
                assert_eq!(drawn, 0, "reduced motion asks for no frame");
            } else {
                assert!((5..=9).contains(&drawn), "{drawn} frames in 100 ms");
            }
            assert_eq!(opacities.borrow().last(), Some(&1.));
            assert!(opacities.borrow().is_sorted());
            assert_eq!(cx.debug_bounds("surface").unwrap(), first);
            assert_eq!(frames(&mut cx, &renders), 0, "no frame at rest");
        }
    }

    /// Counts its renders, with the loading circle in it.
    struct Loading(Rc<Cell<usize>>);

    impl Render for Loading {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0.set(self.0.get() + 1);
            icon("ph:circle-notch", px(16.), gpui::red())
        }
    }

    #[gpui::test]
    fn the_loading_circle_turns_without_rendering_its_view_again(cx: &mut TestAppContext) {
        let renders = Rc::new(Cell::new(0));
        let count = renders.clone();
        let handle = cx.open_window(size(px(100.), px(100.)), |_, _| Loading(count));
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.run_until_parked();
        assert_eq!(frames(&mut cx, &renders), 0);
    }

    #[test]
    fn every_loading_circle_comes_from_the_turning_icon() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        // Its name may stand in a table; the element comes from `icon`.
        let still = [".path", "::svg"].map(|call| format!("{call}(\"ph:circle-notch\")"));
        let mut folders = vec![root];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().is_some_and(|kind| kind == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        !still.iter().any(|call| source.contains(call)),
                        "{} draws a loading circle that stands still",
                        path.display()
                    );
                }
            }
        }
    }
}
