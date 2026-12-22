//! Phosphor 2.1.1 from the app icon set. See desktop/assets/phosphor/LICENSE.
pub fn svg(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "ph:folder-open" => include_bytes!("../../assets/phosphor/folder-open.svg"),
        "ph:scan" => include_bytes!("../../assets/phosphor/scan.svg"),
        "ph:printer" => include_bytes!("../../assets/phosphor/printer.svg"),
        "ph:gear" => include_bytes!("../../assets/phosphor/gear.svg"),
        "ph:corners-out" => include_bytes!("../../assets/phosphor/corners-out.svg"),
        "ph:list" => include_bytes!("../../assets/phosphor/list.svg"),
        "ph:magnifying-glass-plus" => {
            include_bytes!("../../assets/phosphor/magnifying-glass-plus.svg")
        }
        "ph:magnifying-glass-minus" => {
            include_bytes!("../../assets/phosphor/magnifying-glass-minus.svg")
        }
        "ph:arrows-out-line-horizontal" => {
            include_bytes!("../../assets/phosphor/arrows-out-line-horizontal.svg")
        }
        "ph:arrows-out-line-vertical" => {
            include_bytes!("../../assets/phosphor/arrows-out-line-vertical.svg")
        }
        "ph:arrow-counter-clockwise" => {
            include_bytes!("../../assets/phosphor/arrow-counter-clockwise.svg")
        }
        "ph:arrow-clockwise" => include_bytes!("../../assets/phosphor/arrow-clockwise.svg"),
        "ph:scroll" => include_bytes!("../../assets/phosphor/scroll.svg"),
        "ph:x" => include_bytes!("../../assets/phosphor/x.svg"),
        "ph:floppy-disk" => include_bytes!("../../assets/phosphor/floppy-disk.svg"),
        "ph:floppy-disk-back" => include_bytes!("../../assets/phosphor/floppy-disk-back.svg"),
        "ph:arrow-u-up-left" => include_bytes!("../../assets/phosphor/arrow-u-up-left.svg"),
        "ph:arrow-u-up-right" => include_bytes!("../../assets/phosphor/arrow-u-up-right.svg"),
        "ph:highlighter" => include_bytes!("../../assets/phosphor/highlighter.svg"),
        "ph:trash" => include_bytes!("../../assets/phosphor/trash.svg"),
        "ph:chat" => include_bytes!("../../assets/phosphor/chat.svg"),
        "ph:file" => include_bytes!("../../assets/phosphor/file.svg"),
        "ph:rectangle" => include_bytes!("../../assets/phosphor/rectangle.svg"),
        "ph:circle" => include_bytes!("../../assets/phosphor/circle.svg"),
        "ph:line-segment" => include_bytes!("../../assets/phosphor/line-segment.svg"),
        "ph:arrow-up-right" => include_bytes!("../../assets/phosphor/arrow-up-right.svg"),
        "ph:image" => include_bytes!("../../assets/phosphor/image.svg"),
        "ph:text-underline" => include_bytes!("../../assets/phosphor/text-underline.svg"),
        "ph:text-strikethrough" => include_bytes!("../../assets/phosphor/text-strikethrough.svg"),
        "ph:wave-sine" => include_bytes!("../../assets/phosphor/wave-sine.svg"),
        "ph:text-t" => include_bytes!("../../assets/phosphor/text-t.svg"),
        "ph:scribble" => include_bytes!("../../assets/phosphor/scribble.svg"),
        "ph:chat-circle-text" => include_bytes!("../../assets/phosphor/chat-circle-text.svg"),
        "ph:chat-circle-dots" => include_bytes!("../../assets/phosphor/chat-circle-dots.svg"),
        "ph:pencil-simple" => include_bytes!("../../assets/phosphor/pencil-simple.svg"),
        "ph:rows" => include_bytes!("../../assets/phosphor/rows.svg"),
        "ph:tree-view" => include_bytes!("../../assets/phosphor/tree-view.svg"),
        "ph:crosshair-simple" => include_bytes!("../../assets/phosphor/crosshair-simple.svg"),
        "ph:pencil" => include_bytes!("../../assets/phosphor/pencil.svg"),
        "ph:pencil-simple-line" => include_bytes!("../../assets/phosphor/pencil-simple-line.svg"),
        "ph:copy" => include_bytes!("../../assets/phosphor/copy.svg"),
        "ph:caret-right" => include_bytes!("../../assets/phosphor/caret-right.svg"),
        "ph:magnifying-glass" => include_bytes!("../../assets/phosphor/magnifying-glass.svg"),
        "ph:hand" => include_bytes!("../../assets/phosphor/hand.svg"),
        "ph:book-open" => include_bytes!("../../assets/phosphor/book-open.svg"),
        "ph:bookmark" => include_bytes!("../../assets/phosphor/bookmark.svg"),
        "ph:selection-plus" => include_bytes!("../../assets/phosphor/selection-plus.svg"),
        "ph:arrow-left" => include_bytes!("../../assets/phosphor/arrow-left.svg"),
        "ph:arrow-right" => include_bytes!("../../assets/phosphor/arrow-right.svg"),
        "ph:arrow-up" => include_bytes!("../../assets/phosphor/arrow-up.svg"),
        "ph:arrow-down" => include_bytes!("../../assets/phosphor/arrow-down.svg"),
        "ph:chalkboard-simple" => include_bytes!("../../assets/phosphor/chalkboard-simple.svg"),
        "ph:stack-plus" => include_bytes!("../../assets/phosphor/stack-plus.svg"),
        "ph:stop" => include_bytes!("../../assets/phosphor/stop.svg"),
        "ph:sidebar-simple" => include_bytes!("../../assets/phosphor/sidebar-simple.svg"),
        "ph:plus" => include_bytes!("../../assets/phosphor/plus.svg"),
        "ph:minus" => include_bytes!("../../assets/phosphor/minus.svg"),
        "ph:square" => include_bytes!("../../assets/phosphor/square.svg"),
        "ph:copy-simple" => include_bytes!("../../assets/phosphor/copy-simple.svg"),
        "ph:arrow-line-right" => include_bytes!("../../assets/phosphor/arrow-line-right.svg"),
        "ph:arrow-square-out" => include_bytes!("../../assets/phosphor/arrow-square-out.svg"),
        "ph:caret-left" => include_bytes!("../../assets/phosphor/caret-left.svg"),
        "ph:check" => include_bytes!("../../assets/phosphor/check.svg"),
        "ph:clock" => include_bytes!("../../assets/phosphor/clock.svg"),
        "ph:crop" => include_bytes!("../../assets/phosphor/crop.svg"),
        "ph:cursor-text" => include_bytes!("../../assets/phosphor/cursor-text.svg"),
        "ph:export" => include_bytes!("../../assets/phosphor/export.svg"),
        "ph:eye" => include_bytes!("../../assets/phosphor/eye.svg"),
        "ph:file-plus" => include_bytes!("../../assets/phosphor/file-plus.svg"),
        "ph:file-text" => include_bytes!("../../assets/phosphor/file-text.svg"),
        "ph:gauge" => include_bytes!("../../assets/phosphor/gauge.svg"),
        "ph:images" => include_bytes!("../../assets/phosphor/images.svg"),
        "ph:scissors" => include_bytes!("../../assets/phosphor/scissors.svg"),
        "ph:square-split-horizontal" => {
            include_bytes!("../../assets/phosphor/square-split-horizontal.svg")
        }
        "ph:square-split-vertical" => {
            include_bytes!("../../assets/phosphor/square-split-vertical.svg")
        }
        "ph:stack" => include_bytes!("../../assets/phosphor/stack.svg"),
        "ph:text-aa" => include_bytes!("../../assets/phosphor/text-aa.svg"),
        "ph:text-columns" => include_bytes!("../../assets/phosphor/text-columns.svg"),
        "ph:x-circle" => include_bytes!("../../assets/phosphor/x-circle.svg"),
        "ph:warning-circle" => include_bytes!("../../assets/phosphor/warning-circle.svg"),
        "ph:circle-notch" => include_bytes!("../../assets/phosphor/circle-notch.svg"),
        "ph:arrows-clockwise" => include_bytes!("../../assets/phosphor/arrows-clockwise.svg"),
        "ph:caret-down" => include_bytes!("../../assets/phosphor/caret-down.svg"),
        "ph:caret-double-left" => include_bytes!("../../assets/phosphor/caret-double-left.svg"),
        "ph:caret-double-right" => include_bytes!("../../assets/phosphor/caret-double-right.svg"),
        "ph:note" => include_bytes!("../../assets/phosphor/note.svg"),
        "ph:pen-nib" => include_bytes!("../../assets/phosphor/pen-nib.svg"),
        "ph:dots-three" => include_bytes!("../../assets/phosphor/dots-three.svg"),
        "ph:corners-in" => include_bytes!("../../assets/phosphor/corners-in.svg"),
        "ph:hash" => include_bytes!("../../assets/phosphor/hash.svg"),
        "ph:caret-up" => include_bytes!("../../assets/phosphor/caret-up.svg"),
        "ph:info" => include_bytes!("../../assets/phosphor/info.svg"),
        "ph:warning" => include_bytes!("../../assets/phosphor/warning.svg"),
        "ph:check-circle" => include_bytes!("../../assets/phosphor/check-circle.svg"),
        "ph:sun" => include_bytes!("../../assets/phosphor/sun.svg"),
        "ph:moon" => include_bytes!("../../assets/phosphor/moon.svg"),
        "ph:user" => include_bytes!("../../assets/phosphor/user.svg"),
        "ph:clipboard-text" => include_bytes!("../../assets/phosphor/clipboard-text.svg"),
        "ph:palette" => include_bytes!("../../assets/phosphor/palette.svg"),
        "ph:text-b" => include_bytes!("../../assets/phosphor/text-b.svg"),
        "ph:text-italic" => include_bytes!("../../assets/phosphor/text-italic.svg"),
        "ph:wrench" => include_bytes!("../../assets/phosphor/wrench.svg"),
        "ph:selection-all" => include_bytes!("../../assets/phosphor/selection-all.svg"),
        "ph:arrows-out" => include_bytes!("../../assets/phosphor/arrows-out.svg"),
        "ph:arrows-out-cardinal" => include_bytes!("../../assets/phosphor/arrows-out-cardinal.svg"),
        "ph:browsers" => include_bytes!("../../assets/phosphor/browsers.svg"),
        "ph:file-pdf" => include_bytes!("../../assets/phosphor/file-pdf.svg"),
        "ph:files" => include_bytes!("../../assets/phosphor/files.svg"),
        "ph:dots-six-vertical" => include_bytes!("../../assets/phosphor/dots-six-vertical.svg"),
        "ph:download-simple" => include_bytes!("../../assets/phosphor/download-simple.svg"),
        "ph:cursor" => include_bytes!("../../assets/phosphor/cursor.svg"),
        "ph:sliders-horizontal" => include_bytes!("../../assets/phosphor/sliders-horizontal.svg"),
        "ph:play" => include_bytes!("../../assets/phosphor/play.svg"),
        "ph:eye-slash" => include_bytes!("../../assets/phosphor/eye-slash.svg"),
        "ph:bounding-box" => include_bytes!("../../assets/phosphor/bounding-box.svg"),
        "ph:link-simple" => include_bytes!("../../assets/phosphor/link-simple.svg"),
        "ph:link-simple-break" => include_bytes!("../../assets/phosphor/link-simple-break.svg"),
        "ph:arrow-up-left" => include_bytes!("../../assets/phosphor/arrow-up-left.svg"),
        "ph:arrow-down-left" => include_bytes!("../../assets/phosphor/arrow-down-left.svg"),
        "ph:arrow-down-right" => include_bytes!("../../assets/phosphor/arrow-down-right.svg"),
        "ph:dot-outline" => include_bytes!("../../assets/phosphor/dot-outline.svg"),
        "ph:text-align-center" => include_bytes!("../../assets/phosphor/text-align-center.svg"),
        "ph:sparkle" => include_bytes!("../../assets/phosphor/sparkle.svg"),
        _ => return None,
    })
}

/// Sparse desktop CI has no npm install. Check the catalog's file terminator
/// here too, before the release compares every byte with @iconify-json/ph.
#[test]
fn packaged_icons_keep_the_catalog_line_ending() {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/phosphor");
    for file in std::fs::read_dir(directory).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "svg") {
            assert!(
                std::fs::read(&path).unwrap().ends_with(b"</svg>\n"),
                "Regenerate {} from the Phosphor catalog",
                path.display()
            );
        }
    }
}
