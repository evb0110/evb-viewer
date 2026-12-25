//! The print trial: a parent that starts one child for each measured job.
use evb_desktop::{look, made};

const PAGES: &[u8] = include_bytes!("pages.pdf");
#[cfg(windows)]
const NAMES: [&str; 21] = [
    "6 pt text",
    "hairlines and dashes",
    "highlight over text",
    "stamp with alpha",
    "soft masks",
    "gradients",
    "CMYK picture",
    "1 bit scan 600 dpi",
    "Hebrew and Arabic",
    "CJK",
    "Type 3 font",
    "form fields",
    "hidden marks",
    "turned page",
    "A3",
    "Letter",
    "like DjVu",
    "JPEG 300 dpi",
    "pattern and text clip",
    "highlight over scan",
    "control: real glyph runs",
];

#[cfg(not(windows))]
fn main() {
    let dir = std::env::temp_dir();
    for (name, data) in [
        ("pages", PAGES.to_vec()),
        ("text", made::text_page(7)),
        ("scan", made::scan_page(7)),
    ] {
        let path = dir.join(format!("print-trial-{name}.pdf"));
        std::fs::write(&path, data).expect("a writable temp folder");
        println!("{name}");
        look::pdf(&path.to_string_lossy());
    }
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "child") {
        run::child(&args[1..]);
        return;
    }
    run::parent();
    // The lane goes on to a release build this branch does not have.
    println!("@@ TRIAL DONE, ending the lane here on purpose");
    std::process::exit(1);
}

#[cfg(windows)]
mod run {
    use super::*;
    use evb_desktop::device::{Blend, Choice, Pixels};
    use evb_desktop::job::{Print, memory};
    use hayro_interpret::hayro_syntax::Pdf;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    const PDF: &str = "Microsoft Print to PDF";
    const XPS: &str = "Microsoft XPS Document Writer";
    const LIMIT: Duration = Duration::from_secs(240);

    /// No new job after this, so the lane's own limit never cuts a job off.
    const BUDGET: Duration = Duration::from_secs(28 * 60);

    fn late() -> bool {
        static BEGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        BEGIN.get_or_init(Instant::now).elapsed() > BUDGET
    }

    fn shell(script: &str) {
        println!("$ {script}");
        match Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
        {
            Ok(out) => print!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
            Err(error) => println!("could not start: {error}"),
        }
    }

    fn start(args: &[&str]) -> Option<std::process::Child> {
        let me = std::env::current_exe().ok()?;
        Command::new(me)
            .arg("child")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok()
    }
    fn end(args: &[&str], child: Option<std::process::Child>) {
        println!("@@ {}", args.join(" | "));
        match child.and_then(|c| c.wait_with_output().ok()) {
            Some(out) => {
                print!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                if !out.status.success() {
                    println!("  CHILD FAILED {}", out.status);
                }
            }
            None => println!("  CHILD NOT STARTED"),
        }
    }
    /// Runs the jobs four at a time, in order of printing.
    fn together(jobs: &[Vec<&str>]) {
        for group in jobs.chunks(4) {
            let running: Vec<_> = group.iter().map(|job| (job, start(job))).collect();
            for (job, child) in running {
                end(job, child);
            }
        }
    }

    fn folder_bytes(path: &Path) -> u64 {
        std::fs::read_dir(path)
            .map(|d| {
                d.filter_map(|e| e.ok()?.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }
    fn watched(job: &[&str]) {
        if late() {
            println!("@@ {} | LEFT OUT, no time", job.join(" | "));
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let spool = std::thread::spawn(move || {
            let mut most = 0;
            while !flag.load(Ordering::Relaxed) {
                most = most.max(folder_bytes(Path::new(
                    r"C:\Windows\System32\spool\PRINTERS",
                )));
                std::thread::sleep(Duration::from_millis(250));
            }
            most
        });
        let flag = stop.clone();
        let helpers = std::thread::spawn(move || {
            let mut most = std::collections::BTreeMap::<String, u64>::new();
            while !flag.load(Ordering::Relaxed) {
                let list = Command::new("tasklist")
                    .args(["/fo", "csv", "/nh"])
                    .output()
                    .map(|o| o.stdout)
                    .unwrap_or_default();
                for line in String::from_utf8_lossy(&list).lines() {
                    let name = line.split('"').nth(1).unwrap_or("").to_lowercase();
                    if [
                        "spoolsv.exe",
                        "printfilterpipelinesvc.exe",
                        "printisolationhost.exe",
                        "splwow64.exe",
                    ]
                    .contains(&name.as_str())
                    {
                        let last = line.split("\",\"").last().unwrap_or("");
                        let kib: u64 = last
                            .chars()
                            .filter(char::is_ascii_digit)
                            .collect::<String>()
                            .parse()
                            .unwrap_or(0);
                        let seen = most.entry(name).or_default();
                        *seen = (*seen).max(kib / 1024);
                    }
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            most
        });
        end(job, start(job));
        stop.store(true, Ordering::Relaxed);
        println!(
            "  spool folder at most {:.1} MB, helper programs at most (MiB) {:?}",
            spool.join().unwrap_or(0) as f64 / 1e6,
            helpers.join().unwrap_or_default()
        );
    }

    pub fn parent() {
        late();
        shell(
            "(Get-CimInstance Win32_OperatingSystem).Caption + ' ' + [Environment]::OSVersion.Version; Get-Service Spooler | Format-List Name,Status,StartType",
        );
        shell(
            "Get-Printer | Format-Table Name,DriverName,PortName; Get-WindowsOptionalFeature -Online | Where-Object FeatureName -like 'Printing*' | Format-Table FeatureName,State",
        );
        shell(
            "foreach ($f in 'Printing-PrintToPDFServices-Features','Printing-XPSServices-Features') { Enable-WindowsOptionalFeature -Online -NoRestart -All -FeatureName $f | Format-List Online,RestartNeeded }; Start-Service Spooler; Get-Printer | Format-Table Name,DriverName,PortName",
        );
        shell(
            "foreach ($d in 'Microsoft Print To PDF','Microsoft XPS Document Writer v4') { if (-not (Get-Printer | Where-Object DriverName -eq $d)) { Add-PrinterDriver -Name $d; Add-Printer -Name ($d -replace ' v4','') -DriverName $d -PortName 'PORTPROMPT:' } }; Get-Printer | Format-Table Name,DriverName,PortName",
        );

        let numbers: Vec<String> = (1..=21).map(|n: usize| n.to_string()).collect();
        let mut jobs: Vec<Vec<&str>> = numbers
            .iter()
            .map(|n| vec!["one", n.as_str(), "effect", "bitmap", "150", ""])
            .collect();
        for (n, blend, pixels, dpi) in [
            ("3", "effect", "bitmap", "600"),
            ("3", "under", "bitmap", "150"),
            ("3", "min", "bitmap", "150"),
            ("4", "effect", "bitmap", "600"),
            ("5", "effect", "bitmap", "600"),
            ("20", "effect", "bitmap", "600"),
            ("20", "under", "bitmap", "150"),
            ("20", "min", "bitmap", "150"),
            ("7", "effect", "wic", "150"),
            ("8", "effect", "wic", "150"),
            ("17", "effect", "wic", "150"),
            ("18", "effect", "wic", "150"),
        ] {
            jobs.push(vec!["one", n, blend, pixels, dpi, ""]);
        }
        together(&jobs);
        for printer in [PDF, XPS] {
            watched(&["all", "0", "effect", "bitmap", "300", printer]);
            watched(&["all", "0", "night", "bitmap", "600", printer]);
            watched(&["all", "0", "under", "wic", "300", printer]);
        }
        together(&[
            vec!["long", "text", "effect", "bitmap", "300", ""],
            vec!["long", "scan", "effect", "bitmap", "300", ""],
            vec!["long", "scan", "effect", "wic", "300", ""],
        ]);
        for printer in [PDF, XPS] {
            watched(&["long", "text", "effect", "bitmap", "300", printer]);
            watched(&["long", "text", "night", "bitmap", "600", printer]);
            watched(&["long", "scan", "effect", "wic", "300", printer]);
            watched(&["long", "scan", "night", "bitmap", "600", printer]);
        }
    }

    pub fn child(args: &[String]) {
        if let Err(error) = work(args) {
            println!("  ERROR {error}");
            std::process::exit(3);
        }
    }

    fn work(args: &[String]) -> windows::core::Result<()> {
        let [kind, what, blend, pixels, dpi, printer] = args else {
            panic!("six words")
        };
        let choice = Choice {
            blend: match blend.as_str() {
                "under" => Blend::Under,
                "min" => Blend::Min,
                _ => Blend::Effect,
            },
            pixels: if pixels == "wic" {
                Pixels::Wic
            } else {
                Pixels::Bitmap
            },
        };
        let queue = (!printer.is_empty()).then_some(printer.as_str());
        let ending = if printer == PDF { "pdf" } else { "xps" };
        let path = std::env::temp_dir().join(format!("trial-{}.{ending}", std::process::id()));
        let path = path.to_string_lossy().into_owned();
        let begin = Instant::now();
        let night = blend == "night";
        // The night version draws its pictures with a job that stays empty.
        let target = if night { None } else { queue };
        let own = if night {
            format!("{path}.empty")
        } else {
            path.clone()
        };
        let mut print = Print::start(target, &own, dpi.parse().unwrap_or(150.0), choice)?;
        if night {
            pictures(&mut print, kind == "long", what, printer, &path, begin);
        } else if kind == "long" {
            long(&mut print, what, &path, begin)?;
        } else {
            let pdf = Pdf::new(PAGES.to_vec()).expect("the twenty pages");
            let one: usize = what.parse().unwrap_or(0);
            for n in 1..=21 {
                if one != 0 && n != one {
                    continue;
                }
                let (list, size) = match pdf.pages().get(n - 1) {
                    Some(page) => print.draw.page(page)?,
                    None => print.draw.glyph_page()?,
                };
                println!("  page {n} {}: {:?}", NAMES[n - 1], print.draw.notes);
                if let Err(error) = print.add(list, size) {
                    println!("  ERROR AddPage {n}: {error}");
                }
            }
            print.finish()?;
        }
        settle(&path, queue.is_some());
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        let (private, peak) = memory();
        println!(
            "  file {:.2} MB, {:.1} s, private {private} MiB, peak {peak} MiB",
            size as f64 / 1e6,
            begin.elapsed().as_secs_f64()
        );
        if kind != "long" {
            show(&print, &path, ending, kind == "one");
        } else if ending == "pdf" {
            let data = std::fs::read(&path).unwrap_or_default();
            println!(
                "  pages in the PDF: {:?}",
                Pdf::new(data).map(|p| p.pages().len())
            );
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&own);
        Ok(())
    }

    fn long(
        print: &mut Print,
        what: &str,
        path: &str,
        begin: Instant,
    ) -> windows::core::Result<()> {
        let mut sent = 0;
        let mut drawing = Duration::ZERO;
        for n in 0..500 {
            if begin.elapsed() > LIMIT {
                println!("  stopped by the clock");
                break;
            }
            let data = if what == "scan" {
                made::scan_page(n)
            } else {
                made::text_page(n)
            };
            let pdf = Pdf::new(data).expect("a made-up page");
            let clock = Instant::now();
            let (list, size) = print.draw.page(&pdf.pages()[0])?;
            print.draw.last_bits = None;
            print.add(list, size)?;
            drawing += clock.elapsed();
            sent = n + 1;
            if sent % 50 == 0 || sent == 10 {
                let (private, peak) = memory();
                let size = std::fs::metadata(path).map_or(0, |m| m.len());
                println!(
                    "  after {sent}: {:.1} s (drawing and AddPage {:.1} s), private {private} MiB, peak {peak} MiB, file {:.1} MB",
                    begin.elapsed().as_secs_f64(),
                    drawing.as_secs_f64(),
                    size as f64 / 1e6
                );
            }
        }
        print.finish()?;
        println!(
            "  sent {sent} pages, closed at {:.1} s",
            begin.elapsed().as_secs_f64()
        );
        Ok(())
    }

    /// The same pages through the printing code of the night version.
    fn pictures(
        print: &mut Print,
        long: bool,
        what: &str,
        printer: &str,
        path: &str,
        begin: Instant,
    ) {
        use evb_desktop::engine::Error;
        let twenty = Pdf::new(PAGES.to_vec()).expect("the twenty pages");
        let sheets = if long { 500 } else { 20 };
        let mut total = 0;
        let mut sent = 0;
        let result = evb_desktop::night::print(
            printer,
            path,
            sheets,
            |number, dpi| {
                if begin.elapsed() > LIMIT {
                    return Err(Error::new("clock", "stopped by the clock"));
                }
                let made = long.then(|| {
                    Pdf::new(if what == "scan" {
                        made::scan_page(u64::from(number) - 1)
                    } else {
                        made::text_page(u64::from(number) - 1)
                    })
                    .expect("a made-up page")
                });
                let (pdf, index) = match &made {
                    Some(pdf) => (pdf, 0),
                    None => (&twenty, number as usize - 1),
                };
                let page = &pdf.pages()[index];
                let failed = |error: windows::core::Error| Error::new("picture", error);
                let (list, size) = print.draw.page(page).map_err(failed)?;
                print.draw.last_bits = None;
                let png = print.picture(&list, size, dpi).map_err(failed)?;
                let (width, height) = page.render_dimensions();
                Ok((png, (f64::from(width), f64::from(height))))
            },
            |number, dpi, bytes| {
                total += bytes;
                sent = number;
                if !long {
                    println!(
                        "  page {number} {}: {dpi} dpi, {:.1} MB sent",
                        NAMES[number as usize - 1],
                        bytes as f64 / 1e6
                    );
                } else if number % 50 == 0 || number == 10 {
                    let (private, peak) = memory();
                    println!(
                        "  after {number}: {:.1} s, {dpi} dpi, {:.1} MB sent, private {private} MiB, peak {peak} MiB",
                        begin.elapsed().as_secs_f64(),
                        total as f64 / 1e6
                    );
                }
            },
        );
        if let Err(error) = result {
            // A job stopped by the clock is thrown away by Windows; the numbers up to here count.
            println!("  ERROR {error:?}");
        }
        println!(
            "  sent {sent} pages, {:.1} MB in all, {:.1} s",
            total as f64 / 1e6,
            begin.elapsed().as_secs_f64()
        );
    }

    /// A queue writes after `Close`; waits until the file has stopped growing.
    fn settle(path: &str, queued: bool) {
        if !queued {
            return;
        }
        let begin = Instant::now();
        let (mut last, mut same) = (0, 0);
        while begin.elapsed() < Duration::from_secs(300) && same < 12 {
            std::thread::sleep(Duration::from_millis(500));
            let size = std::fs::metadata(path).map_or(0, |m| m.len());
            let waiting = folder_bytes(Path::new(r"C:\Windows\System32\spool\PRINTERS")) > 0;
            same = if size == last && size > 0 && !waiting {
                same + 1
            } else {
                0
            };
            last = size;
        }
        println!(
            "  waited {:.1} s for the queue",
            begin.elapsed().as_secs_f64()
        );
    }

    fn show(print: &Print, path: &str, ending: &str, alone: bool) {
        if ending == "pdf" {
            look::pdf(path);
            dump(path);
            return;
        }
        for part in look::joined(look::parts(path)) {
            let lower = part.name.to_lowercase();
            if lower.ends_with(".fpage") {
                let page = look::text(&part.data);
                println!(
                    "  {} {} bytes, packed {}: {}",
                    part.name,
                    part.data.len(),
                    part.packed,
                    look::markup(&page)
                );
                if alone {
                    for picture in look::pictures(&page) {
                        println!("    {picture}");
                    }
                    let start: String = page.chars().take(700).collect();
                    println!("    markup: {start}");
                }
            } else if let Ok((w, h, format, rows)) = print.read_picture(&part.data) {
                println!(
                    "  {} picture {w}x{h}, packed {}, format {format:?}",
                    part.name, part.packed
                );
                if let Some(bits) = print
                    .draw
                    .last_bits
                    .as_ref()
                    .filter(|b| b.width == w && b.height == h)
                {
                    let wrong = bits.data.iter().zip(&rows).filter(|(a, b)| a != b).count();
                    println!(
                        "    pixels that differ from the 1 bit scan: {wrong} of {}",
                        rows.len()
                    );
                }
            } else if !lower.ends_with(".rels") && !lower.ends_with(".xml") {
                println!(
                    "  {} {} bytes, packed {}",
                    part.name,
                    part.data.len(),
                    part.packed
                );
            }
        }
    }

    /// The produced file as text, so it can be looked at outside the runner.
    fn dump(path: &str) {
        const LETTERS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let data = std::fs::read(path).unwrap_or_default();
        if data.len() > 30_000_000 {
            println!("  too large to print into the log");
            return;
        }
        println!("BEGIN FILE");
        for row in data.chunks(6000) {
            let mut line = String::with_capacity(8000);
            for three in row.chunks(3) {
                let n = u32::from(three[0]) << 16
                    | u32::from(*three.get(1).unwrap_or(&0)) << 8
                    | u32::from(*three.get(2).unwrap_or(&0));
                for i in 0..4 {
                    line.push(if i > three.len() {
                        '='
                    } else {
                        LETTERS[(n >> (18 - 6 * i) & 63) as usize] as char
                    });
                }
            }
            println!("{line}");
        }
        println!("END FILE");
    }
}
