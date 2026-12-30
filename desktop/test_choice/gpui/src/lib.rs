//! GPUI for the desktop test program. Only `#[gpui::test]` differs: `evb-test-choice` may leave
//! the test out.
pub use evb_test_choice::gpui_test as test;
pub use gpui::{test as original_test, *};
