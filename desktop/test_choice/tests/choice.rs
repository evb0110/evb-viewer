//! Outside the macro crate, whose own test program starts only through Cargo.
#[path = "../src/choice.rs"]
mod choice;
use choice::keeps;

#[test]
fn a_filter_keeps_every_test_it_can_run() {
    let find = "src/viewport/find.rs";
    for filter in [
        "opens_the_bar",
        "opens_the",
        "viewport::find",
        "viewport::find::tests::",
        "viewport::find::tests::opens_the_bar",
        "viewport::find::gesture_tests::another",
        "find",
        "absent opens_the_bar",
    ] {
        assert!(keeps(filter, find, "opens_the_bar"), "{filter}");
    }
    assert!(keeps("shell::tests::x", r"src\shell\mod.rs", "y"));
    assert!(keeps(
        "store::installed::tests::way_back",
        "src/store/installed/tests/way_back.rs",
        "y"
    ));
    assert!(keeps(
        "roundtrip::",
        "src/../tests/roundtrip/adapter.rs",
        "y"
    ));
}

#[test]
fn a_filter_leaves_other_tests_out() {
    for filter in ["viewport::find", "store::tests::saves", "other_name"] {
        assert!(
            !keeps(filter, "src/viewport/tab.rs", "opens_the_bar"),
            "{filter}"
        );
    }
}

#[test]
fn a_helper_that_another_test_starts_is_always_kept() {
    assert!(keeps(
        "store::tests::saves",
        "src/viewport/tab.rs",
        "drill_child"
    ));
}

#[test]
fn the_parts_hold_every_test_once() {
    let parts = ["1-2/5", "3-4/5", "5/5"];
    let mut sizes = [0; 3];
    for test in 0..5000 {
        let name = format!("test_{test}");
        let kept: Vec<_> = (0..3)
            .filter(|part| keeps(parts[*part], "src/a.rs", &name))
            .collect();
        assert_eq!(kept.len(), 1, "{name}");
        sizes[kept[0]] += 1;
    }
    assert!(
        sizes[0] > 1800 && sizes[1] > 1800 && sizes[2] > 900,
        "{sizes:?}"
    );
}
