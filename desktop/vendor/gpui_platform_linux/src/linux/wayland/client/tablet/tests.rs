use super::*;
use tool::{ButtonState, Event, Type};

fn update(tool: &mut Tool, events: impl IntoIterator<Item = Event>) -> Frame {
    for event in events {
        assert!(tool.update(event, Modifiers::default()).is_none());
    }
    tool.update(Event::Frame { time: 1 }, Modifiers::default())
        .unwrap()
}

fn new_tool(kind: Type) -> Tool {
    let mut tool = Tool::default();
    update(
        &mut tool,
        [Event::Type {
            tool_type: WEnum::Value(kind),
        }],
    );
    tool
}

#[test]
fn contact_uses_the_whole_frame_and_lift_precedes_exit() {
    let mut tool = new_tool(Type::Eraser);
    let frame = update(
        &mut tool,
        [
            Event::Down { serial: 6 },
            Event::Motion { x: 8.5, y: 9.0 },
            Event::Pressure { pressure: 65535 },
            Event::Tilt {
                tilt_x: 2.,
                tilt_y: -3.,
            },
        ],
    );
    assert_eq!(frame.serial, Some(6));
    assert_eq!(frame.sample.source, Source::Eraser);
    assert_eq!(frame.sample.pressure, Some(1.));
    assert_eq!(frame.sample.tilt, Some([2., -3.]));
    let [PlatformInput::MouseMove(_), PlatformInput::MouseDown(down)] = &frame.inputs[..] else {
        panic!()
    };
    assert_eq!(down.position, point(px(8.5), px(9.)));
    assert_eq!(down.button, MouseButton::Left);

    let frame = update(
        &mut tool,
        [
            Event::Motion { x: 10., y: 8. },
            Event::Motion { x: 14., y: 6. },
            Event::Up,
            Event::ProximityOut,
        ],
    );
    let [
        PlatformInput::MouseMove(moved),
        PlatformInput::MouseUp(up),
        PlatformInput::MouseExited(_),
    ] = &frame.inputs[..]
    else {
        panic!()
    };
    assert_eq!(moved.pressed_button, Some(MouseButton::Left));
    assert_eq!(moved.position, up.position);
    assert_eq!(up.position, point(px(14.), px(6.)));
    assert_eq!(
        frame.sample.positions([14., 6.]).collect::<Vec<_>>(),
        [[10., 8.], [14., 6.]]
    );
    assert!(frame.left);
    assert!(
        update(&mut tool, [Event::Motion { x: 2., y: 3. }])
            .sample
            .coalesced
            .is_empty()
    );
}

#[test]
fn the_barrel_owns_its_drag_even_if_the_tip_touches_down() {
    let mut pen = new_tool(Type::Pen);
    let barrel = |state| Event::Button {
        button: 0x14b,
        serial: 48,
        state: WEnum::Value(state),
    };
    let frame = update(&mut pen, [barrel(ButtonState::Pressed)]);
    assert_eq!(frame.sample.source, Source::Pen);
    assert_eq!(frame.serial, Some(48));
    let [PlatformInput::MouseDown(down)] = &frame.inputs[..] else {
        panic!()
    };
    assert_eq!(down.button, MouseButton::Right);
    let frame = update(
        &mut pen,
        [
            Event::Down { serial: 49 },
            Event::Motion { x: 1., y: 4. },
            Event::Up,
        ],
    );
    let [PlatformInput::MouseMove(moved)] = &frame.inputs[..] else {
        panic!()
    };
    assert_eq!(moved.pressed_button, Some(MouseButton::Right));
    let frame = update(&mut pen, [barrel(ButtonState::Released)]);
    let [PlatformInput::MouseUp(up)] = &frame.inputs[..] else {
        panic!()
    };
    assert_eq!(up.button, MouseButton::Right);
    assert_eq!(new_tool(Type::Finger).sample.source, Source::Touch);
    assert_eq!(new_tool(Type::Mouse).sample.source, Source::Mouse);
}
