//! Read one observation per source page. Exclusion affects the reduction,
//! never the saved measurements, so re-including pages needs no new detection.
use crate::{
    policy::{analysis, override_for, physical, ANALYSIS, EDGE},
    source::{raster, Sheet},
    Result,
};
use evb_pdf_page_ops::ScanSource;
use evb_scan_cleanup::{
    io::raster::decode_gray_bytes,
    resolution::{fine_scan_candidate, fine_scan_evidence, BookResolution},
};
use serde_json::Value as V;

pub fn settle(
    sheets: &mut [Sheet],
    settings: &V,
    mut record: impl FnMut(usize) -> Result<V>,
    mut undetected: Option<&mut ScanSource<'_>>,
) -> Result<()> {
    let mut book = BookResolution::default();
    let mut candidates = Vec::new();
    for (i, sheet) in sheets.iter_mut().enumerate() {
        let (w, h) = physical(&sheet.view);
        if !fine_scan_candidate(w, h) || (sheet.inspected && (sheet.dpi - 72.).abs() > 0.5) {
            continue;
        }
        let r = record(i)?;
        let meta = &r["sourcePageMetadata"];
        if !sheet.inspected {
            let Some(dpi) = meta["sourceDpi"].as_f64() else {
                continue;
            };
            sheet.dpi = dpi;
        }
        if (sheet.dpi - 72.).abs() <= 0.5 && override_for(settings, i + 1)["excluded"] != true {
            candidates.push((i, meta["fineScanEvidence"].as_bool()));
        }
    }
    if candidates.len() >= 3 {
        for (i, saved) in candidates {
            let sheet = &sheets[i];
            let fine = if let Some(evidence) = saved {
                evidence
            } else if let Some(source) = undetected.as_deref_mut() {
                // An export without detection records has no analysis pass to reuse.
                let dpi = analysis(physical(&sheet.view), sheet.dpi);
                let bytes = raster(source, sheet, i as u32 + 1, dpi, false, ANALYSIS)?;
                let gray = decode_gray_bytes(&bytes, ANALYSIS, EDGE as u32)?;
                fine_scan_evidence(&gray, f64::from(dpi), sheet.dpi) == Some(true)
            } else {
                false
            };
            book.observe(fine);
        }
    }
    for sheet in sheets {
        let (w, h) = physical(&sheet.view);
        sheet.scan_dpi = book.scan_dpi(sheet.dpi, w, h);
    }
    Ok(())
}
