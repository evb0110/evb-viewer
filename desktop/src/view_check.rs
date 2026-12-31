//! `evb-viewer-next --view-check FILE LOG` drives one view session against
//! the real engine and writes one JSON line per check to LOG. It is the M04
//! lifecycle check on every lane: a reply of an older generation never
//! surfaces, a kill during a render is followed by a fresh process serving
//! the next request, and closing leaves no engine process.
use crate::{
    engine::{Error, Reply, Tile},
    session::{Session, TileRequest},
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
const KILL_RUNS: usize = 5;
/// How long the large render runs before the kill. The check fails if the
/// render finishes within it, so every kill lands during a render.
const KILL_AFTER: Duration = Duration::from_millis(10);

fn small(generation: u64) -> TileRequest {
    TileRequest {
        generation,
        page: 2,
        matrix: [1.0, 0.0, 0.0, -1.0, 0.0, 512.0],
        width: 512,
        height: 512,
        exact_placement: false,
        preview: false,
        view: None,
        opaque: true,
        slice: json!({"intent": "display"}),
    }
}

/// The largest tile the engine admits, at four times page size.
fn large(generation: u64) -> TileRequest {
    TileRequest {
        generation,
        page: 1,
        matrix: [4.0, 0.0, 0.0, -4.0, 0.0, 4096.0],
        width: 4096,
        height: 4096,
        exact_placement: false,
        preview: false,
        view: None,
        opaque: true,
        slice: json!({"intent": "display"}),
    }
}

fn milliseconds(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 1e5).round() / 100.0
}

/// The next reply that answers a request, skipping `opened`.
fn answer(session: &mut Session) -> Result<Reply, Error> {
    loop {
        match session.next(REPLY_TIMEOUT) {
            None => return Err(Error::new("timeout", "no reply from the view process")),
            Some(Ok(Reply::Opened)) => continue,
            Some(Ok(Reply::Failed { error, .. })) | Some(Err(error)) => return Err(error),
            Some(Ok(reply)) => return Ok(reply),
        }
    }
}

fn tile(session: &mut Session) -> Result<Tile, Error> {
    match answer(session)? {
        Reply::Tile(tile) => Ok(tile),
        reply => Err(Error::new(
            "protocol",
            format!("expected a tile, got {reply:?}"),
        )),
    }
}

pub fn run(file: PathBuf, log: PathBuf) -> Result<(), Error> {
    let mut log = File::create(log)?;
    let result = checks(file, &mut log);
    if let Err(error) = &result {
        writeln!(
            log,
            "{}",
            json!({"check": "failed", "error": error.to_string()})
        )?;
    }
    result
}

fn checks(file: PathBuf, log: &mut File) -> Result<(), Error> {
    let mut record = |line: Value| -> Result<(), Error> { Ok(writeln!(log, "{line}")?) };
    let mut session = Session::open(file, "view-check".into())?;
    let mut generation = 1;
    session.read_viewer_data(generation, json!({"kind": "document"}))?;
    let Reply::Data { data, payload, .. } = answer(&mut session)? else {
        return Err(Error::new("protocol", "expected viewer data"));
    };
    record(json!({
        "check": "document",
        "data": data,
        "payloadBytes": payload.len(),
        "pid": session.process_id(),
    }))?;

    generation += 1;
    let started = Instant::now();
    session.render(large(generation))?;
    let full = tile(&mut session)?;
    let large_ms = milliseconds(started.elapsed());
    generation += 1;
    let started = Instant::now();
    session.render(small(generation))?;
    tile(&mut session)?;
    let small_ms = milliseconds(started.elapsed());
    record(json!({
        "check": "warm",
        "largeTileMs": large_ms,
        "largeTileBytes": full.pixels.len(),
        "smallTileMs": small_ms,
    }))?;

    // Two requests back to back: the newer generation makes the older tile
    // stale, so only the newer one surfaces.
    let old = generation + 1;
    generation += 2;
    session.render(large(old))?;
    session.render(small(generation))?;
    let surfaced = tile(&mut session)?;
    record(
        json!({"check": "old-generation", "sent": [old, generation], "surfaced": surfaced.generation}),
    )?;
    if surfaced.generation != generation {
        return Err(Error::new(
            "check",
            "a tile of an older generation surfaced",
        ));
    }

    for run in 1..=KILL_RUNS {
        generation += 1;
        session.render(large(generation))?;
        if let Some(reply) = session.next(KILL_AFTER) {
            return Err(Error::new(
                "check",
                format!(
                    "the render answered before the kill: {:?}",
                    reply.map(|_| ())
                ),
            ));
        }
        let killed = session.process_id();
        let started = Instant::now();
        session.restart()?;
        let gone = started.elapsed();
        generation += 1;
        session.render(small(generation))?;
        let next = tile(&mut session)?;
        let served = started.elapsed();
        let fresh = session.process_id();
        record(json!({
            "check": "kill",
            "run": run,
            "killedPid": killed,
            "killedDuringRenderAfterMs": milliseconds(KILL_AFTER),
            "freshPid": fresh,
            "killToGoneMs": milliseconds(gone),
            "killToNextTileMs": milliseconds(served),
            "nextTileGeneration": next.generation,
            "nextTileSize": [next.width, next.height],
            "nextTileBytes": next.pixels.len(),
            "nextTileReusedAPreparedPage": next.reused,
        }))?;
        if next.generation != generation || killed == fresh {
            return Err(Error::new(
                "check",
                "the next tile did not come from a fresh process",
            ));
        }
    }

    let pid = session.process_id();
    let started = Instant::now();
    session.close()?;
    record(json!({"check": "close", "pid": pid, "closeMs": milliseconds(started.elapsed())}))
}
