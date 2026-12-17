use evb_djvu::{render, Document};
use sha2::{Digest, Sha256};
use std::path::Path;
#[test]
fn native_rgb() {
    let root = Path::new("../../tests/fixtures");
    let mut lines = include_str!("../../../tests/fixtures/djvu/native-rgb.sha256")
        .lines()
        .peekable();
    let mut failures = vec![];
    while let Some(line) = lines.peek() {
        let name = line.split_whitespace().next().unwrap();
        let path = root.join(name);
        let data = std::fs::read(&path).unwrap();
        let mut doc = Document::open(&data).unwrap();
        for i in 0..doc.page_count {
            let p = doc
                .page(i + 1, |id| {
                    Ok(std::fs::read(path.parent().unwrap().join(id)).unwrap())
                })
                .unwrap();
            let bytes = render(p, &Default::default())
                .unwrap_or_else(|e| panic!("{name} {} {e}", i + 1))
                .unwrap()
                .bytes;
            let actual = format!(
                "{} {} {} {} {}",
                name,
                i + 1,
                p.width(),
                p.height(),
                Sha256::digest(bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            let expected = lines.next().unwrap();
            if actual != expected {
                eprintln!("{actual}");
                failures.push((name, i + 1));
            }
            p.evict_render_cache();
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
