//! Text whose font the PDF does not carry takes its shapes from the installed
//! fonts, in the screen session and in a job alike. The font is synthetic and
//! lies in a home folder made for the test. Only Linux finds fonts that way.
#![cfg(target_os = "linux")]

use serde_json::{json, Value};
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const JAPANESE: &str = "<</Type/Font/Subtype/Type0/BaseFont/MS-Mincho/Encoding/90ms-RKSJ-H/DescendantFonts[<</Type/Font/Subtype/CIDFontType2/BaseFont/MS-Mincho/CIDSystemInfo<</Registry(Adobe)/Ordering(Japan1)/Supplement 2>>/FontDescriptor<</Type/FontDescriptor/FontName/MS-Mincho/Flags 6>>>>]>>";

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pdf(font: &str, text: &str) -> Vec<u8> {
    let content = format!("BT /F 50 Tf 20 20 Td {text} Tj ET");
    let objects = [
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_owned(),
        format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 100]/Contents 4 0 R/Resources<</Font<</F {font}>>>>>>"),
        format!("<</Length {}>>stream\n{content}\nendstream", content.len()),
    ];
    let mut out = "%PDF-1.7\n".to_owned();
    let mut offsets = String::new();
    for (number, object) in (1..).zip(&objects) {
        offsets += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{number} 0 obj\n{object}\nendobj\n");
    }
    let xref = out.len();
    out += &format!("xref\n0 5\n0000000000 65535 f \n{offsets}trailer<</Size 5/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF");
    out.into_bytes()
}

/// The answer of the engine as the app starts it.
fn engine(home: &Path, command: &str, input: &[u8]) -> Vec<u8> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_evb-engine"))
        .arg(command)
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap().stdout
}

fn dark(pixels: &[u8]) -> usize {
    pixels
        .chunks_exact(4)
        .filter(|pixel| pixel[0] < 128)
        .count()
}

/// The display and a raster job must agree, including when both can draw
/// the character with more than one installed face.
fn render(home: &Scratch, font: &str, text: &str, missing: bool) -> Vec<u8> {
    let path = home.0.join("page.pdf");
    fs::write(&path, pdf(font, text)).unwrap();
    let tile = json!({"width": 100, "height": 100, "opaque": true, "matrix": [1, 0, 0, -1, 0, 100], "slice": {"intent": "display"}});

    let mut render = tile.clone();
    render["generation"] = 1.into();
    render["page"] = 1.into();
    let open = json!({"open": {"path": path, "revision": "v1"}});
    let shown = engine(
        &home.0,
        "view",
        format!("{open}\n{}\n", json!({"render": render})).as_bytes(),
    );
    let frame = shown.splitn(3, |byte| *byte == b'\n').collect::<Vec<_>>();
    // The first frame answers `open` and has no payload.
    let header: Value = serde_json::from_slice(frame[1]).unwrap();
    assert_eq!(header["type"], "tile", "{header}");
    assert_eq!(header["missingText"], missing, "{text}");
    assert_eq!(
        header["substituted"],
        !missing && text != "<41>",
        "{header}"
    );

    let request = json!({"inputs": [path], "scratch": home.0, "job": {"kind": "pdf-operation", "options": {
        "operation": "renderPageTile", "pages": [1], "payload": tile,
    }}});
    let answer = engine(&home.0, "run", request.to_string().as_bytes());
    let answer = String::from_utf8(answer).unwrap();
    let result: Value = serde_json::from_str(answer.lines().last().unwrap()).unwrap();
    let output = result["result"]["output"].as_str().expect(&answer);
    assert_eq!(fs::read(home.0.join(output)).unwrap(), frame[2], "{text}");
    fs::remove_file(home.0.join(output)).unwrap();
    let job = home.0.join("job.json");
    fs::write(&job, request.to_string()).unwrap();
    let file_run = Command::new(env!("CARGO_BIN_EXE_evb-engine"))
        .arg("run")
        .arg(job)
        .env("HOME", &home.0)
        .output()
        .unwrap();
    assert!(file_run.status.success());
    let answer = String::from_utf8(file_run.stdout).unwrap();
    let result: Value = serde_json::from_str(answer.lines().last().unwrap()).unwrap();
    let output = result["result"]["output"].as_str().expect(&answer);
    assert!(
        fs::read(home.0.join(output)).unwrap() == frame[2],
        "run job.json {text}"
    );
    frame[2].to_vec()
}

#[test]
fn text_without_its_font_is_drawn_or_reported() {
    let home = Scratch(std::env::temp_dir().join(format!("evb-fonts-{}", std::process::id())));
    fs::create_dir_all(home.0.join(".fonts")).unwrap();
    // Asked for first by this name, before any font this machine has.
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/boxes.ttf"),
        home.0.join(".fonts/msmincho.ttc"),
    )
    .unwrap();
    let japanese = JAPANESE;
    // The installed face has a five-pixel bar for A. The original A in this
    // Japanese collection spans 34 columns and must keep both legs.
    let latin = render(&home, japanese, "<41>", false);
    let ink = latin
        .chunks_exact(4)
        .enumerate()
        .filter(|(_, pixel)| pixel[0] < 128)
        .map(|(index, _)| index % 100);
    assert_eq!(ink.clone().min(), Some(21));
    assert_eq!(ink.max(), Some(54));

    // A character for private use, which no installed font can be asked to have.
    let private = "<</Type/Font/Subtype/TrueType/BaseFont/MS-Mincho/FirstChar 65/LastChar 65/Widths[1000]/Encoding<</Differences[65/uniF0F0]>>>>";
    for (font, text, ink, missing) in [
        (japanese, "<93FA>", true, false),
        (private, "(A)", false, true),
    ] {
        assert_eq!(
            dark(&render(&home, font, text, missing)) > 100,
            ink,
            "{text}"
        );
    }
}

#[test]
fn shared_han_character_uses_the_regional_outline_on_screen_and_in_output() {
    let home = Scratch(std::env::temp_dir().join(format!("evb-regions-{}", std::process::id())));
    fs::create_dir_all(home.0.join(".fonts")).unwrap();
    // Use names separate from system Noto collections. U+65E5 is a
    // 200 by 800 bar at x=100 (SC), 400 (JP) or 700 (TC) in a 1000-unit em.
    let mut bars = include_bytes!("fixtures/regional-bars.ttc").to_vec();
    fs::write(home.0.join(".fonts/songti.ttc"), &bars).unwrap();
    // MS Mincho selects the first face. Put the Japanese bar first in its copy.
    bars.copy_within(20..24, 12);
    fs::write(home.0.join(".fonts/msmincho.ttc"), &bars).unwrap();

    for (name, ordering, encoding, left) in [
        ("STSongti-TC-Regular", "CNS1", "UniCNS-UTF16-H", 55),
        ("STSongti-SC-Regular", "CNS1", "UniCNS-UTF16-H", 55),
        ("STSongti-SC-Regular", "GB1", "UniGB-UTF16-H", 25),
        ("STSongti-TC-Regular", "GB1", "UniGB-UTF16-H", 25),
        ("MS-Mincho", "Japan1", "UniJIS-UTF16-H", 40),
    ] {
        let font = format!(
            "<</Type/Font/Subtype/Type0/BaseFont/{name}/Encoding/{encoding}/DescendantFonts[\
             <</Type/Font/Subtype/CIDFontType2/BaseFont/{name}/CIDSystemInfo\
             <</Registry(Adobe)/Ordering({ordering})/Supplement 2>>\
             /FontDescriptor<</Type/FontDescriptor/FontName/{name}/Flags 4>>>>]>>"
        );
        let pixels = render(&home, &font, "<65E5>", false);
        let ink = pixels
            .chunks_exact(4)
            .enumerate()
            .filter(|(_, pixel)| pixel[0] < 128)
            .map(|(index, _)| index % 100);
        assert_eq!(ink.clone().min(), Some(left), "{name} {ordering}");
        assert_eq!(ink.max(), Some(left + 9), "{name} {ordering}");
    }
}

#[test]
fn vertical_punctuation_uses_another_style_when_the_first_face_cannot_draw_it() {
    let home = Scratch(std::env::temp_dir().join(format!("evb-vertical-{}", std::process::id())));
    let folder = home.0.join(".fonts");
    fs::create_dir_all(&folder).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let font = "<</Type/Font/Subtype/Type0/BaseFont/YuMin/Encoding/90ms-RKSJ-V/DescendantFonts[<</Type/Font/Subtype/CIDFontType2/BaseFont/YuMin/CIDSystemInfo<</Registry(Adobe)/Ordering(Japan1)/Supplement 2>>>>]>>";
    let regular = folder.join("yumin.ttf");
    fs::copy(fixtures.join("boxes.ttf"), &regular).unwrap();
    let expected = render(&home, font, "<8141>", false);
    assert!(dark(&expected) > 0);
    fs::rename(&regular, folder.join("yumindb.ttf")).unwrap();
    fs::copy(fixtures.join("regional-bars.ttc"), &regular).unwrap();
    assert!(render(&home, font, "<8141>", false) == expected);
    fs::write(&regular, b"damaged").unwrap();
    assert!(render(&home, font, "<8141>", false) == expected);
}

#[test]
fn list_ready_replaces_a_prepared_page_with_missing_text() {
    use evb_pdf_tile::{set_system_fonts, SystemFont};
    use std::{
        io::{BufRead, BufReader, Read},
        os::unix::net::UnixStream,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        },
        task::Poll,
        time::Duration,
    };

    let home = Scratch(std::env::temp_dir().join(format!("fonts-ready-{}", std::process::id())));
    fs::create_dir_all(&home.0).unwrap();
    let path = home.0.join("early.pdf");
    fs::write(&path, pdf(JAPANESE, "<93FA>")).unwrap();
    let ready = Arc::new(AtomicBool::new(false));
    let listed = ready.clone();
    let font = SystemFont::new(
        Arc::new(include_bytes!("fixtures/boxes.ttf").as_slice()),
        "",
        400.,
    )
    .unwrap();
    set_system_fonts(Arc::new(move |query| {
        if listed.load(Ordering::Acquire) {
            Poll::Ready(font.resolve(query))
        } else {
            Poll::Pending
        }
    }));
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let (send, receive) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        evb_engine::view::serve_with_fonts(
            BufReader::new(server.try_clone().unwrap()),
            server,
            |_, notify| send.send(notify).unwrap(),
        )
        .unwrap();
    });
    let mut input = BufReader::new(client.try_clone().unwrap());
    let mut frame = || {
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        let header: Value = serde_json::from_str(&line).unwrap();
        let mut pixels = vec![0; header["bytes"].as_u64().unwrap() as usize];
        input.read_exact(&mut pixels).unwrap();
        (header, pixels)
    };
    writeln!(
        client,
        "{}",
        json!({"open":{"path":path,"revision":"v1","watchFonts":true}})
    )
    .unwrap();
    assert_eq!(frame().0["type"], "opened");
    let render = |id: u32| json!({"render":{"generation":id,"page":1,"width":100,"height":100,"opaque":true,"matrix":[1,0,0,-1,0,100],"slice":{"intent":"display"}}});
    writeln!(client, "{}", render(1)).unwrap();
    let (early, first) = frame();
    assert_eq!(early["provisional"], true, "{early}");
    writeln!(client, "{}", render(2)).unwrap();
    let (cached, second) = frame();
    assert_eq!(cached["reused"], true, "{cached}");
    assert!(first == second);
    ready.store(true, Ordering::Release);
    receive.recv().unwrap()();
    assert_eq!(frame().0["type"], "fonts-ready");
    writeln!(client, "{}", render(3)).unwrap();
    let (fresh, third) = frame();
    assert_eq!(fresh["reused"], false, "{fresh}");
    assert_eq!(fresh["missingText"], false);
    assert_eq!(fresh["substituted"], true);
    assert!(first != third && dark(&third) > 100);
    writeln!(client, "\"close\"").unwrap();
    assert_eq!(frame().0["type"], "closed");
    worker.join().unwrap();
}
