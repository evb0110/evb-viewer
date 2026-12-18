use super::*;
use serde_json::{json, Value};
use std::io;

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../../protocol-fixtures/pdf-optimization.json"
    ))
    .unwrap()
}

#[test]
fn typescript_policy() {
    let cases = golden();
    for row in cases["settings"].as_array().unwrap() {
        let options: OptimizeOptions = serde_json::from_value(row[0].clone()).unwrap();
        assert_eq!(
            options.resolve(),
            serde_json::from_value::<Settings>(row[1].clone()).unwrap()
        );
    }
    for row in cases["dpi"].as_array().unwrap() {
        let args = &row[0];
        let options: OptimizeOptions = serde_json::from_value(
            json!({"preset":"custom","settings":{"maxDpi":args[0],"imageScale":args[2]}}),
        )
        .unwrap();
        assert_eq!(
            json!(options.resolve().dpi(args[1].as_f64(), false)),
            row[1]
        );
    }
    for row in cases["render"].as_array().unwrap() {
        let options: OptimizeOptions = serde_json::from_value(row["options"].clone()).unwrap();
        assert_eq!(
            json!(options.resolve().dpi(
                row["sourceDpi"].as_f64(),
                row["directRecompressEligible"] == true
            )),
            row["dpi"]
        );
    }
    for row in cases["suggestion"].as_array().unwrap() {
        let (bytes, pages, images, scans, expected): (
            BytesBreakdown,
            u32,
            u32,
            u32,
            OptimizePreset,
        ) = serde_json::from_value(row.clone()).unwrap();
        assert_eq!(bytes.recommend(pages, images, scans), expected);
    }
    for row in cases["refusals"].as_array().unwrap() {
        let p = &row["profile"];
        assert_eq!(
            json!(refusal(
                p["isSigned"] == true,
                p["isEncrypted"] == true,
                p["pdfaLevel"].as_str(),
                p["hasXfa"] == true,
                row["allowRemovePdfa"] == true
            )),
            row["reason"]
        );
    }
}

struct Fixture {
    bytes: Vec<u8>,
    root: PathBuf,
}
impl Host for Fixture {
    fn input_len(&self, _: usize) -> io::Result<u64> {
        Ok(self.bytes.len() as u64)
    }
    fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.bytes.as_slice().read_at(offset, buffer)
    }
    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        Ok(Box::new(File::create(self.root.join(name))?))
    }
    fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let file = self.root.join(name);
        file.exists().then(|| fs::read(file)).transpose()
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        fs::rename(self.root.join(from), self.root.join(to))
    }
    fn remove(&self, name: &str) -> io::Result<()> {
        fs::remove_file(self.root.join(name))
    }
    fn progress(&self, _: u32, _: u32) -> io::Result<()> {
        Ok(())
    }
    fn workers(&self) -> usize {
        1
    }
}

#[test]
fn optimize_fixtures() -> Result<()> {
    let root = std::env::temp_dir().join(format!("optimize-{}", std::process::id()));
    for row in golden()["fixtures"].as_array().unwrap() {
        let name = row[0].as_str().unwrap();
        let expected = &row[1];
        let bytes = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures")
                .join(name),
        )?;
        fs::create_dir(&root)?;
        let host = Fixture {
            bytes,
            root: root.clone(),
        };
        let options = serde_json::from_value(json!({"preset":expected["preset"]}))?;
        let result = optimize(&host, &options);
        let output = host.scratch("output")?;
        fs::remove_dir_all(&root)?;
        let report = result?;
        assert_eq!(report.outcome, OptimizeOutcome::Ready, "{report:?}");
        assert_eq!(json!(report.diagnostics), expected["diagnostics"]);
        assert_eq!(report.page_count, expected["pageCount"]);
        assert_eq!(report.optimized_pages, expected["optimizedPages"]);
        assert_eq!(output.unwrap().len() as u64, report.optimized_bytes);
        assert!(
            report.optimized_bytes <= expected["optimizedBytes"].as_u64().unwrap(),
            "{name} {report:?}"
        );
    }
    Ok(())
}
