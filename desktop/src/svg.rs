//! An SVG picture as a PNG a page can hold.
//!
//! The app starts itself with `--draw-svg` for each one: a few bytes of SVG can ask for hours of work
//! or all the memory there is, and a drawing on a thread of the app cannot be stopped. The child ends
//! itself at `TIME` or `MEMORY`, and when its input closes, as it does with the end of the app. It
//! reads the length and bytes of the picture from its input, opens no file or address the picture
//! names, and answers with `Drawn` on its output.
use resvg::{
    tiny_skia,
    usvg::{
        self,
        roxmltree::{Document, ParsingOptions},
    },
};
use std::{
    borrow::Cow,
    io::{self, Read as _, Write as _},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// The most SVG text read, also after unpacking an `svgz` (Stable's `maxSvgBytes`).
const MAX_BYTES: usize = 4 << 20;
/// The longer side of the drawing in pixels. An SVG is sharp at any size, so a small one is drawn
/// larger than it is placed, and a huge one no larger than a page can show.
const SIDE: (f32, f32) = (2048., 4096.);
const TIME: Duration = Duration::from_secs(20);
/// How long the app waits for a child that did not end itself.
#[cfg(not(test))]
const PATIENCE: Duration = Duration::from_secs(23);
const MEMORY: u64 = 1 << 30;

/// Memory limit for one `--draw-svg` helper scaled to live available RAM.
pub(crate) fn memory_limit_for(available: Option<u64>) -> u64 {
    const MIN_MEMORY: u64 = 128 << 20;
    available.map_or(MEMORY, |avail| (avail / 2).clamp(MIN_MEMORY, MEMORY))
}
/// The child's exit codes for a picture beyond the limits and for one with HTML. Every other failure
/// is an unreadable one.
const TOO_LARGE: i32 = 3;
const HTML: i32 = 4;

#[derive(Debug, PartialEq)]
pub enum Refused {
    Unreadable,
    TooLarge,
    /// Holds HTML, as the labels of many diagram tools are. Nothing here can draw it.
    Html,
}

pub struct Drawn {
    pub png: Vec<u8>,
    /// The picture's own width and height. The PNG has whole pixels, so a thin one has other
    /// proportions.
    pub size: [f32; 2],
}

/// Whether the bytes are SVG text, or packed: of the picture files only `svgz` is a gzip file.
pub fn is_svg(bytes: &[u8]) -> bool {
    let start = &bytes[..bytes.len().min(64 << 10)];
    let text = start.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(start);
    bytes.starts_with(&[0x1F, 0x8B])
        || (text.trim_ascii_start().starts_with(b"<")
            && text
                .windows(4)
                .any(|name| matches!(name, b"<svg" | b":svg")))
}

/// Draws the picture in a process of its own.
#[cfg(not(test))]
pub fn drawn(bytes: &[u8]) -> io::Result<Result<Drawn, Refused>> {
    if bytes.len() > MAX_BYTES {
        return Ok(Err(Refused::TooLarge));
    }
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("--draw-svg");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        &mut command,
        windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
    );
    ask(command, bytes, PATIENCE)
}

fn ask(
    mut command: Command,
    bytes: &[u8],
    patience: Duration,
) -> io::Result<Result<Drawn, Refused>> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(io::Error::other("no pipes to the drawing process"));
    };
    let picture = [&(bytes.len() as u32).to_le_bytes()[..], bytes].concat();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // The child reads everything before it answers. One that ended early says why with its code.
        let _ = input.write_all(&picture);
        let mut answer = Vec::new();
        let read = output.read_to_end(&mut answer);
        // The input stays open until the child has ended: closing it would end the child.
        let _ = tx.send((read.map(|_| answer), input));
    });
    let Ok((answer, _input)) = rx.recv_timeout(patience) else {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(Err(Refused::TooLarge));
    };
    let status = child.wait()?;
    let answer = answer?;
    Ok(match (status.code(), answer.split_first_chunk::<8>()) {
        (Some(0), Some((&[a, b, c, d, e, f, g, h], png))) => Ok(Drawn {
            png: png.to_vec(),
            size: [[a, b, c, d], [e, f, g, h]].map(f32::from_le_bytes),
        }),
        (Some(TOO_LARGE), _) => Err(Refused::TooLarge),
        (Some(HTML), _) => Err(Refused::Html),
        _ => Err(Refused::Unreadable),
    })
}

/// The test binary has no `--draw-svg`; `tests/draw_svg.rs` runs the app's own.
#[cfg(test)]
pub fn drawn(bytes: &[u8]) -> io::Result<Result<Drawn, Refused>> {
    Ok(draw(bytes))
}

/// `--draw-svg`: the child process.
pub fn main() -> i32 {
    let limit = memory_limit_for(crate::ledger::host_available_memory());
    std::thread::spawn(move || {
        let started = Instant::now();
        let own = std::process::id();
        while started.elapsed() < TIME
            && crate::task_manager::sys::memory(own).is_none_or(|bytes| bytes < limit)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::process::exit(TOO_LARGE);
    });
    // Groups are drawn by recursion, up to 1024 deep.
    let drawing = std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
        let bytes = picture(&mut io::stdin().lock()).map_err(|_| Refused::Unreadable)?;
        std::thread::spawn(|| {
            let _ = io::stdin().read(&mut [0]);
            std::process::exit(1);
        });
        draw(&bytes)
    });
    match drawing.map(|thread| thread.join()) {
        Ok(Ok(Ok(Drawn { png, size }))) => {
            let mut output = io::stdout().lock();
            let written = output
                .write_all(size.map(f32::to_le_bytes).as_flattened())
                .and_then(|()| output.write_all(&png))
                .and_then(|()| output.flush());
            i32::from(written.is_err())
        }
        Ok(Ok(Err(Refused::TooLarge))) => TOO_LARGE,
        Ok(Ok(Err(Refused::Html))) => HTML,
        _ => 1,
    }
}

fn picture(input: &mut impl io::Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_BYTES {
        return Err(io::Error::other("oversized picture"));
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn unpacked(bytes: &[u8]) -> Result<Cow<'_, [u8]>, Refused> {
    let mut bytes = Cow::Borrowed(bytes);
    if bytes.starts_with(&[0x1F, 0x8B]) {
        let mut unpacked = Vec::new();
        flate2::read::GzDecoder::new(&*bytes)
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut unpacked)
            .map_err(|_| Refused::Unreadable)?;
        bytes = Cow::Owned(unpacked);
    }
    if bytes.len() > MAX_BYTES {
        return Err(Refused::TooLarge);
    }
    Ok(bytes)
}

fn parsed(bytes: &[u8]) -> Result<Document<'_>, Refused> {
    let text = std::str::from_utf8(bytes).map_err(|_| Refused::Unreadable)?;
    let options = ParsingOptions {
        // Illustrator names its namespaces with entities.
        allow_dtd: true,
        ..Default::default()
    };
    Document::parse_with_options(text.trim_start_matches('\u{FEFF}'), options)
        .map_err(|_| Refused::Unreadable)
}

/// Whether a browser would show HTML in this picture. The drawing leaves it out without an error. What
/// stands beside it for other programs is no replacement: diagram tools shorten the labels there.
fn has_html(picture: &Document) -> bool {
    // An attribute that hides HTML is no proof where one of these can overrule it, or draw a part of a
    // hidden group elsewhere.
    let overruled = picture.descendants().any(|node| {
        matches!(
            node.tag_name().name(),
            "style" | "link" | "script" | "set" | "animate" | "use"
        ) || node.pi().is_some_and(|pi| pi.target == "xml-stylesheet")
    });
    picture.descendants().any(|node| {
        let empty = |side: &str| {
            node.attribute(side)
                .is_some_and(|side| side.trim().parse::<f32>() == Ok(0.))
        };
        let hidden = || {
            let mut outer = node.ancestors();
            !overruled
                && !outer.clone().any(|outer| outer.has_attribute("style"))
                && (empty("width")
                    || empty("height")
                    || outer.any(|outer| outer.attribute("display") == Some("none")))
        };
        node.tag_name().name() == "foreignObject"
            && matches!(
                node.tag_name().namespace(),
                None | Some("http://www.w3.org/2000/svg")
            )
            && !hidden()
            && node.children().any(|inside| {
                inside.is_element()
                    || inside.is_text() && inside.text().is_some_and(|text| !text.trim().is_empty())
            })
            // Illustrator keeps its own data in one that no browser shows.
            && node.attribute("requiredExtensions").is_none_or(|names| {
                names.split_whitespace().all(|name| {
                    matches!(
                        name,
                        "http://www.w3.org/1999/xhtml" | "http://www.w3.org/1998/Math/MathML"
                    )
                })
            })
    })
}

fn draw(bytes: &[u8]) -> Result<Drawn, Refused> {
    let bytes = unpacked(bytes)?;
    let picture = parsed(&bytes)?;
    if has_html(&picture) {
        return Err(Refused::Html);
    }
    let text = picture.input_text();
    let html_inside = AtomicBool::new(false);
    let picture_inside = usvg::ImageHrefResolver::default_data_resolver();
    let mut options = usvg::Options {
        // What a browser gives a picture that names no size.
        default_size: usvg::Size::from_wh(300., 150.).ok_or(Refused::Unreadable)?,
        image_href_resolver: usvg::ImageHrefResolver {
            // The default opens the file an `href` names. Pictures inside the SVG stay.
            resolve_string: Box::new(|_, _| None),
            resolve_data: Box::new(|mime, data, options| {
                if is_svg(&data)
                    && unpacked(&data)
                        .is_ok_and(|bytes| parsed(&bytes).is_ok_and(|inside| has_html(&inside)))
                {
                    html_inside.store(true, Ordering::Relaxed);
                }
                picture_inside(mime, data, options)
            }),
        },
        ..Default::default()
    };
    // Finding the installed fonts takes a while. A picture inside this one can hold text too.
    if text.contains("text") || text.contains("image/svg") {
        options.fontdb = Arc::new(fonts());
    }
    let tree = usvg::Tree::from_xmltree(&picture, &options).map_err(|error| match error {
        usvg::Error::ElementsLimitReached => Refused::TooLarge,
        _ => Refused::Unreadable,
    })?;
    if html_inside.load(Ordering::Relaxed) {
        return Err(Refused::Html);
    }
    let own = tree.size();
    let longest = own.width().max(own.height());
    let scale = longest.clamp(SIDE.0, SIDE.1) / longest;
    let pixels = |side: f32| (side * scale).round().max(1.) as u32;
    let (width, height) = (pixels(own.width()), pixels(own.height()));
    let mut canvas = tiny_skia::Pixmap::new(width, height).ok_or(Refused::TooLarge)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(width as f32 / own.width(), height as f32 / own.height()),
        &mut canvas.as_mut(),
    );
    Ok(Drawn {
        png: canvas.encode_png().map_err(|_| Refused::Unreadable)?,
        size: [own.width(), own.height()],
    })
}

/// The installed fonts. Text whose font is missing falls back to the serif one, and without that
/// it would not be drawn at all.
fn fonts() -> usvg::fontdb::Database {
    use usvg::fontdb::{Database, Family, Query};
    let mut fonts = Database::new();
    fonts.load_system_fonts();
    let serif = Query {
        families: &[Family::Serif],
        ..Default::default()
    };
    if fonts.query(&serif).is_none() {
        let any = fonts
            .faces()
            .find_map(|face| face.families.first().map(|(name, _)| name.clone()));
        if let Some(name) = any {
            fonts.set_serif_family(name);
        }
    }
    fonts
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    fn svg(attributes: &str, content: &str) -> Vec<u8> {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}>{content}</svg>"#)
            .into_bytes()
    }

    fn pixels(bytes: &[u8]) -> (image::RgbaImage, [f32; 2]) {
        let drawn = draw(bytes).unwrap();
        let image = image::load_from_memory(&drawn.png).unwrap().to_rgba8();
        (image, drawn.size)
    }

    #[test]
    fn a_process_that_does_not_end_is_stopped() {
        let mut command = if cfg!(windows) {
            Command::new("ping")
        } else {
            Command::new("sleep")
        };
        if cfg!(windows) {
            command.args(["-n", "60", "127.0.0.1"]);
        } else {
            command.arg("60");
        }
        let started = Instant::now();
        let answer = ask(command, b"<svg/>", Duration::from_millis(200)).unwrap();
        assert_eq!(answer.err(), Some(Refused::TooLarge));
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_small_picture_is_drawn_sharp_and_a_huge_one_within_the_limit() {
        let (icon, size) = pixels(&svg(
            r#"width="32" height="16""#,
            r##"<rect width="16" height="16" fill="#ff0000"/>"##,
        ));
        assert_eq!((icon.dimensions(), size), ((2048, 1024), [32., 16.]));
        assert_eq!(icon.get_pixel(1000, 500).0, [255, 0, 0, 255]);
        assert_eq!(
            icon.get_pixel(1100, 500).0[3],
            0,
            "nothing drawn stays clear"
        );

        let (poster, _) = pixels(&svg(r#"width="100000" height="50000""#, ""));
        assert_eq!(poster.dimensions(), (4096, 2048));
        let (boxed, _) = pixels(&svg(r#"viewBox="0 0 10 40""#, ""));
        assert_eq!(boxed.dimensions(), (512, 2048));
    }

    #[test]
    fn a_picture_inside_is_drawn_and_a_file_it_names_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("private.png");
        let mut png = Vec::new();
        image::DynamicImage::from(image::RgbaImage::from_pixel(
            8,
            8,
            image::Rgba([0, 0, 255, 255]),
        ))
        .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        std::fs::write(&file, &png).unwrap();
        let shown = |href: &str| {
            let (image, _) = pixels(&svg(
                r#"width="8" height="8""#,
                &format!(r#"<image width="8" height="8" href="{href}"/>"#),
            ));
            image.get_pixel(1024, 1024).0
        };
        let inside = base64::engine::general_purpose::STANDARD.encode(&png);
        assert_eq!(
            shown(&format!("data:image/png;base64,{inside}")),
            [0, 0, 255, 255]
        );
        assert_eq!(shown(&file.display().to_string()), [0; 4]);
    }

    #[test]
    fn a_picture_with_html_labels_is_refused_and_one_that_loses_nothing_is_drawn() {
        let label = |attributes: &str, content: &str| {
            svg(
                r#"width="32" height="32""#,
                &format!("<foreignObject {attributes}>{content}</foreignObject>"),
            )
        };
        let html = r#"<div xmlns="http://www.w3.org/1999/xhtml">Start</div>"#;
        let sized = r#"width="32" height="16""#;
        let labelled = label(sized, html);
        assert_eq!(draw(&labelled).err(), Some(Refused::Html));
        let prefixed = r#"<s:svg xmlns:s="http://www.w3.org/2000/svg"><s:foreignObject>A</s:foreignObject></s:svg>"#;
        assert_eq!(draw(prefixed.as_bytes()).err(), Some(Refused::Html));
        // The shortened text that diagram tools leave for other programs.
        let shortened = format!(
            "<switch><foreignObject {sized}>{html}</foreignObject><text>St...</text></switch>"
        );
        assert_eq!(draw(&svg("", &shortened)).err(), Some(Refused::Html));
        let inside = base64::engine::general_purpose::STANDARD.encode(&labelled);
        let nested =
            format!(r#"<image width="8" height="8" href="data:image/svg+xml;base64,{inside}"/>"#);
        assert_eq!(draw(&svg("", &nested)).err(), Some(Refused::Html));

        // CSS and the like can show what an attribute hides.
        for shown in [
            label(r#"display="none" style="display:inline""#, html),
            label(r#"width="0" height="9" style="width:9px""#, html),
            svg(
                "",
                &format!(
                    r#"<style>foreignObject {{ display: inline }}</style><foreignObject display="none">{html}</foreignObject>"#
                ),
            ),
            svg(
                "",
                &format!(
                    r#"<g display="none" style="display:inline"><foreignObject>{html}</foreignObject></g>"#
                ),
            ),
            svg(
                "",
                &format!(
                    r##"<g display="none"><foreignObject id="a">{html}</foreignObject></g><use href="#a"/>"##
                ),
            ),
        ] {
            assert_eq!(draw(&shown).err(), Some(Refused::Html));
        }

        let own_data = r#"requiredExtensions="http://ns.adobe.com/AdobeIllustrator/10.0/" width="1" height="1""#;
        for nothing_lost in [
            label(sized, " <!-- nothing --> "),
            label(r#"width="0" height="0""#, html),
            label(r#"display="none""#, html),
            label(r#"xmlns="urn:other""#, html),
            svg(
                "",
                &format!("<!-- <foreignObject>{html}</foreignObject> -->"),
            ),
            label(own_data, "<data/>"),
        ] {
            assert!(draw(&nothing_lost).is_ok());
        }
    }

    #[test]
    fn a_packed_picture_is_unpacked_only_up_to_the_limit() {
        let pack = |bytes: &[u8]| {
            let mut packed = flate2::write::GzEncoder::new(Vec::new(), Default::default());
            packed.write_all(bytes).unwrap();
            packed.finish().unwrap()
        };
        let packed = pack(&svg(r#"width="4" height="4""#, ""));
        assert!(is_svg(&packed));
        assert_eq!(pixels(&packed).0.dimensions(), (2048, 2048));

        let bomb = pack(&svg("", &" ".repeat(MAX_BYTES)));
        assert!(bomb.len() < MAX_BYTES / 100);
        assert_eq!(draw(&bomb).err(), Some(Refused::TooLarge));
    }

    #[test]
    fn svg_text_is_recognized_behind_a_prologue_and_other_text_is_not() {
        for text in [
            "<svg/>",
            "\u{FEFF}<?xml version=\"1.0\"?>\n<!-- drawn -->\n<svg:svg xmlns:svg=\"x\"/>",
        ] {
            assert!(is_svg(text.as_bytes()), "{text}");
        }
        for bytes in [b"%PDF-1.7 <svg".as_slice(), b"<html></html>", b""] {
            assert!(!is_svg(bytes));
        }
        assert_eq!(draw(b"<svg").err(), Some(Refused::Unreadable));
    }

    #[test]
    fn memory_limit_scales_with_available_memory() {
        assert_eq!(memory_limit_for(Some(4 << 30)), MEMORY);
        assert_eq!(memory_limit_for(Some(512 << 20)), 256 << 20);
        assert_eq!(memory_limit_for(Some(128 << 20)), 128 << 20);
        assert_eq!(memory_limit_for(None), MEMORY);
    }
}
