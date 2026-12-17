// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/blread.cpp, src/ccutil/scanutils.cpp,
// src/ccmain/pagesegmain.cpp
//   (C) Copyright 1991, Hewlett-Packard Ltd.
//   Copyright 2006 Google Inc.
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! UNLV zone files (`.uzn`): port of blread.cpp `read_unlv_file` with the subset of scanutils.cpp
//! `tfscanf` it uses (`"%d %d %d %d %*s"`), and the zone-file part of pagesegmain.cpp
//! `Tesseract::SegmentPage`.
//!
//! When the input name is set (`TessBaseAPI::SetInputName`, `ProcessPage`) and the page segmentation
//! mode does not find columns (`!PSM_COL_FIND_ENABLED`: every mode except 1-3), `SegmentPage` strips the
//! name after its last `.` (anywhere in the path), appends `.uzn` and, if that file opens, reads one
//! rectangular block per zone line (`x y width height type`, top-down image coordinates; the type
//! name is skipped and does not matter), writing `UZN file <name>.uzn loaded.`. If at least one block was
//! read, layout analysis runs as `PSM_SINGLE_BLOCK` on those blocks, in file order (no column/block
//! finding, no OSD); `tessedit_pageseg_mode` itself is unchanged, so recognition still behaves per the
//! requested mode (PSM 8/13 recognize the whole image for each word, PSM 7-10/13 keep only the best line).
//! A file that opens but yields no zone (empty, malformed first line) still writes the message and the
//! page is segmented normally.
//!
//! Zones outside the image: a zone reaching past the right or top image edge makes Tesseract abort
//! (`ASSERT_HOST(tright.x() <= width)` / `tright.y() <= height` in `block_edges`); it is reported as
//! [`Error::InvalidInput`] here. Pixels left of the image are read like Tesseract's `getDataBit` with a
//! negative index: the end of the previous raster line (Leptonica's 32-bit padded rows). Pixels below the
//! image or before its first row are outside Tesseract's buffer (undefined behaviour: sometimes white,
//! sometimes a crash); they read as white here.
use super::geom::{ICoord, TBox};
use crate::error::{Error, Result};

/// `UNLV_EXT`
pub const UNLV_EXT: &str = ".uzn";

/// A zone as `read_unlv_file` builds its `BLOCK`: the corners passed to `BLOCK(name, true, 0, 0, xmin,
/// ymin, xmax, ymax)` (Tesseract coordinates, truncated to `int16_t` like the C++ casts). The block's
/// bounding box is the normalized rectangle; its side lists keep the given order, so a zone with a
/// negative width scans as all white (`make_margins` blanks every pixel), one with a negative height
/// like its normalized rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zone {
    pub xmin: i16,
    pub ymin: i16,
    pub xmax: i16,
    pub ymax: i16,
}

impl Zone {
    /// From a zone line (`x y width height`, top-down) on an image of height `ysize`.
    pub fn from_unlv(x: i32, y: i32, width: i32, height: i32, ysize: i32) -> Zone {
        Zone {
            xmin: x as i16,
            ymin: ysize.wrapping_sub(y).wrapping_sub(height) as i16,
            xmax: x.wrapping_add(width) as i16,
            ymax: ysize.wrapping_sub(y) as i16,
        }
    }
    /// `PDBLK::bounding_box` (the `TBOX(ICOORD, ICOORD)` constructor normalizes the corners)
    pub fn bounding_box(&self) -> TBox {
        TBox::from_pts(
            ICoord::new(self.xmin as i32, self.ymin as i32),
            ICoord::new(self.xmax as i32, self.ymax as i32),
        )
    }
    /// `make_margins` blanks the whole line (left side right of the right side).
    pub fn all_margin(&self) -> bool {
        self.xmax < self.xmin
    }
    /// Whether `block_edges` can scan this zone on a `width` x `height` image like Tesseract does (see the
    /// module doc); otherwise the reason.
    pub fn check(&self, width: i32, height: i32) -> std::result::Result<(), String> {
        let b = self.bounding_box();
        if b.r > width {
            return Err(format!(
                "zone right edge {} is past the image width {width} (Tesseract: ASSERT_HOST(tright.x() <= width) fails)",
                b.r
            ));
        }
        if b.t > height {
            return Err(format!(
                "zone top {} is above the image height {height} (Tesseract: ASSERT_HOST(tright.y() <= height) fails)",
                b.t
            ));
        }
        Ok(())
    }
}

/// The name `SegmentPage` looks for the zone file under: `input_file` up to its last `.` (the whole name if
/// there is none; the `.` may be in a directory name). `read_unlv_file` appends [`UNLV_EXT`].
pub fn unlv_base_name(input_file: &str) -> &str {
    match input_file.rfind('.') {
        Some(i) => &input_file[..i],
        None => input_file,
    }
}

/// The zone file path for an input name (`<base>.uzn`, see [`unlv_base_name`]).
pub fn unlv_path(input_file: &str) -> String {
    format!("{}{UNLV_EXT}", unlv_base_name(input_file))
}

/// `read_unlv_file(name, ysize, blocks)` (`name` without the extension): `None` if the file does not open,
/// otherwise its path (for the `UZN file %s loaded.` message) and the zones read (possibly none). A path
/// that opens but cannot be read (a directory) reads as empty, like `fgetc` returning `EOF`.
pub fn read_unlv_file(name: &str, ysize: i32) -> Option<(String, Vec<Zone>)> {
    let path = format!("{name}{UNLV_EXT}");
    let mut f = std::fs::File::open(&path).ok()?;
    let mut data = Vec::new();
    if std::io::Read::read_to_end(&mut f, &mut data).is_err() {
        data.clear();
    }
    Some((path, parse_unlv(&data, ysize)))
}

/// The zones of a zone file's contents: `while (tfscanf(pdfp, "%d %d %d %d %*s", &x, &y, &width, &height) >= 4)`.
pub fn parse_unlv(data: &[u8], ysize: i32) -> Vec<Zone> {
    let mut s = Stream { data, pos: 0 };
    let mut out = Vec::new();
    while let Some([x, y, w, h]) = s.scan_zone() {
        out.push(Zone::from_unlv(x, y, w, h, ysize));
    }
    out
}

/// `EOF`
const EOF: i32 = -1;

/// `isascii(c) && isspace(c)` (C locale)
fn is_space(c: i32) -> bool {
    matches!(c, 0x09..=0x0d | 0x20)
}

/// A `FILE` read with `fgetc` / `ungetc` (one character of push-back, which is all `tfscanf` uses).
struct Stream<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Stream<'_> {
    fn fgetc(&mut self) -> i32 {
        match self.data.get(self.pos) {
            Some(&c) => {
                self.pos += 1;
                c as i32
            }
            None => EOF,
        }
    }
    /// `ungetc(c)` of the character just read (`ungetc(EOF)` does nothing)
    fn ungetc(&mut self, c: i32) {
        if c != EOF {
            self.pos -= 1;
        }
    }
    /// `SkipSpace`: the next non-space character (left unread), or `EOF`
    fn skip_space(&mut self) -> i32 {
        let mut p = self.fgetc();
        while is_space(p) {
            p = self.fgetc();
        }
        self.ungetc(p);
        p
    }
    /// `streamtoumax(s, 10)` stored through `unsigned int *` (`%d`, `RANK_INT`): leading spaces, one
    /// optional sign, decimal digits (none: 0); the value wraps like the C++ unsigned arithmetic.
    fn streamtoumax10(&mut self) -> i32 {
        let mut c = self.fgetc();
        while is_space(c) {
            c = self.fgetc();
        }
        let mut minus = false;
        if c == b'-' as i32 || c == b'+' as i32 {
            minus = c == b'-' as i32;
            c = self.fgetc();
        }
        let mut v: u64 = 0;
        while (b'0' as i32..=b'9' as i32).contains(&c) {
            v = v.wrapping_mul(10).wrapping_add((c - b'0' as i32) as u64);
            c = self.fgetc();
        }
        self.ungetc(c);
        let v = if minus { v.wrapping_neg() } else { v };
        v as u32 as i32
    }
    /// `tvfscanf(stream, "%d %d %d %d %*s", &x, &y, &width, &height)`: the four values if all four
    /// conversions succeed (the return value is then >= 4; the skipped `%*s` does not count).
    fn scan_zone(&mut self) -> Option<[i32; 4]> {
        let mut vals = [0i32; 4];
        // leading spaces; the spaces between the conversions in the format skip spaces too, and so does %d
        self.skip_space();
        for v in &mut vals {
            // %d: a character must be available (EOF, or a NUL byte, ends the scan)
            if self.skip_space() <= 0 {
                return None;
            }
            *v = self.streamtoumax10();
        }
        // " %*s": skip a run of non-space characters (an empty run ends the scan, the count stays 4)
        self.skip_space();
        loop {
            let q = self.fgetc();
            if is_space(q) || q <= 0 {
                self.ungetc(q);
                break;
            }
        }
        Some(vals)
    }
}

/// `SegmentPage`'s zone file lookup on a `height`-row thresholded image for `input_file` in `pageseg_mode`:
/// `None` if no zone file is read (column-finding mode, empty input name, file does not open), otherwise
/// the message Tesseract writes and the zones (possibly none).
pub fn segment_page_zones(
    input_file: Option<&str>,
    pageseg_mode: i32,
    height: i32,
) -> Option<(String, Vec<Zone>)> {
    let name = input_file
        .filter(|n| !n.is_empty() && !super::textord::psm::col_find_enabled(pageseg_mode))?;
    let (path, zones) = read_unlv_file(unlv_base_name(name), height)?;
    Some((format!("UZN file {path} loaded."), zones))
}

/// Checks every zone for an image of `width` x `height` (see [`Zone::check`]).
pub fn check_zones(zones: &[Zone], width: i32, height: i32) -> Result<()> {
    for z in zones {
        z.check(width, height)
            .map_err(|m| Error::InvalidInput(format!("UZN {m}")))?;
    }
    Ok(())
}
