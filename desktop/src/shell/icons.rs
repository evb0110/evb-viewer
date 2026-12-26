//! Phosphor 2.1.1 from the app icon set. See desktop/assets/phosphor/LICENSE.
pub fn svg(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "ph:folder" => include_bytes!("../../assets/phosphor/folder.svg"),
        "ph:folder-open" => include_bytes!("../../assets/phosphor/folder-open.svg"),
        "ph:scan" => include_bytes!("../../assets/phosphor/scan.svg"),
        "evb:print-current-page" => include_bytes!("../../assets/evb/print-current-page.svg"),
        "evb:book-open-first-single" => {
            include_bytes!("../../assets/evb/book-open-first-single.svg")
        }
        "ph:magic-wand" => include_bytes!("../../assets/phosphor/magic-wand.svg"),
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
        "ph:file-arrow-down" => include_bytes!("../../assets/phosphor/file-arrow-down.svg"),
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
        // Wider than its box, for `ui::motion::icon`, which turns it.
        "ph:circle-notch" => include_bytes!("../../assets/evb/loading-circle.svg"),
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
        "ph:keyboard" => include_bytes!("../../assets/phosphor/keyboard.svg"),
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
        "ph:sparkle" => include_bytes!("../../assets/phosphor/sparkle.svg"),
        "ph:star" => include_bytes!("../../assets/phosphor/star.svg"),
        "ph:star-fill" => include_bytes!("../../assets/phosphor/star-fill.svg"),
        "ph:lightning-fill" => include_bytes!("../../assets/phosphor/lightning-fill.svg"),
        "ph:stop-circle" => include_bytes!("../../assets/phosphor/stop-circle.svg"),
        "ph:caret-up-down" => include_bytes!("../../assets/phosphor/caret-up-down.svg"),
        "ph:lock" => include_bytes!("../../assets/phosphor/lock.svg"),
        "ph:lock-open" => include_bytes!("../../assets/phosphor/lock-open.svg"),
        "evb:provider-claude" => PROVIDER_CLAUDE_SVG.as_bytes(),
        "evb:provider-openai" => PROVIDER_OPENAI_SVG.as_bytes(),
        "evb:provider-pi" => PROVIDER_PI_SVG.as_bytes(),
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
        "ph:arrow-down-bold" => include_bytes!("../../assets/phosphor/arrow-down-bold.svg"),
        "ph:arrow-down-left-bold" => {
            include_bytes!("../../assets/phosphor/arrow-down-left-bold.svg")
        }
        "ph:arrow-down-right-bold" => {
            include_bytes!("../../assets/phosphor/arrow-down-right-bold.svg")
        }
        "ph:arrow-left-bold" => include_bytes!("../../assets/phosphor/arrow-left-bold.svg"),
        "ph:arrow-right-bold" => include_bytes!("../../assets/phosphor/arrow-right-bold.svg"),
        "ph:arrow-up-bold" => include_bytes!("../../assets/phosphor/arrow-up-bold.svg"),
        "ph:arrow-up-left-bold" => include_bytes!("../../assets/phosphor/arrow-up-left-bold.svg"),
        "ph:arrow-up-right-bold" => include_bytes!("../../assets/phosphor/arrow-up-right-bold.svg"),
        "ph:arrows-out-fill" => include_bytes!("../../assets/phosphor/arrows-out-fill.svg"),
        "ph:arrows-out-line-horizontal-bold" => {
            include_bytes!("../../assets/phosphor/arrows-out-line-horizontal-bold.svg")
        }
        "ph:arrows-out-line-vertical-bold" => {
            include_bytes!("../../assets/phosphor/arrows-out-line-vertical-bold.svg")
        }
        "ph:book-open-fill" => include_bytes!("../../assets/phosphor/book-open-fill.svg"),
        "ph:bookmark-fill" => include_bytes!("../../assets/phosphor/bookmark-fill.svg"),
        "ph:bounding-box-bold" => include_bytes!("../../assets/phosphor/bounding-box-bold.svg"),
        "ph:chat-fill" => include_bytes!("../../assets/phosphor/chat-fill.svg"),
        "ph:chat-circle-dots-fill" => {
            include_bytes!("../../assets/phosphor/chat-circle-dots-fill.svg")
        }
        "ph:chat-circle-text-fill" => {
            include_bytes!("../../assets/phosphor/chat-circle-text-fill.svg")
        }
        "ph:circle-bold" => include_bytes!("../../assets/phosphor/circle-bold.svg"),
        "ph:clipboard-text-fill" => include_bytes!("../../assets/phosphor/clipboard-text-fill.svg"),
        "ph:corners-in-fill" => include_bytes!("../../assets/phosphor/corners-in-fill.svg"),
        "ph:corners-out-fill" => include_bytes!("../../assets/phosphor/corners-out-fill.svg"),
        "ph:crosshair-simple-bold" => {
            include_bytes!("../../assets/phosphor/crosshair-simple-bold.svg")
        }
        "ph:cursor-fill" => include_bytes!("../../assets/phosphor/cursor-fill.svg"),
        "ph:cursor-text-bold" => include_bytes!("../../assets/phosphor/cursor-text-bold.svg"),
        "ph:dot-outline-bold" => include_bytes!("../../assets/phosphor/dot-outline-bold.svg"),
        "ph:eye-fill" => include_bytes!("../../assets/phosphor/eye-fill.svg"),
        "ph:eye-slash-fill" => include_bytes!("../../assets/phosphor/eye-slash-fill.svg"),
        "ph:file-fill" => include_bytes!("../../assets/phosphor/file-fill.svg"),
        "ph:files-fill" => include_bytes!("../../assets/phosphor/files-fill.svg"),
        "ph:hand-fill" => include_bytes!("../../assets/phosphor/hand-fill.svg"),
        "ph:highlighter-fill" => include_bytes!("../../assets/phosphor/highlighter-fill.svg"),
        "ph:image-fill" => include_bytes!("../../assets/phosphor/image-fill.svg"),
        "ph:info-fill" => include_bytes!("../../assets/phosphor/info-fill.svg"),
        "ph:line-segment-bold" => include_bytes!("../../assets/phosphor/line-segment-bold.svg"),
        "ph:link-simple-bold" => include_bytes!("../../assets/phosphor/link-simple-bold.svg"),
        "ph:lock-fill" => include_bytes!("../../assets/phosphor/lock-fill.svg"),
        "ph:lock-open-fill" => include_bytes!("../../assets/phosphor/lock-open-fill.svg"),
        "ph:magnifying-glass-fill" => {
            include_bytes!("../../assets/phosphor/magnifying-glass-fill.svg")
        }
        "ph:note-fill" => include_bytes!("../../assets/phosphor/note-fill.svg"),
        "ph:pen-nib-fill" => include_bytes!("../../assets/phosphor/pen-nib-fill.svg"),
        "ph:pencil-fill" => include_bytes!("../../assets/phosphor/pencil-fill.svg"),
        "ph:pencil-simple-fill" => include_bytes!("../../assets/phosphor/pencil-simple-fill.svg"),
        "ph:rectangle-bold" => include_bytes!("../../assets/phosphor/rectangle-bold.svg"),
        "ph:rows-fill" => include_bytes!("../../assets/phosphor/rows-fill.svg"),
        "ph:scan-fill" => include_bytes!("../../assets/phosphor/scan-fill.svg"),
        "ph:scissors-fill" => include_bytes!("../../assets/phosphor/scissors-fill.svg"),
        "ph:scroll-fill" => include_bytes!("../../assets/phosphor/scroll-fill.svg"),
        "ph:selection-plus-bold" => include_bytes!("../../assets/phosphor/selection-plus-bold.svg"),
        "ph:sidebar-simple-fill" => include_bytes!("../../assets/phosphor/sidebar-simple-fill.svg"),
        "ph:sparkle-fill" => include_bytes!("../../assets/phosphor/sparkle-fill.svg"),
        "ph:square-split-horizontal-fill" => {
            include_bytes!("../../assets/phosphor/square-split-horizontal-fill.svg")
        }
        "ph:text-aa-bold" => include_bytes!("../../assets/phosphor/text-aa-bold.svg"),
        "ph:text-align-center-bold" => {
            include_bytes!("../../assets/phosphor/text-align-center-bold.svg")
        }
        "ph:text-columns-bold" => include_bytes!("../../assets/phosphor/text-columns-bold.svg"),
        "ph:text-strikethrough-bold" => {
            include_bytes!("../../assets/phosphor/text-strikethrough-bold.svg")
        }
        "ph:text-t-bold" => include_bytes!("../../assets/phosphor/text-t-bold.svg"),
        "ph:text-underline-bold" => include_bytes!("../../assets/phosphor/text-underline-bold.svg"),
        "ph:tree-view-fill" => include_bytes!("../../assets/phosphor/tree-view-fill.svg"),
        "ph:wave-sine-bold" => include_bytes!("../../assets/phosphor/wave-sine-bold.svg"),
        _ => return None,
    })
}

/// The icon of a control that is on: the filled one, or the bold one where filled is a box
/// around the sign, looks almost the same, or would say "a filled shape". An icon without a
/// heavier one stays as it is.
pub fn on(name: &'static str) -> &'static str {
    match name {
        "ph:star" => "ph:star-fill",
        "ph:arrow-down" => "ph:arrow-down-bold",
        "ph:arrow-down-left" => "ph:arrow-down-left-bold",
        "ph:arrow-down-right" => "ph:arrow-down-right-bold",
        "ph:arrow-left" => "ph:arrow-left-bold",
        "ph:arrow-right" => "ph:arrow-right-bold",
        "ph:arrow-up" => "ph:arrow-up-bold",
        "ph:arrow-up-left" => "ph:arrow-up-left-bold",
        "ph:arrow-up-right" => "ph:arrow-up-right-bold",
        "ph:arrows-out" => "ph:arrows-out-fill",
        "ph:arrows-out-line-horizontal" => "ph:arrows-out-line-horizontal-bold",
        "ph:arrows-out-line-vertical" => "ph:arrows-out-line-vertical-bold",
        "ph:book-open" => "ph:book-open-fill",
        "ph:bookmark" => "ph:bookmark-fill",
        "ph:bounding-box" => "ph:bounding-box-bold",
        "ph:chat" => "ph:chat-fill",
        "ph:chat-circle-dots" => "ph:chat-circle-dots-fill",
        "ph:chat-circle-text" => "ph:chat-circle-text-fill",
        "ph:circle" => "ph:circle-bold",
        "ph:clipboard-text" => "ph:clipboard-text-fill",
        "ph:corners-in" => "ph:corners-in-fill",
        "ph:corners-out" => "ph:corners-out-fill",
        "ph:crosshair-simple" => "ph:crosshair-simple-bold",
        "ph:cursor" => "ph:cursor-fill",
        "ph:cursor-text" => "ph:cursor-text-bold",
        "ph:dot-outline" => "ph:dot-outline-bold",
        "ph:eye" => "ph:eye-fill",
        "ph:eye-slash" => "ph:eye-slash-fill",
        "ph:file" => "ph:file-fill",
        "ph:files" => "ph:files-fill",
        "ph:hand" => "ph:hand-fill",
        "ph:highlighter" => "ph:highlighter-fill",
        "ph:image" => "ph:image-fill",
        "ph:info" => "ph:info-fill",
        "ph:line-segment" => "ph:line-segment-bold",
        "ph:link-simple" => "ph:link-simple-bold",
        "ph:lock" => "ph:lock-fill",
        "ph:lock-open" => "ph:lock-open-fill",
        "ph:magnifying-glass" => "ph:magnifying-glass-fill",
        "ph:note" => "ph:note-fill",
        "ph:pen-nib" => "ph:pen-nib-fill",
        "ph:pencil" => "ph:pencil-fill",
        "ph:pencil-simple" => "ph:pencil-simple-fill",
        "ph:rectangle" => "ph:rectangle-bold",
        "ph:rows" => "ph:rows-fill",
        "ph:scan" => "ph:scan-fill",
        "ph:scissors" => "ph:scissors-fill",
        "ph:scroll" => "ph:scroll-fill",
        "ph:selection-plus" => "ph:selection-plus-bold",
        "ph:sidebar-simple" => "ph:sidebar-simple-fill",
        "ph:sparkle" => "ph:sparkle-fill",
        "ph:square-split-horizontal" => "ph:square-split-horizontal-fill",
        "ph:text-aa" => "ph:text-aa-bold",
        "ph:text-align-center" => "ph:text-align-center-bold",
        "ph:text-columns" => "ph:text-columns-bold",
        "ph:text-strikethrough" => "ph:text-strikethrough-bold",
        "ph:text-t" => "ph:text-t-bold",
        "ph:text-underline" => "ph:text-underline-bold",
        "ph:tree-view" => "ph:tree-view-fill",
        "ph:wave-sine" => "ph:wave-sine-bold",
        _ => name,
    }
}

/// Brand marks matching Stable's `app/assets/icons/provider-{claude,openai,pi}.svg`.
const PROVIDER_CLAUDE_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 257" width="256" height="257" fill="none"><path fill="currentColor" d="m50.228 170.321 50.357-28.257.843-2.463-.843-1.361h-2.462l-8.426-.518-28.775-.778-24.952-1.037-24.175-1.296-6.092-1.297L0 125.796l.583-3.759 5.12-3.434 7.324.648 16.202 1.101 24.304 1.685 17.629 1.037 26.118 2.722h4.148l.583-1.685-1.426-1.037-1.101-1.037-25.147-17.045-27.22-18.017-14.258-10.37-7.713-5.25-3.888-4.925-1.685-10.758 7-7.713 9.397.649 2.398.648 9.527 7.323 20.35 15.75L94.817 91.9l3.889 3.24 1.555-1.102.195-.777-1.75-2.917-14.453-26.118-15.425-26.572-6.87-11.018-1.814-6.61c-.648-2.723-1.102-4.991-1.102-7.778l7.972-10.823L71.42 0 82.05 1.426l4.472 3.888 6.61 15.101 10.694 23.786 16.591 32.34 4.861 9.592 2.592 8.879.973 2.722h1.685v-1.556l1.36-18.211 2.528-22.36 2.463-28.776.843-8.1 4.018-9.722 7.971-5.25 6.222 2.981 5.12 7.324-.713 4.73-3.046 19.768-5.962 30.98-3.889 20.739h2.268l2.593-2.593 10.499-13.934 17.628-22.036 7.778-8.749 9.073-9.657 5.833-4.601h11.018l8.1 12.055-3.628 12.443-11.342 14.388-9.398 12.184-13.48 18.147-8.426 14.518.778 1.166 2.01-.194 30.46-6.481 16.462-2.982 19.637-3.37 8.88 4.148.971 4.213-3.5 8.62-20.998 5.184-24.628 4.926-36.682 8.685-.454.324.519.648 16.526 1.555 7.065.389h17.304l32.21 2.398 8.426 5.574 5.055 6.805-.843 5.184-12.962 6.611-17.498-4.148-40.83-9.721-14-3.5h-1.944v1.167l11.666 11.406 21.387 19.314 26.767 24.887 1.36 6.157-3.434 4.86-3.63-.518-23.526-17.693-9.073-7.972-20.545-17.304h-1.36v1.814l4.73 6.935 25.017 37.59 1.296 11.536-1.814 3.76-6.481 2.268-7.13-1.297-14.647-20.544-15.1-23.138-12.185-20.739-1.49.843-7.194 77.448-3.37 3.953-7.778 2.981-6.48-4.925-3.436-7.972 3.435-15.749 4.148-20.544 3.37-16.333 3.046-20.285 1.815-6.74-.13-.454-1.49.194-15.295 20.999-23.267 31.433-18.406 19.702-4.407 1.75-7.648-3.954.713-7.064 4.277-6.286 25.47-32.405 15.36-20.092 9.917-11.6-.065-1.686h-.583L44.07 198.125l-12.055 1.555-5.185-4.86.648-7.972 2.463-2.593 20.35-13.999-.064.065Z"/></svg>"#;

const PROVIDER_OPENAI_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 260" width="256" height="260" fill="none"><path fill="currentColor" d="M239.184 106.203a64.716 64.716 0 0 0-5.576-53.103C219.452 28.459 191 15.784 163.213 21.74A65.586 65.586 0 0 0 52.096 45.22a64.716 64.716 0 0 0-43.23 31.36c-14.31 24.602-11.061 55.634 8.033 76.74a64.665 64.665 0 0 0 5.525 53.102c14.174 24.65 42.644 37.324 70.446 31.36a64.72 64.72 0 0 0 48.754 21.744c28.481.025 53.714-18.361 62.414-45.481a64.767 64.767 0 0 0 43.229-31.36c14.137-24.558 10.875-55.423-8.083-76.483Zm-97.56 136.338a48.397 48.397 0 0 1-31.105-11.255l1.535-.87 51.67-29.825a8.595 8.595 0 0 0 4.247-7.367v-72.85l21.845 12.636c.218.111.37.32.409.563v60.367c-.056 26.818-21.783 48.545-48.601 48.601Zm-104.466-44.61a48.345 48.345 0 0 1-5.781-32.589l1.534.921 51.722 29.826a8.339 8.339 0 0 0 8.441 0l63.181-36.425v25.221a.87.87 0 0 1-.358.665l-52.335 30.184c-23.257 13.398-52.97 5.431-66.404-17.803ZM23.549 85.38a48.499 48.499 0 0 1 25.58-21.333v61.39a8.288 8.288 0 0 0 4.195 7.316l62.874 36.272-21.845 12.636a.819.819 0 0 1-.767 0L41.353 151.53c-23.211-13.454-31.171-43.144-17.804-66.405v.256Zm179.466 41.695-63.08-36.63L161.73 77.86a.819.819 0 0 1 .768 0l52.233 30.184a48.6 48.6 0 0 1-7.316 87.635v-61.391a8.544 8.544 0 0 0-4.4-7.213Zm21.742-32.69-1.535-.922-51.619-30.081a8.39 8.39 0 0 0-8.492 0L99.98 99.808V74.587a.716.716 0 0 1 .307-.665l52.233-30.133a48.652 48.652 0 0 1 72.236 50.391v.205ZM88.061 139.097l-21.845-12.585a.87.87 0 0 1-.41-.614V65.685a48.652 48.652 0 0 1 79.757-37.346l-1.535.87-51.67 29.825a8.595 8.595 0 0 0-4.246 7.367l-.051 72.697Zm11.868-25.58 28.138-16.217 28.188 16.218v32.434l-28.086 16.218-28.188-16.218-.052-32.434Z"/></svg>"#;

const PROVIDER_PI_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="165.29 165.29 469.43 469.43" width="469.43" height="469.43" fill="none"><path fill="currentColor" fill-rule="evenodd" d="M165.29 165.29H517.36V400H400V517.36H282.65V634.72H165.29ZM282.65 282.65V400H400V282.65Z"/><path fill="currentColor" d="M517.36 400H634.72V634.72H517.36Z"/></svg>"#;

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
