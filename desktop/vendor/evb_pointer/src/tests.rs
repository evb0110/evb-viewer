use super::*;

#[test]
fn only_the_synchronous_event_has_a_pointer_source() {
    assert_eq!(current().source, Source::Mouse);
    assert_eq!(current().pressure, None);
    let result = PointerSample::new(Source::Pen).dispatch(|| {
        assert_eq!(current().source, Source::Pen);
        assert_eq!(
            std::thread::spawn(current).join().unwrap(),
            PointerSample::default()
        );
        14
    });
    assert_eq!(result, 14);
    assert_eq!(current(), PointerSample::default());
}

#[test]
fn reentrant_dispatch_restores_the_outer_samples() {
    let mut outer = PointerSample::new(Source::Eraser);
    outer.coalesced = vec![[1., 4.], [3., 2.]];
    outer.clone().dispatch(|| {
        PointerSample::new(Source::Mouse).dispatch(|| {
            assert_eq!(current(), PointerSample::default());
            PointerSample::new(Source::Touch)
                .dispatch(|| assert_eq!(current().source, Source::Touch));
            assert_eq!(current().source, Source::Mouse);
        });
        assert_eq!(current(), outer);
    });
    assert_eq!(current(), PointerSample::default());
}

#[test]
fn both_forms_of_pen_history_end_at_the_event_once() {
    let [a, b, end] = [[1., 2.], [4., 7.], [10., 11.]];
    for source in [Source::Pen, Source::Eraser] {
        for coalesced in [vec![a, b], vec![a, b, end]] {
            let input = PointerSample {
                coalesced,
                ..PointerSample::new(source)
            };
            assert_eq!(input.positions(end).collect::<Vec<_>>(), [a, b, end]);
        }
    }
    assert_eq!(current().positions(end).collect::<Vec<_>>(), [end]);
}

#[test]
fn file_types_reach_only_the_dialog_they_were_offered_to() {
    use picker::{FileTypes, current};
    let images = FileTypes {
        title: "Open Image".into(),
        name: "Images".into(),
        extensions: vec!["png", "tif"],
    };
    assert_eq!(images.clone().offer(current), Some(images.clone()));
    assert_eq!(current(), None);
    assert_eq!(images.spec(), "*.png;*.tif");
    assert_eq!(
        images.globs().collect::<Vec<_>>(),
        ["*.[pP][nN][gG]", "*.[tT][iI][fF]"]
    );
}

#[test]
fn a_clipboard_request_reaches_only_its_own_read() {
    use clipboard::{Wanted, wanted};
    assert_eq!(wanted(), Wanted::Any);
    for request in [Wanted::Text, Wanted::Picture] {
        assert_eq!(request.read(wanted), request);
        assert_eq!(wanted(), Wanted::Any);
    }
}

/// One test, because the log is one for the whole process.
#[test]
fn a_frame_log_holds_the_scroll_alone_and_only_once_started() {
    use frames::{LIMIT, Record, Tick, View, applied, drawable, frame, now, shown, take, wheel};
    let tick = Tick { at: 1., target: 2. };
    let view = View {
        scroll: [0., 40.],
        placing: 0.002,
        layout_plan: 0.001,
        missing: 3,
        ready_rows: 2,
        painted_rows: 1,
    };
    let limits = frames::Limits {
        low_power: false,
        hot: false,
        active: true,
        scale: 2.,
    };
    let one = || {
        wheel(now(), || applied([0., 7.], true));
        frame(
            || Some(tick),
            || {
                frames::view(view);
                frames::painting(|| limits);
                frames::painting(|| panic!("only the first paint supplies frame limits"));
                frames::uploads(1);
                frames::uploads(2);
                frames::sending();
                drawable(0.001)
            },
        )
    };
    assert_eq!(one(), None);
    assert!(take().kept.is_empty(), "nothing without --log");

    frames::start();
    // A tick at rest, and a wheel event that moved no page, are no scroll.
    wheel(now(), || ());
    assert_eq!(frame(|| Some(tick), || drawable(0.)), None);
    assert!(take().kept.is_empty());

    let before = now();
    let id = one().unwrap();
    std::thread::spawn(move || shown(id, Some(3.)))
        .join()
        .unwrap();
    let [Record::Wheel(event), Record::Frame(drawn), last] = take().kept[..] else {
        panic!("one event, its frame and its display");
    };
    assert_eq!(event.applied, [0., 7.]);
    assert!(event.stepped);
    assert_eq!(drawn.limits, Some(limits));
    assert!(before <= event.stamped && event.stamped <= event.arrived);
    assert_eq!((drawn.id, drawn.tick), (id, Some(tick)));
    assert_eq!((drawn.view, drawn.waited), (Some(view), Some(0.001)));
    assert_eq!(drawn.uploads, 3);
    let (painting, sending) = (drawn.painting.unwrap(), drawn.sending.unwrap());
    let parts = [event.arrived, drawn.started, painting, sending, drawn.ended];
    assert!(parts.is_sorted(), "{parts:?}");
    assert_eq!(last, Record::Shown { id, at: Some(3.) });

    // A refresh without an event is in it too.
    frame(|| None, || ());
    let [Record::Frame(empty)] = take().kept[..] else {
        panic!("the empty refresh");
    };
    assert_eq!((empty.id, empty.view, empty.waited), (id + 1, None, None));
    assert_eq!((empty.painting, empty.sending), (None, None));

    // Motion frames report their id, period and presentation time without any wheel event.
    let motion_id = frame(
        || {
            Some(Tick {
                at: 10.0,
                target: 10.0 + 1.0 / 120.0,
            })
        },
        || {
            let (cur, _, period) = frames::current().expect("active frame");
            assert!((period.unwrap() - 1.0 / 120.0).abs() < 1e-9);
            assert_eq!(frames::want_shown(), Some(cur));
            assert_eq!(drawable(0.), Some(cur));
            cur
        },
    );
    shown(motion_id, Some(10.02));
    let mut found = [(motion_id, None)];
    frames::fill_shown(&mut found);
    assert_eq!(found, [(motion_id, Some(Some(10.02)))]);

    for id in 0..LIMIT as u64 + 5 {
        shown(id, None);
    }
    let full = take();
    assert_eq!((full.kept.len(), full.dropped), (LIMIT, 5));
    assert_eq!(full.kept.capacity(), LIMIT, "a frame never made it grow");
    assert_eq!(take().dropped, 0);
}
