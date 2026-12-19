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

#[test]
fn preview_refusal_keeps_the_note_mutation_and_undo_history() {
    let mut edits = PilotEdit::new("source.pdf".into());
    edits
        .push(Command::new(
            0,
            Edit::FreeText {
                text: "ܫܠܳܡܳܐ".into(),
                rect: [10., 20., 140., 60.],
                font_size: 12.,
                appearance: Some(Arc::new(Appearance {
                    digest: "current".into(),
                    document: "pdf".into(),
                })),
            },
        ))
        .unwrap();
    let mutation = edits.commands[0].mutation();
    assert!(!edits.discard_preview("superseded"));
    assert_eq!(edits.displays().count(), 1);
    assert!(edits.discard_preview("current"));
    assert!(edits.appearance().is_none());
    assert_eq!(edits.displays().count(), 0);
    assert!(edits.dirty());
    assert!(edits.undo());
    assert!(!edits.dirty());
    assert!(edits.redo());
    assert_eq!(edits.note().unwrap().text, "ܫܠܳܡܳܐ");
    assert_eq!(edits.commands[0].mutation(), mutation);
}
