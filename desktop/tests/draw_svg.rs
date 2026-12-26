//! `--draw-svg` is the process the app starts for an SVG picture.
use std::{
    io::Write as _,
    process::{Child, Command, Output, Stdio},
};

fn start(svg: &str) -> Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_evb-viewer-next"))
        .arg("--draw-svg")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.as_mut().unwrap();
    input.write_all(&(svg.len() as u32).to_le_bytes()).unwrap();
    input.write_all(svg.as_bytes()).unwrap();
    child
}

fn draw(svg: &str) -> Output {
    let mut child = start(svg);
    // The child ends when its input closes, and `wait_with_output` closes one it finds.
    let _input = child.stdin.take();
    child.wait_with_output().unwrap()
}

#[test]
fn the_child_answers_with_a_png_and_ends_itself_at_the_memory_limit() {
    let open = r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">"#;
    let rect = r#"<rect width="32" height="32"/>"#;
    let drawn = draw(&format!("{open}{rect}</svg>"));
    assert!(drawn.status.success(), "{drawn:?}");
    assert_eq!(&drawn.stdout[..8], [32f32.to_le_bytes(); 2].as_flattened());
    assert_eq!(&drawn.stdout[8..16], b"\x89PNG\r\n\x1a\n");

    // Each level keeps a full picture of its own: 400 of them need 6 GB.
    let levels = format!(r#"<g opacity="0.5">{rect}"#).repeat(400);
    let refused = draw(&format!("{open}{levels}{}</svg>", "</g>".repeat(400)));
    assert_eq!(refused.status.code(), Some(3));
    assert!(refused.stdout.is_empty());

    assert_eq!(draw("<svg").status.code(), Some(1));
    let labelled =
        format!(r#"{open}<foreignObject width="9" height="9"><p>A</p></foreignObject></svg>"#);
    assert_eq!(draw(&labelled).status.code(), Some(4));
}

#[test]
fn the_child_ends_with_the_app_in_the_middle_of_a_drawing() {
    let slow = r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><filter id="f"><feTurbulence baseFrequency="0.5" numOctaves="100000"/></filter><rect width="32" height="32" filter="url(#f)"/></svg>"#;
    let mut child = start(slow);
    drop(child.stdin.take());
    // Not 3, the code for its own limit of time.
    assert_eq!(child.wait().unwrap().code(), Some(1));
}
