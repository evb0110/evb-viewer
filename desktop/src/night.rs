//! The night version (#3582 at a3aebf76e8): `raster.rs` (but for one test) and the printing code are its own text,
//! only the page pictures come from this trial's Direct2D instead of the engine.
#[path = "raster.rs"]
#[allow(dead_code)]
mod raster;

use crate::engine::{Error, Outcome, Scratch};
use crate::jobs::Stop;
use serde_json::json;
use std::{cell::RefCell, ffi::OsStr, os::windows::ffi::OsStrExt, ptr};
use windows_sys::Win32::{
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DIB_RGB_COLORS, DeleteDC,
        GET_DEVICE_CAPS_INDEX, GetDeviceCaps, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY,
        PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, RGBQUAD, SRCCOPY,
        SetBrushOrgEx, SetStretchBltMode, StretchDIBits, VERTRES,
    },
    Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage},
};

/// Prints `sheets` pages into `output`. `picture` draws a page number at a resolution and answers
/// with a PNG and the page size in points. Notes for each page what went into the queue.
pub fn print(
    printer: &str,
    output: &str,
    sheets: u32,
    mut picture: impl FnMut(u32, u32) -> Result<(Vec<u8>, (f64, f64)), Error>,
    mut done: impl FnMut(u32, u32, usize),
) -> Result<(), Error> {
    let dc = unsafe {
        CreateDCW(
            ptr::null(),
            wide(printer).as_ptr(),
            ptr::null(),
            ptr::null(),
        )
    };
    if dc.is_null() {
        return Err(Error::new("printer", "no such printer"));
    }
    let printer = Printer(dc);
    let (name, output) = (wide("print trial"), wide(output));
    let info = DOCINFOW {
        cbSize: size_of::<DOCINFOW>() as i32,
        lpszDocName: name.as_ptr(),
        lpszOutput: output.as_ptr(),
        lpszDatatype: ptr::null(),
        fwType: 0,
    };
    if unsafe { StartDocW(printer.0, &info) } <= 0 {
        return Err(Error::new("printer", std::io::Error::last_os_error()));
    }
    let paper = printer.paper();
    println!(
        "  printer {:?} dpi, paper {:?}, printable {:?}, offset {:?}",
        paper.dpi, paper.size, paper.printable, paper.offset
    );
    let now = RefCell::new(0);
    raster::draw(
        sheets,
        raster::resolution(&paper),
        &Stop::default(),
        |scratch: &Scratch, job| {
            let options = &job["options"];
            let number = options["pageNumbers"][0].as_u64().unwrap_or(1) as u32;
            let dpi = options["printDpi"].as_u64().unwrap_or(300) as u32;
            now.replace(number);
            let (png, (width, height)) = picture(number, dpi)?;
            let path = scratch.path().join("output");
            std::fs::write(&path, &png)?;
            Ok(Outcome {
                output: Some(path),
                report: json!({
                    "files": [{"offset": 0, "length": png.len()}],
                    "pageSizes": [{"widthPts": width, "heightPts": height}],
                }),
            })
        },
        |png, size, dpi| {
            let taken = printer.page(png, size, dpi)?;
            if taken {
                let page = raster::bitmap(png, raster::place(size, &printer.paper()).turned)?;
                done(*now.borrow(), dpi, raster::Bitmap::queued(&page.areas()));
            }
            Ok(taken)
        },
    )
    .and_then(|()| printer.finish())
    .inspect_err(|_| unsafe {
        AbortDoc(printer.0);
    })
}

/// A `BITMAPINFO` with room for all greys.
#[repr(C)]
struct Greys {
    header: BITMAPINFOHEADER,
    colors: [RGBQUAD; 256],
}

struct Printer(HDC);

impl Printer {
    fn cap(&self, index: GET_DEVICE_CAPS_INDEX) -> i32 {
        unsafe { GetDeviceCaps(self.0, index as i32) }
    }

    fn paper(&self) -> raster::Paper {
        let cap = |index| f64::from(self.cap(index));
        raster::Paper {
            dpi: (cap(LOGPIXELSX), cap(LOGPIXELSY)),
            size: (cap(PHYSICALWIDTH), cap(PHYSICALHEIGHT)),
            printable: (cap(HORZRES), cap(VERTRES)),
            offset: (cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY)),
        }
    }

    fn finish(&self) -> Result<(), Error> {
        if unsafe { EndDoc(self.0) } <= 0 {
            return Err(Error::new("printer", std::io::Error::last_os_error()));
        }
        Ok(())
    }

    /// Prints one page, or answers `false` if it would fill the print queue at this resolution.
    fn page(&self, png: &[u8], size: &raster::PageSize, dpi: u32) -> Result<bool, Error> {
        let place = raster::place(size, &self.paper());
        let page = raster::bitmap(png, place.turned)?;
        let areas = page.areas();
        if dpi > raster::LEAST_DPI && raster::Bitmap::queued(&areas) > raster::QUEUE {
            return Ok(false);
        }
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biPlanes: 1,
            biCompression: BI_RGB,
            ..Default::default()
        };
        // The colours that the bytes of a grey strip stand for.
        let mut bitmap = Greys {
            header,
            colors: std::array::from_fn(|level| RGBQUAD {
                rgbBlue: level as u8,
                rgbGreen: level as u8,
                rgbRed: level as u8,
                rgbReserved: 0,
            }),
        };
        unsafe {
            if StartPage(self.0) <= 0 {
                return Err(Error::new("printer", std::io::Error::last_os_error()));
            }
            SetStretchBltMode(self.0, HALFTONE);
            SetBrushOrgEx(self.0, 0, 0, ptr::null_mut());
            for area in &areas {
                let (across_paper, down_paper) = page.on_paper(area, &place);
                if across_paper.is_empty() || down_paper.is_empty() {
                    continue;
                }
                let (across, count) = (area.columns.len() as i32, area.rows.len() as i32);
                let bytes = page.cut(area);
                bitmap.header.biBitCount = if area.grey { 8 } else { 24 };
                bitmap.header.biWidth = across;
                // Negative: rows run top-down, as the engine writes them.
                bitmap.header.biHeight = -count;
                let drawn = StretchDIBits(
                    self.0,
                    across_paper.start,
                    down_paper.start,
                    across_paper.end - across_paper.start,
                    down_paper.end - down_paper.start,
                    0,
                    0,
                    across,
                    count,
                    bytes.as_ptr().cast(),
                    ptr::from_ref(&bitmap).cast::<BITMAPINFO>(),
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                if drawn == 0 || drawn == -1 {
                    return Err(Error::new("printer", std::io::Error::last_os_error()));
                }
            }
            if EndPage(self.0) <= 0 {
                return Err(Error::new("printer", std::io::Error::last_os_error()));
            }
        }
        Ok(true)
    }
}

impl Drop for Printer {
    fn drop(&mut self) {
        unsafe { DeleteDC(self.0) };
    }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}
