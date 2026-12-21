//! Tablet-v2 reports each tool separately from wl_pointer. Its tip, buttons
//! and axes in a single frame all refer to the same surface-local position.
use super::*;
use evb_pointer::{PointerSample, Source};
use parking_lot::Mutex;
use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2, zwp_tablet_pad_group_v2 as group,
    zwp_tablet_pad_ring_v2::ZwpTabletPadRingV2, zwp_tablet_pad_strip_v2::ZwpTabletPadStripV2,
    zwp_tablet_pad_v2 as pad, zwp_tablet_seat_v2 as seat, zwp_tablet_tool_v2 as tool,
    zwp_tablet_v2 as tablet,
};

pub(super) fn bind(
    globals: &GlobalList,
    seat: &wl_seat::WlSeat,
    qh: &QueueHandle<WaylandClientStatePtr>,
) {
    if let Ok(manager) = globals.bind::<ZwpTabletManagerV2, _, _>(qh, 1..=1, ()) {
        manager.get_tablet_seat(seat, qh, ());
        manager.destroy();
    }
}

delegate_noop!(WaylandClientStatePtr: ignore ZwpTabletManagerV2);

impl Dispatch<seat::ZwpTabletSeatV2, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &seat::ZwpTabletSeatV2,
        _: seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }

    event_created_child!(WaylandClientStatePtr, seat::ZwpTabletSeatV2, [
        seat::EVT_TABLET_ADDED_OPCODE => (tablet::ZwpTabletV2, ()),
        seat::EVT_TOOL_ADDED_OPCODE => (tool::ZwpTabletToolV2, Mutex::new(Tool::default())),
        seat::EVT_PAD_ADDED_OPCODE => (pad::ZwpTabletPadV2, ()),
    ]);
}

impl Dispatch<tablet::ZwpTabletV2, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        tablet: &tablet::ZwpTabletV2,
        event: tablet::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let tablet::Event::Removed = event {
            tablet.destroy();
        }
    }
}

// Pads can announce groups, rings and strips in the same burst as the
// tool. Register these child objects even though GPUI has no pad bindings.
impl Dispatch<pad::ZwpTabletPadV2, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        pad: &pad::ZwpTabletPadV2,
        event: pad::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            pad::Event::Group { pad_group } => pad_group.destroy(),
            pad::Event::Removed => pad.destroy(),
            _ => {}
        }
    }

    event_created_child!(WaylandClientStatePtr, pad::ZwpTabletPadV2, [
        pad::EVT_GROUP_OPCODE => (group::ZwpTabletPadGroupV2, ()),
    ]);
}

impl Dispatch<group::ZwpTabletPadGroupV2, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &group::ZwpTabletPadGroupV2,
        event: group::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            group::Event::Ring { ring } => ring.destroy(),
            group::Event::Strip { strip } => strip.destroy(),
            _ => {}
        }
    }

    event_created_child!(WaylandClientStatePtr, group::ZwpTabletPadGroupV2, [
        group::EVT_RING_OPCODE => (ZwpTabletPadRingV2, ()),
        group::EVT_STRIP_OPCODE => (ZwpTabletPadStripV2, ()),
    ]);
}

delegate_noop!(WaylandClientStatePtr: ignore ZwpTabletPadRingV2);
delegate_noop!(WaylandClientStatePtr: ignore ZwpTabletPadStripV2);

#[derive(Default)]
struct Tool {
    surface: Option<ObjectId>,
    sample: PointerSample,
    position: Point<Pixels>,
    pressed: Option<MouseButton>,
    entered: bool,
    leaving: bool,
    moved: bool,
    // A press carries its serial for popup grabs. A release has none.
    changes: SmallVec<[(MouseButton, Option<u32>); 2]>,
}

struct Frame {
    sample: PointerSample,
    inputs: SmallVec<[PlatformInput; 3]>,
    serial: Option<u32>,
    entered: bool,
    left: bool,
}

impl Tool {
    fn update(&mut self, event: tool::Event, modifiers: Modifiers) -> Option<Frame> {
        use tool::{ButtonState, Event, Type};
        match event {
            Event::Type {
                tool_type: WEnum::Value(kind),
            } => {
                self.sample.source = match kind {
                    Type::Pen | Type::Brush | Type::Pencil | Type::Airbrush => Source::Pen,
                    Type::Eraser => Source::Eraser,
                    Type::Finger => Source::Touch,
                    _ => Source::Mouse,
                };
            }
            Event::ProximityIn { surface, .. } => {
                self.surface = Some(surface.id());
                self.entered = true;
            }
            Event::ProximityOut => self.leaving = true,
            Event::Motion { x, y } => {
                if self.moved {
                    self.sample
                        .coalesced
                        .push([self.position.x.as_f32(), self.position.y.as_f32()]);
                }
                self.position = point(px(x as f32), px(y as f32));
                self.moved = true;
            }
            Event::Pressure { pressure } => self.sample.pressure = Some(pressure as f32 / 65535.),
            Event::Tilt { tilt_x, tilt_y } => {
                self.sample.tilt = Some([tilt_x as f32, tilt_y as f32])
            }
            Event::Down { serial } => self.changes.push((MouseButton::Left, Some(serial))),
            Event::Up => self.changes.push((MouseButton::Left, None)),
            Event::Button {
                serial,
                button,
                state: WEnum::Value(state),
            } => {
                let button = match button {
                    0x14b | 0x14c => MouseButton::Right, // BTN_STYLUS, BTN_STYLUS2
                    other => linux_button_to_gpui(other)?,
                };
                self.changes
                    .push((button, (state == ButtonState::Pressed).then_some(serial)));
            }
            Event::Frame { .. } => return Some(self.frame(modifiers)),
            _ => {}
        }
        None
    }

    fn frame(&mut self, modifiers: Modifiers) -> Frame {
        let position = self.position;
        let mut inputs = SmallVec::new();
        if std::mem::take(&mut self.moved) {
            inputs.push(PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: self.pressed,
                modifiers,
            }));
        }
        let mut serial = None;
        for (button, press) in self.changes.drain(..) {
            // A tip touching down during a barrel sweep belongs to that drag.
            if press.is_some() && self.pressed.is_none() {
                self.pressed = Some(button);
                serial = press;
                inputs.push(PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }));
            } else if press.is_none() && self.pressed == Some(button) {
                self.pressed = None;
                inputs.push(PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                }));
            }
        }
        if self.leaving {
            inputs.push(PlatformInput::MouseExited(MouseExitEvent {
                position,
                pressed_button: self.pressed.take(),
                modifiers,
            }));
        }
        Frame {
            sample: PointerSample {
                coalesced: std::mem::take(&mut self.sample.coalesced),
                ..self.sample
            },
            inputs,
            serial,
            entered: std::mem::take(&mut self.entered),
            left: std::mem::take(&mut self.leaving),
        }
    }
}

impl Dispatch<tool::ZwpTabletToolV2, Mutex<Tool>> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        tool: &tool::ZwpTabletToolV2,
        event: tool::Event,
        data: &Mutex<Tool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let tool::Event::Removed = event {
            tool.destroy();
            return;
        }
        let client = this.get_client();
        let mut state = client.borrow_mut();
        let mut tool = data.lock();
        let Some(frame) = tool.update(event, state.modifiers) else {
            return;
        };
        let Some(surface) = tool.surface.clone() else {
            return;
        };
        if frame.left {
            tool.surface = None;
        }
        drop(tool);
        let Some(window) = get_window(&mut state, &surface) else {
            return;
        };
        if let Some(serial) = frame.serial {
            state.serial_tracker.update_with_focused_surface(
                SerialKind::MousePress,
                serial,
                Some(window.surface()),
            );
        }
        let mouse_over = state
            .mouse_focused_window
            .as_ref()
            .is_some_and(|w| w.ptr_eq(&window));
        drop(state);
        if frame.entered {
            window.set_hovered(true);
        }
        let mut sample = frame.sample;
        for input in frame.inputs {
            // Only the move owns this frame's history, including on lift.
            let event = PointerSample {
                coalesced: std::mem::take(&mut sample.coalesced),
                ..sample
            };
            event.dispatch(|| window.handle_input(input));
        }
        if frame.left && !mouse_over {
            window.set_hovered(false);
        }
    }
}

#[cfg(test)]
mod tests;
