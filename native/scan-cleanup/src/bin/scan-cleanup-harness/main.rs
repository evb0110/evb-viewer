mod corpus;
mod evaluate;
mod geometry;
mod report;

use evaluate::{compare_catastrophes, evaluate_corpus};
use evb_scan_cleanup::calibration::CalibrationConfig;
use report::{read_baseline, write_reports};
use scan_primitives::parallel::ThreadPoolBuilder;
use std::{env, path::PathBuf, process::ExitCode, thread};

#[derive(Debug)]
struct Arguments {
    out: PathBuf,
    baseline: Option<PathBuf>,
    calibration: CalibrationConfig,
    geometry_only: bool,
    book_inputs: bool,
}

fn main() -> ExitCode {
    let arguments = match parse_arguments() {
        Ok(Some(arguments)) => arguments,
        Ok(None) => return ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("scan-cleanup-harness: {error}");
            return ExitCode::from(2);
        }
    };
    match run(arguments) {
        Ok(regressions) if regressions.is_empty() => ExitCode::SUCCESS,
        Ok(regressions) => {
            eprintln!("catastrophe budget exceeded:");
            for regression in regressions {
                eprintln!("  {regression}");
            }
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("scan-cleanup-harness: {error}");
            ExitCode::from(2)
        }
    }
}

fn run(arguments: Arguments) -> Result<Vec<String>, String> {
    let corpus = corpus::build_corpus()?;
    if arguments.book_inputs {
        let baseline = read_baseline(
            &arguments
                .baseline
                .ok_or("--book-inputs requires --baseline")?,
        )?;
        if !corpus
            .iter()
            .map(|entry| &entry.identity)
            .eq(&baseline.corpus.fixture_identities)
        {
            return Err("book inputs differ from the harness baseline".into());
        }
        std::fs::create_dir_all(&arguments.out).map_err(|e| e.to_string())?;
        let mut sheets = Vec::new();
        for entry in corpus {
            let png = evb_scan_cleanup::io::png::encode_gray(&entry.image)?;
            std::fs::write(arguments.out.join(format!("{}.png", entry.id)), png)
                .map_err(|e| e.to_string())?;
            sheets.push(serde_json::json!({
                "id": entry.id, "dpi": entry.dpi, "layout": entry.truth.layout,
                "tilt": entry.truth.skew_degrees, "tone": entry.truth.requires_tonal_preservation,
                "dimensions": [entry.image.width(), entry.image.height()],
                "markers": entry.truth.punctuation.iter().map(|m| [m.x, m.y, m.radius]).collect::<Vec<_>>(),
            }));
        }
        println!("{}", serde_json::Value::Array(sheets));
        return Ok(Vec::new());
    }
    let threads = thread::available_parallelism().map_or(1, |count| count.get());
    let pool = ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|error| format!("failed to build fixed-size thread pool: {error}"))?;
    if arguments.geometry_only {
        let sheets = pool.install(|| geometry::measure(&corpus))?;
        let path = report::write_geometry(&arguments.out, &sheets)?;
        println!("wrote {}", path.display());
        return Ok(Vec::new());
    }
    let report = pool.install(|| evaluate_corpus(&corpus, threads, arguments.calibration))?;
    write_reports(&arguments.out, &report)?;

    println!(
        "wrote {} and {}",
        arguments.out.join("report.md").display(),
        arguments.out.join("report.json").display()
    );
    println!("catastrophes: {}", report.comparable.total_catastrophes());

    arguments
        .baseline
        .map(|path| {
            let baseline = read_baseline(&path)?;
            compare_catastrophes(&report.comparable, &baseline)
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

fn parse_arguments() -> Result<Option<Arguments>, String> {
    let mut out = default_output_directory();
    let mut baseline = None;
    let mut calibration = CalibrationConfig::default();
    let mut book_inputs = false;
    let mut geometry_only = false;
    let mut arguments = env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--" => continue,
            "--out" => {
                out = PathBuf::from(
                    arguments
                        .next()
                        .ok_or_else(|| "--out requires a directory".to_string())?,
                );
            }
            "--baseline" => {
                baseline =
                    Some(PathBuf::from(arguments.next().ok_or_else(|| {
                        "--baseline requires a JSON path".to_string()
                    })?));
            }
            "--legacy-calibration" => calibration = CalibrationConfig::legacy(),
            "--book-inputs" => book_inputs = true,
            "--geometry" => geometry_only = true,
            "--help" | "-h" => {
                println!(
                    "Usage: scan-cleanup-harness [--out <directory>] [--baseline <report.json>] [--legacy-calibration] [--geometry | --book-inputs]\n\
                     --geometry only writes geometry.json: every sheet's cut and content boxes\n\
                     Default output: <repository>/.devkit/scratch/scan-cleanup-harness/"
                );
                return Ok(None);
            }
            _ => return Err(format!("unknown argument: {argument}")),
        }
    }
    Ok(Some(Arguments {
        out,
        baseline,
        calibration,
        geometry_only,
        book_inputs,
    }))
}

fn default_output_directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(".devkit/scratch/scan-cleanup-harness")
}

#[cfg(test)]
mod tests {
    use super::corpus;
    use evb_scan_cleanup::engine::render::{
        clean_page_with_canonical_analysis, CanonicalAnalysisPlane,
    };
    use scan_primitives::parallel::{prelude::*, ThreadPoolBuilder};
    use std::thread;

    #[test]
    #[ignore = "the complete 51-page corpus across three render DPIs is release-only"]
    fn tracked_corpus_routes_reconciliation_and_leaf_resolution_are_dpi_identical() {
        const DPIS: [f64; 3] = [298.0, 299.0, 300.0];
        let corpus = corpus::build_corpus().unwrap();
        let threads = thread::available_parallelism().map_or(1, |count| count.get());
        let pool = ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .expect("failed to build fixed-size thread pool");
        let tasks: Vec<(usize, usize)> = (0..corpus.len())
            .flat_map(|entry_index| (0..DPIS.len()).map(move |dpi_index| (entry_index, dpi_index)))
            .collect();

        let all_identities = pool.install(|| {
            tasks
                .into_par_iter()
                .map(|(entry_index, dpi_index)| {
                    let entry = &corpus[entry_index];
                    let dpi = DPIS[dpi_index];
                    let mut options = entry.options.clone();
                    options.dpi = dpi;
                    options.skip_blank_pages = true;
                    let scale = dpi / entry.dpi.max(1.0);
                    let working = entry.image.resample_to_dimensions(
                        ((entry.image.width() as f64 * scale).round() as usize).max(1),
                        ((entry.image.height() as f64 * scale).round() as usize).max(1),
                    );
                    let result = clean_page_with_canonical_analysis(
                        &working,
                        CanonicalAnalysisPlane {
                            gray: &entry.image,
                            color: None,
                            dpi: entry.dpi,
                        },
                        &options,
                        0,
                    )
                    .unwrap_or_else(|error| panic!("{} at {dpi} DPI: {error}", entry.id));
                    (
                        result.blank_outputs_skipped,
                        result
                            .outputs
                            .iter()
                            .map(|output| {
                                let source_region = output.metadata.source_region;
                                let canonical_x = |value: f64| {
                                    (value * entry.image.width() as f64 / working.width() as f64)
                                        .round() as usize
                                };
                                let canonical_y = |value: f64| {
                                    (value * entry.image.height() as f64 / working.height() as f64)
                                        .round() as usize
                                };
                                let working_extent = |pixels: usize| {
                                    let points = pixels as f64 / output.metadata.render_dpi * 72.0;
                                    // Recover the integer working-plane extent before projecting to
                                    // canonical coordinates so sub-pixel integer-raster rounding on
                                    // the shorter axis does not compound with the 298/299/300 DPI
                                    // resampling quantization.
                                    (points / 72.0 * options.dpi).round()
                                };
                                (
                                    output.metadata.half,
                                    output.metadata.binarization_mode,
                                    output
                                        .metadata
                                        .binarization_diagnostics
                                        .and_then(|diagnostics| diagnostics.spread_plan)
                                        .map(|plan| plan.decision),
                                    (
                                        canonical_x(source_region.x),
                                        canonical_y(source_region.y),
                                        canonical_x(source_region.width),
                                        canonical_y(source_region.height),
                                    ),
                                    // Compare the output's physical extent: an enlarged
                                    // B&W leaf reports more pixels at a finer resolution.
                                    (
                                        canonical_x(working_extent(output.metadata.output_width)),
                                        canonical_y(working_extent(output.metadata.output_height)),
                                    ),
                                )
                            })
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        });

        for (entry, identities) in corpus.iter().zip(all_identities.chunks_exact(DPIS.len())) {
            assert!(
                identities.windows(2).all(|pair| pair[0] == pair[1]),
                "{} changed route/reconciliation/leaf resolution: {identities:?}",
                entry.id,
            );
        }
    }
}
