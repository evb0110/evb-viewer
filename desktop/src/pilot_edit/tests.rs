use super::*;

fn page() -> PageBox {
    PageBox {
        view_box: [10., 20., 210., 120.],
        rotation: 0,
        user_unit: 2.,
    }
}

#[test]
fn cropped_markers_follow_intrinsic_rotation() {
    for (rotation, expected) in [
        (0, [0.1, 0.2, 0.4, 0.1]),
        (90, [0.7, 0.1, 0.1, 0.4]),
        (180, [0.5, 0.7, 0.4, 0.1]),
        (270, [0.2, 0.5, 0.1, 0.4]),
    ] {
        let q = [30., 100., 110., 100., 30., 90., 110., 90.];
        let (bounds, _) = geometry::markers(PageBox { rotation, ..page() }, &[q]).unwrap();
        let rect = json!(bounds);
        for (field, value) in ["left", "top", "width", "height"].iter().zip(expected) {
            assert!((rect[field].as_f64().unwrap() - value).abs() < 1e-10);
        }
    }
}

#[test]
fn unrepresentable_selection_is_not_silently_replaced_by_its_bounds() {
    let mut session = PilotEdit::new("unused.pdf".into());
    assert!(session.highlight(0, page(), &[]).is_err());
    assert!(
        session
            .highlight(0, page(), &[[30., 100., 110., 100., 31., 90., 111., 90.]])
            .is_err()
    );
    assert!(!session.undo());
}
