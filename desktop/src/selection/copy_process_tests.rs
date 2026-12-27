//! A scripted view process sends a second reply after a terminal failure. This
//! makes consuming the wrong reply observable without waiting for a timeout.
use super::*;
use std::{fs, process::Command};

const ENGINE: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
case = os.environ["EVB_COPY_CASE"]
def reply(kind, **fields):
    print(json.dumps(dict(type=kind, bytes=0, **fields)), flush=True)
for line in sys.stdin:
    req = json.loads(line)
    if req == "close":
        reply("closed")
        break
    if "open" in req:
        with open("requests", "a") as log:
            print("open", file=log)
        if case == "hung-open":
            time.sleep(60)
        if case == "replaced":
            with open("other.pdf", "wb") as other:
                other.write(b"%PDF-1.4 another book")
            os.replace("other.pdf", "book.pdf")
        if case == "open":
            reply("error", code="invalid-source", message="refused open")
        if case == "djvu":
            reply("opened", djvu={"epoch":1, "pageCount":3, "docType":"single", "pages":[None]*3})
        else:
            reply("opened")
    elif "djvuRead" in req:
        req = req["djvuRead"]
        p, g = req["task"]["pageNumber"], req["generation"]
        with open("requests", "a") as log:
            print(p, file=log)
        if p == 2:
            reply("error", code="unavailable", message="no such component", generation=g)
        else:
            zones = [{"type":"line", "lineId":0, "text":f"line {p}", "xmin":0, "ymin":0, "xmax":60, "ymax":9}]
            reply("data", generation=g, data={"op":"page-text", "value":{"text":f"line {p}",
                  "pageWidth":60, "pageHeight":90, "zones":zones}})
    else:
        req = req["read"]
        p, g = req["payload"]["pageNumber"], req["generation"]
        with open("requests", "a") as log:
            print(p, file=log)
        if case == "quote":
            if p == 1:
                reply("error", code="unavailable", message="no text", generation=g)
            else:
                reply("data", generation=g, data={"kind":"text", "content":{
                    "items":[{"str":"words" if p == 2 else "  "}], "hasUncountedText":p == 2}})
            continue
        if p == 2 and case == "hung":
            time.sleep(60)
        if p == 2 and case == "modified":
            with open("book.pdf", "ab") as book:
                book.write(b"changed")
        if p == 2 and case in ("stale", "modified", "older", "missing"):
            reply("error", code="unavailable" if case == "missing" else "stale-revision",
                  message=case, generation=g-1 if case == "older" else g)
        item = {"str":str(p), "dir":"ltr", "transform":[20,0,0,20,100,700], "width":10, "height":20,
                "fontName":"f", "hasEOL":False}
        reply("data", generation=g, data={"kind":"text","content":{"items":[item],"styles":{}}})
"#;

#[test]
fn copy_uses_only_the_current_terminal_reply() {
    if let Ok(case) = std::env::var("EVB_COPY_CASE") {
        let grant = Grant::acquire(std::env::current_dir().unwrap().join("book.pdf")).unwrap();
        if let Some(pages) = std::env::var_os("EVB_COPY_PAGES") {
            assert_eq!(pages, "chosen");
            let mut found = Vec::new();
            let pages_found = Cell::new(0);
            let started = Instant::now();
            let asked = |last: &str| fs::read_to_string("requests").unwrap().ends_with(last);
            // An engine that hangs is given up as soon as it has the request.
            let stopped = || match case.as_str() {
                "hung" => asked("2\n"),
                "hung-open" => asked("open\n"),
                _ => pages_found.get() == 3,
            };
            let result = read_pages(
                grant,
                "revision".into(),
                [3, 2, 5, 9],
                &stopped,
                |page, text| {
                    pages_found.set(pages_found.get() + 1);
                    found.push((page, text.ok().map(|text| text.text().to_owned())));
                    page
                },
            );
            let three = (3, Some("3".to_owned()));
            assert!(started.elapsed() < Duration::from_secs(20), "{case}");
            match case.as_str() {
                // One page's failure leaves the others, and a stop reads no more.
                "missing" => {
                    assert_eq!(result, Ok(vec![3, 2, 5]));
                    assert_eq!(found, [three, (2, None), (5, Some("5".to_owned()))]);
                }
                "modified" => {
                    assert_eq!(
                        result,
                        Err(ReadError::Changed("stale-revision: modified".into()))
                    );
                    assert_eq!(found, [three]);
                }
                // The engine opened another file at the same path and read it without a fault.
                "replaced" => {
                    assert!(matches!(result, Err(ReadError::Changed(_))), "{result:?}");
                    assert_eq!(found.len(), 3);
                }
                // A stop during a page keeps the pages before it and asks for no other.
                "hung" => {
                    assert_eq!(result, Ok(vec![3, 2]));
                    assert_eq!(found, [three, (2, None)]);
                    assert_eq!(fs::read_to_string("requests").unwrap(), "open\n3\n2\n");
                }
                "hung-open" => {
                    assert!(matches!(result, Err(ReadError::Engine(_))) && found.is_empty());
                    assert_eq!(fs::read_to_string("requests").unwrap(), "open\n");
                }
                _ => unreachable!(),
            }
            return;
        }
        let request = CopyRequest {
            first_page: 1,
            last_page: 3,
            // Inside the first line of a DjVu, which is copied whole.
            first_offset: if case == "djvu" { 2 } else { 0 },
            last_offset: None,
            first_text: None,
            last_text: None,
        };
        let source = if case == "djvu" {
            TextSource::djvu(grant, "revision".into(), Arc::default())
        } else {
            TextSource::pdf(grant, "revision".into())
        };
        let result = copy_file(source, &request, false);
        let requests = match case.as_str() {
            "open" => {
                assert!(result.unwrap_err().contains("refused open"));
                "open\n"
            }
            "stale" => {
                assert!(result.unwrap_err().contains("stale"));
                "open\n1\n2\n"
            }
            "modified" => {
                assert!(result.unwrap_err().contains("modified"));
                "open\n1\n2\n"
            }
            "missing" => {
                let result = result.unwrap();
                assert_eq!((result.text.as_str(), result.problems.count), ("1\n3", 1));
                "open\n1\n2\n3\n"
            }
            "djvu" => {
                let result = result.unwrap();
                assert_eq!(
                    (result.text.as_str(), result.problems.count),
                    ("line 1\nline 3", 1)
                );
                "open\n1\n2\n3\n"
            }
            "older" => {
                let result = result.unwrap();
                assert_eq!(
                    (result.text.as_str(), result.problems.count),
                    ("1\n2\n3", 0)
                );
                "open\n1\n2\n3\n"
            }
            _ => unreachable!(),
        };
        assert_eq!(fs::read_to_string("requests").unwrap(), requests);
        return;
    }
    let whole = ["open", "stale", "modified", "missing", "older", "djvu"].map(|case| (case, None));
    let chosen =
        ["missing", "modified", "replaced", "hung", "hung-open"].map(|case| (case, Some("chosen")));
    run_copy_cases(
        "selection::copy::process_tests::copy_uses_only_the_current_terminal_reply",
        whole.into_iter().chain(chosen),
    );
}

pub(crate) fn run_copy_cases<'a>(
    test: &str,
    cases: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) {
    let dir = tempfile::tempdir().unwrap();
    let runner = dir.path().join("copy-test");
    let exe = std::env::current_exe().unwrap();
    crate::test_exec::copy_executable(&exe, &runner);
    let engine = dir.path().join("evb-engine");
    crate::test_exec::write_script(&engine, ENGINE);
    fs::write(dir.path().join("book.pdf"), b"%PDF-1.4\n").unwrap();
    for (case, pages) in cases {
        fs::write(dir.path().join("requests"), "").unwrap();
        let output = Command::new(&runner)
            .current_dir(dir.path())
            .args([
                "--exact",
                test,
                // Lets the copy find the stand-in engine beside it.
                "--include-ignored",
                "--nocapture",
            ])
            .env("EVB_COPY_CASE", case)
            .envs(pages.map(|pages| ("EVB_COPY_PAGES", pages)))
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{case}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
