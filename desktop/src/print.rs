//! Printing through the platform paths of D17 (M09). The engine prepares the
//! print copy with the job Electron runs (`printLayoutFile`, which adds only
//! missing annotation appearances), and one platform path takes it from there:
//! the Swift helper on macOS, the print portal or CUPS on Linux, and
//! engine-rasterized pages drawn into a GDI printer context on Windows.
//!
//! `--print FILE` shows the platform's print dialog. `--printer NAME` skips
//! it on Linux (a CUPS queue) and Windows (a printer name), and `--save-to PDF`
//! prints to a file on macOS (no dialog) and Windows (the output file of the
//! chosen printer, such as Microsoft Print to PDF).
use crate::engine::{self, Error, Scratch};
use serde_json::json;
use std::{ffi::OsString, path::PathBuf};

const USAGE: &str = "usage: evb-viewer-next --print FILE [--printer NAME] [--save-to PDF]";

struct Request {
    file: PathBuf,
    printer: Option<String>,
    save_to: Option<PathBuf>,
}

pub fn main(args: impl Iterator<Item = OsString>) -> i32 {
    let Some(request) = parse(args) else {
        eprintln!("{USAGE}");
        return 64;
    };
    match print(&request) {
        Ok(delivered) => {
            println!("{delivered}");
            0
        }
        Err(error) if error.code == "cancelled" => {
            eprintln!("evb-viewer-next: print cancelled");
            2
        }
        Err(error) => {
            eprintln!("evb-viewer-next: print failed: {error}");
            1
        }
    }
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Request> {
    let mut request = Request {
        file: args.next()?.into(),
        printer: None,
        save_to: None,
    };
    while let Some(flag) = args.next() {
        let value = args.next()?;
        match flag.to_str()? {
            "--printer" => request.printer = Some(value.into_string().ok()?),
            "--save-to" => request.save_to = Some(value.into()),
            _ => return None,
        }
    }
    Some(request)
}

fn print(request: &Request) -> Result<serde_json::Value, Error> {
    let scratch = Scratch::create()?;
    let job = json!({
        "kind": "pdf-operation",
        "options": { "operation": "printLayoutFile", "payload": "single auto" },
    });
    let prepared = engine::run(&[&request.file], &scratch, job)?;
    // Pages that need no appearance leave the source to print as it is.
    let path = prepared.output.unwrap_or_else(|| request.file.clone());
    let title = request
        .file
        .file_name()
        .map_or_else(|| "document.pdf".into(), |name| name.to_string_lossy());
    // The scratch, and with it the prepared copy, lives until the consumer
    // has taken the job.
    let delivered = platform::deliver(&path, &title, request, &scratch)?;
    Ok(json!({ "prepared": path != request.file, "delivered": delivered }))
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Request;
    use crate::engine::{Error, Scratch};
    use serde_json::{Value, json};
    use std::{env, path::Path, process::Command};

    /// The existing helper prints with PDFKit. With `--save-to` it writes the
    /// print job to that file instead of showing the panel.
    pub fn deliver(
        path: &Path,
        _title: &str,
        request: &Request,
        _scratch: &Scratch,
    ) -> Result<Value, Error> {
        if request.printer.is_some() {
            return Err(Error::new("usage", "--printer is not used on macOS"));
        }
        let mut helper = Command::new(env::current_exe()?.with_file_name("pdf-print-dialog"));
        if let Some(output) = &request.save_to {
            helper.arg("--save-to").arg(output);
        }
        let status = helper.arg(path).status()?;
        match status.code() {
            Some(0) => Ok(json!({ "route": "macos-helper", "saved": request.save_to })),
            Some(2) => Err(Error::new("cancelled", "the print panel was dismissed")),
            _ => Err(Error::new("helper", status)),
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::Request;
    use crate::engine::{Error, Scratch};
    use ashpd::desktop::{
        ResponseError,
        print::{PreparePrintOptions, PrintOptions, PrintProxy},
    };
    use serde_json::{Value, json};
    use std::{fs::File, path::Path, process::Command};

    /// The print portal shows the dialog and spools. Without a portal the
    /// job goes to the default CUPS queue. `--printer` names a CUPS queue
    /// and skips the dialog.
    pub fn deliver(
        path: &Path,
        title: &str,
        request: &Request,
        _scratch: &Scratch,
    ) -> Result<Value, Error> {
        if request.save_to.is_some() {
            return Err(Error::new("usage", "--save-to is not used on Linux"));
        }
        if let Some(queue) = &request.printer {
            return cups(path, title, Some(queue));
        }
        match futures_lite::future::block_on(portal(path, title)) {
            Ok(()) => Ok(json!({ "route": "portal" })),
            Err(ashpd::Error::Response(ResponseError::Cancelled)) => {
                Err(Error::new("cancelled", "the print dialog was dismissed"))
            }
            Err(ashpd::Error::PortalNotFound(_) | ashpd::Error::Zbus(_)) => {
                let mut delivered = cups(path, title, None)?;
                delivered["portal"] = "unavailable".into();
                Ok(delivered)
            }
            Err(error) => Err(Error::new("portal", error)),
        }
    }

    async fn portal(path: &Path, title: &str) -> ashpd::Result<()> {
        let proxy = PrintProxy::new().await?;
        let file = File::open(path)?;
        let prepared = proxy
            .prepare_print(
                None,
                title,
                Default::default(),
                Default::default(),
                PreparePrintOptions::default().set_modal(true),
            )
            .await?
            .response()?;
        proxy
            .print(
                None,
                title,
                &file,
                PrintOptions::default()
                    .set_token(prepared.token)
                    .set_modal(true),
            )
            .await?
            .response()
    }

    fn cups(path: &Path, title: &str, queue: Option<&str>) -> Result<Value, Error> {
        let mut lp = Command::new("lp");
        if let Some(queue) = queue {
            lp.args(["-d", queue]);
        }
        let output = lp.args(["-t", title, "--"]).arg(path).output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::new("cups", stderr.trim()));
        }
        // "request id is QUEUE-12 (1 file(s))"
        let job = stdout.split_whitespace().nth(3).unwrap_or_default();
        Ok(json!({ "route": "cups", "job": job }))
    }
}

#[cfg(windows)]
mod platform {
    use super::Request;
    use crate::engine::{self, Error, Scratch};
    use serde::Deserialize;
    use serde_json::{Value, json};
    use std::{
        ffi::OsStr,
        fs::File,
        io::{Read, Seek, SeekFrom},
        os::windows::ffi::OsStrExt,
        path::Path,
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DIB_RGB_COLORS, DeleteDC,
            GetDeviceCaps, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY, PHYSICALHEIGHT,
            PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, SRCCOPY, SetBrushOrgEx,
            SetStretchBltMode, StretchDIBits, VERTRES,
        },
        Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage},
        UI::Controls::Dialogs::{
            CommDlgExtendedError, PD_NOPAGENUMS, PD_NOSELECTION, PD_RETURNDC,
            PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGW, PrintDlgW,
        },
    };

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Raster {
        files: Vec<Part>,
        page_sizes: Vec<PageSize>,
    }

    #[derive(Deserialize)]
    struct Part {
        offset: u64,
        length: u64,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PageSize {
        width_pts: f64,
        height_pts: f64,
    }

    /// Asks the engine for the print raster (its print policy bounds the DPI,
    /// pages and pixels), then draws each page into the printer's context at
    /// its physical size, shrunk to the printable area when larger.
    pub fn deliver(
        path: &Path,
        title: &str,
        request: &Request,
        scratch: &Scratch,
    ) -> Result<Value, Error> {
        let job = json!({
            "kind": "image-export",
            "options": { "source": "pdf", "format": "png", "desktop": true, "print": true },
        });
        let outcome = engine::run(&[path], scratch, job)?;
        let stream = outcome
            .output
            .ok_or_else(|| Error::new("protocol", "the print raster has no output"))?;
        let raster: Raster = serde_json::from_value(outcome.report)
            .map_err(|error| Error::new("protocol", error))?;
        let mut file = File::open(&stream)?;
        let length = file.metadata()?.len();
        // The engine reply is a trust boundary (W2): parts tile the stream.
        let mut end = 0;
        for part in &raster.files {
            if part.offset != end || part.length == 0 {
                return Err(Error::new("protocol", "print raster parts do not tile"));
            }
            end += part.length;
        }
        if end != length || raster.files.len() != raster.page_sizes.len() {
            return Err(Error::new("protocol", "print raster report disagrees"));
        }

        let printer = Printer::open(request.printer.as_deref())?;
        let device = printer.device();
        let name = wide(title);
        let output = request.save_to.as_deref().map(|path| wide(path.as_os_str()));
        let info = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: name.as_ptr(),
            lpszOutput: output.as_ref().map_or(ptr::null(), |path| path.as_ptr()),
            lpszDatatype: ptr::null(),
            fwType: 0,
        };
        if unsafe { StartDocW(printer.0, &info) } <= 0 {
            return Err(Error::new("printer", std::io::Error::last_os_error()));
        }
        for (part, size) in raster.files.iter().zip(&raster.page_sizes) {
            let mut png = vec![0; part.length as usize];
            file.seek(SeekFrom::Start(part.offset))?;
            file.read_exact(&mut png)?;
            if let Err(error) = printer.page(&png, size) {
                unsafe { AbortDoc(printer.0) };
                return Err(error);
            }
        }
        if unsafe { EndDoc(printer.0) } <= 0 {
            return Err(Error::new("printer", std::io::Error::last_os_error()));
        }
        Ok(json!({ "route": "gdi", "pages": raster.files.len(), "device": device }))
    }

    struct Printer(HDC);

    impl Printer {
        fn open(name: Option<&str>) -> Result<Self, Error> {
            let dc = match name {
                Some(name) => unsafe {
                    CreateDCW(ptr::null(), wide(name).as_ptr(), ptr::null(), ptr::null())
                },
                None => dialog()?,
            };
            if dc.is_null() {
                return Err(Error::new("printer", "no such printer"));
            }
            Ok(Self(dc))
        }

        /// Paper, printable area and resolution, for the delivery record.
        fn device(&self) -> Value {
            let cap = |index| unsafe { GetDeviceCaps(self.0, index) };
            json!({
                "dpi": [cap(LOGPIXELSX), cap(LOGPIXELSY)],
                "paperPx": [cap(PHYSICALWIDTH), cap(PHYSICALHEIGHT)],
                "printablePx": [cap(HORZRES), cap(VERTRES)],
                "offsetPx": [cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY)],
            })
        }

        fn page(&self, png: &[u8], size: &PageSize) -> Result<(), Error> {
            let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
                .map_err(|error| Error::new("protocol", error))?
                .to_rgba8();
            let (width, height) = image.dimensions();
            let mut bgra = image.into_raw();
            for pixel in bgra.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            let cap = |index| f64::from(unsafe { GetDeviceCaps(self.0, index) });
            let (area_w, area_h) = (cap(HORZRES), cap(VERTRES));
            let natural_w = size.width_pts / 72.0 * cap(LOGPIXELSX);
            let natural_h = size.height_pts / 72.0 * cap(LOGPIXELSY);
            let scale = (area_w / natural_w).min(area_h / natural_h).min(1.0);
            let (w, h) = (natural_w * scale, natural_h * scale);
            let (x, y) = ((area_w - w) / 2.0, (area_h - h) / 2.0);
            let header = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative: rows run top-down, as the engine writes them.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            };
            let bitmap = BITMAPINFO {
                bmiHeader: header,
                ..Default::default()
            };
            unsafe {
                if StartPage(self.0) <= 0 {
                    return Err(Error::new("printer", std::io::Error::last_os_error()));
                }
                SetStretchBltMode(self.0, HALFTONE);
                SetBrushOrgEx(self.0, 0, 0, ptr::null_mut());
                let drawn = StretchDIBits(
                    self.0,
                    x.round() as i32,
                    y.round() as i32,
                    w.round() as i32,
                    h.round() as i32,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    bgra.as_ptr().cast(),
                    &bitmap,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                if drawn == 0 || EndPage(self.0) <= 0 {
                    return Err(Error::new("printer", std::io::Error::last_os_error()));
                }
            }
            Ok(())
        }
    }

    impl Drop for Printer {
        fn drop(&mut self) {
            unsafe { DeleteDC(self.0) };
        }
    }

    /// The system print dialog. It returns the chosen printer's context.
    fn dialog() -> Result<HDC, Error> {
        let mut dialog = PRINTDLGW {
            lStructSize: size_of::<PRINTDLGW>() as u32,
            Flags: PD_RETURNDC | PD_NOSELECTION | PD_NOPAGENUMS | PD_USEDEVMODECOPIESANDCOLLATE,
            ..unsafe { std::mem::zeroed() }
        };
        let accepted = unsafe { PrintDlgW(&mut dialog) } != 0;
        unsafe {
            GlobalFree(dialog.hDevMode);
            GlobalFree(dialog.hDevNames);
        }
        match (accepted, unsafe { CommDlgExtendedError() }) {
            (true, _) => Ok(dialog.hDC),
            (false, 0) => Err(Error::new("cancelled", "the print dialog was dismissed")),
            (false, code) => Err(Error::new("dialog", format!("error {code:#x}"))),
        }
    }

    fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain([0]).collect()
    }
}
