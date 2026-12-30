use evb_engine::{run_with_progress, Control, Event};
use std::{
    env, fs,
    io::{self, BufRead, Write},
    process::ExitCode,
};

#[cfg(target_os = "macos")]
#[global_allocator]
static ALLOCATOR: evb_native_support::allocator::EngineAllocator =
    evb_native_support::allocator::EngineAllocator;

fn emit(event: &Event) -> io::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, event)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn execute(json: &[u8]) -> io::Result<ExitCode> {
    let control = Control::default();
    let event = run_with_progress(json, &control, &|event| {
        if emit(&event).is_err() {
            control.cancel();
        }
    });
    emit(&event)?;
    Ok(if matches!(event, Event::Result { .. }) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn main() -> io::Result<ExitCode> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    evb_engine::system_fonts::install(!args.iter().any(|command| command == "view"));
    match args.as_slice() {
        [command] if command == "--version" => {
            println!("evb-engine {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        [command, path] if command == "run" => execute(&fs::read(path)?),
        [command] if command == "run" || command == "serve" => {
            for line in io::stdin().lock().split(b'\n') {
                let status = execute(&line?)?;
                if command == "run" {
                    return Ok(status);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        [command] if command == "view" => {
            evb_native_support::allocator::return_freed_buffers();
            // The window stays smooth only if a page being computed leaves it
            // cores. More than half brought pages about a tenth faster.
            #[cfg(not(target_family = "wasm"))]
            let _ = rayon::ThreadPoolBuilder::new()
                .num_threads(
                    std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2)),
                )
                .build_global();
            evb_engine::view::serve(io::BufReader::new(io::stdin()), io::stdout().lock())?;
            Ok(ExitCode::SUCCESS)
        }
        _ => {
            eprintln!("Usage: evb-engine run [job.json] | serve | view");
            Ok(ExitCode::FAILURE)
        }
    }
}
