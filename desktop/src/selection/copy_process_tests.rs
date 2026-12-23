//! A scripted view process sends a second reply after a terminal failure. This
//! makes consuming the wrong reply observable without waiting for a timeout.
use super::*;
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

const ENGINE: &str = r#"#!/usr/bin/env python3
import json, os, sys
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
        if case == "open":
            reply("error", code="invalid-source", message="refused open")
        reply("opened")
    else:
        req = req["read"]
        p, g = req["payload"]["pageNumber"], req["generation"]
        with open("requests", "a") as log:
            print(p, file=log)
        if p == 2 and case == "modified":
            with open("book.pdf", "ab") as book:
                book.write(b"changed")
        if p == 2 and case in ("stale", "modified", "older", "missing"):
            reply("error", code="unavailable" if case == "missing" else "stale-revision",
                  message=case, generation=g-1 if case == "older" else g)
        reply("data", generation=g, data={"kind":"text","content":{"items":[{"str":str(p)}]}})
"#;

#[test]
fn copy_uses_only_the_current_terminal_reply() {
    if let Ok(case) = std::env::var("EVB_COPY_CASE") {
        let grant = Grant::acquire(std::env::current_dir().unwrap().join("book.pdf")).unwrap();
        let request = CopyRequest {
            first_page: 1,
            last_page: 3,
            first_offset: 0,
            last_offset: None,
            first_text: None,
            last_text: None,
        };
        let result = copy_pdf_file(grant, "revision".into(), &request, false);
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
                assert_eq!((result.text.as_str(), result.failed_pages), ("1\n3", 1));
                "open\n1\n2\n3\n"
            }
            "older" => {
                let result = result.unwrap();
                assert_eq!((result.text.as_str(), result.failed_pages), ("1\n2\n3", 0));
                "open\n1\n2\n3\n"
            }
            _ => unreachable!(),
        };
        assert_eq!(fs::read_to_string("requests").unwrap(), requests);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runner = dir.path().join("copy-test");
    let exe = std::env::current_exe().unwrap();
    if fs::hard_link(&exe, &runner).is_err() {
        fs::copy(exe, &runner).unwrap();
    }
    let engine = dir.path().join("evb-engine");
    fs::write(&engine, ENGINE).unwrap();
    fs::set_permissions(engine, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.path().join("book.pdf"), b"%PDF-1.4\n").unwrap();
    for case in ["open", "stale", "modified", "missing", "older"] {
        fs::write(dir.path().join("requests"), "").unwrap();
        let output = Command::new(&runner)
            .current_dir(dir.path())
            .args([
                "--exact",
                "selection::copy::process_tests::copy_uses_only_the_current_terminal_reply",
                "--nocapture",
            ])
            .env("EVB_COPY_CASE", case)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
