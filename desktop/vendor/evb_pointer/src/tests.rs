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
