//! Whether a mouse press is meant for what is shown now or for what stood in its place before.
//!
//! A Stop button carries [`StopPlace`], and the place it leaves is remembered for a moment. So
//! whatever comes there, such as the button that starts the task again, needs no rule of its own.
//! The system's click count is no help: its double-click time may be far longer. Keys always count.

use gpui::{
    App, Bounds, DispatchPhase, EntityId, Global, IntoElement, MouseButton, MouseDownEvent, Pixels,
    RenderOnce, Styled as _, Window, WindowId, canvas,
};
use std::time::{Duration, Instant};

/// Stop waits only for the second half of a double-click on the button it replaced.
const STOP_SETTLES: Duration = Duration::from_millis(400);
/// What takes the place of Stop waits for a pause in the presses, so that hammering Stop does
/// nothing else.
pub(crate) const START_SETTLES: Duration = Duration::from_millis(700);

struct Place {
    stop: EntityId,
    window: WindowId,
    bounds: Bounds<Pixels>,
    /// When Stop came. Once it has left, when it did or was last pressed for.
    since: Instant,
    left: bool,
}

#[derive(Default)]
struct Places(Vec<Place>);
impl Global for Places {}

/// Marks its parent as a Stop button.
#[derive(IntoElement)]
pub(crate) struct StopPlace;

impl RenderOnce for StopPlace {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let stop = window.use_keyed_state("stop-place", cx, |window, cx| {
            let place = Place {
                stop: cx.entity_id(),
                window: window.window_handle().window_id(),
                bounds: Bounds::default(),
                since: cx.background_executor().now(),
                left: false,
            };
            cx.default_global::<Places>().0.push(place);
            cx.on_release(|stop: &mut EntityId, cx| {
                let now = cx.background_executor().now();
                let places = &mut cx.global_mut::<Places>().0;
                for place in places.iter_mut().filter(|place| place.stop == *stop) {
                    (place.since, place.left) = (now, true);
                }
            })
            .detach();
            cx.entity_id()
        });
        let mark = move |bounds, _: &mut Window, cx: &mut App| {
            let stop = stop.entity_id();
            for place in &mut cx.global_mut::<Places>().0 {
                if place.stop == stop {
                    place.bounds = bounds;
                }
            }
        };
        canvas(mark, |_, (), _, _| {}).absolute().inset_0()
    }
}

/// Holds back the presses that are left over. Every view with a Stop button renders it once.
pub(crate) fn watch() -> impl IntoElement {
    let listen = |_, (), window: &mut Window, _: &mut App| {
        window.on_mouse_event(|event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                return;
            }
            let (now, id) = (
                cx.background_executor().now(),
                window.window_handle().window_id(),
            );
            let places = &mut cx.default_global::<Places>().0;
            places.retain(|place| !place.left || now - place.since < START_SETTLES);
            // The newest one there decides: a Stop that is back is not the place of the one before.
            let here =
                |place: &&mut Place| place.window == id && place.bounds.contains(&event.position);
            if let Some(place) = places.iter_mut().rev().find(here) {
                if place.left {
                    place.since = now;
                } else if now - place.since >= STOP_SETTLES {
                    return;
                }
                cx.stop_propagation();
            }
        });
    };
    canvas(|_, _, _| (), listen).absolute().size_0()
}
