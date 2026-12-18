//! The independent PDF verifier hashes sorted JSON with JavaScript number
//! formatting. Normalize decimal numbers before hashing, including signed zero.
use crate::{ConvertOptions, Result};
use evb_scan_cleanup::job::Page;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt::Write;

fn canonical(value: &Value, out: &mut String) -> Result<()> {
    match value {
        Value::Number(n) => {
            let f = n.as_f64().ok_or("Invalid stamp number")?;
            if f == 0. {
                out.push('0')
            } else if (1e-6..1e21).contains(&f.abs()) {
                write!(out, "{f}")?
            } else {
                let exponent = format!("{f:e}");
                if f.abs() >= 1e21 {
                    out.push_str(&exponent.replace('e', "e+"))
                } else {
                    out.push_str(&exponent)
                }
            }
        }
        Value::Array(rows) => {
            out.push('[');
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    out.push(',')
                }
                canonical(row, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort_unstable();
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',')
                }
                out.push_str(&serde_json::to_string(key)?);
                out.push(':');
                canonical(&map[key], out)?;
            }
            out.push('}');
        }
        _ => out.push_str(&value.to_string()),
    }
    Ok(())
}
fn hash(digest: sha2::digest::Output<Sha256>) -> String {
    let mut out = String::with_capacity(64);
    for b in digest {
        write!(out, "{b:02x}").expect("string write");
    }
    out
}
fn digest(value: &Value) -> Result<String> {
    let mut text = String::new();
    canonical(value, &mut text)?;
    Ok(hash(Sha256::digest(text)))
}
pub(crate) fn build(
    host: &impl evb_native_support::job::Host,
    options: &ConvertOptions,
    pages: &[Page],
    records: &[Value],
    mappings: &[Value],
) -> Result<(String, String)> {
    let mut source = Sha256::new();
    let len = host.input_len(0)?;
    let mut buffer = vec![0; 1 << 20];
    for offset in (0..len).step_by(buffer.len()) {
        let size = (len - offset).min(buffer.len() as u64) as usize;
        host.read_at(0, offset, &mut buffer[..size])?;
        source.update(&buffer[..size]);
    }
    let mut plans = vec![];
    let mut digests = vec![];
    let settings = &options.settings;
    let lossless = settings["preserveOriginalQuality"] == true;
    for page in pages {
        let n = page.index + 1;
        let mut plan = serde_json::to_value(&page.options)?;
        plan["qualityPath"] = json!(if lossless { "lossless" } else { "raster" });
        plan["preserveOriginalQuality"] = json!(lossless);
        plan["layoutMode"] = settings["layoutMode"].clone();
        plan["readingOrder"] = settings["readingOrder"].clone();
        if let Some(geometry) = plan
            .get_mut("sourceCleanupGeometry")
            .filter(|g| !g.is_null())
        {
            *geometry =
                json!({"schemaVersion":geometry["schemaVersion"],"sha256":digest(geometry)?});
        }
        digests.push(json!({"sourcePage":n,"planSha256":digest(&plan)?,"evidenceSha256":digest(&records[page.index])?}));
        plans.push(json!({"sourcePage":n,"options":plan}));
    }
    let mut ordered = mappings.to_vec();
    ordered.sort_by_key(|m| m["outputOrdinal"].as_u64().unwrap_or(u64::MAX));
    let build = json!({"coreSchemaId":"urn:evb:scan-cleanup:stamp:v1","coreBuildId":"evb-scan-job-v1","nativeBinarySha256s":{},"assemblerBackend":if lossless{"native-pdf-page-ops"}else{"native-pdf-image-combine"},"transportMode":if lossless{"source-preserved"}else{"engine"}});
    let mut stamp = json!({"sourceSha256":hash(source.finalize()),"effectiveOptions":{"perSourcePage":plans},"outputMappings":ordered,"pagePlanDigests":digests,"buildIds":build});
    let resolved = digest(&stamp)?;
    stamp["resolvedPlanSha256"] = json!(resolved);
    stamp["schemaVersion"] = json!(1);
    let mut text = String::new();
    canonical(&stamp, &mut text)?;
    let mut hex = String::with_capacity(text.len() * 2);
    for b in text.bytes() {
        write!(hex, "{b:02x}")?
    }
    Ok((hex, resolved))
}
