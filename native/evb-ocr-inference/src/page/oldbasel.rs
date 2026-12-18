// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/oldbasel.cpp
//   (C) Copyright 1993, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! oldbasel.cpp port (paths active with default parameters): `make_old_baselines`, `correlate_lines`,
//! `correlate_neighbours`, `find_textlines`, `get_blob_coords`, `make_first_baseline`,
//! `make_holed_baseline`, `partition_line`, `merge_oldbl_parts`, `get_ydiffs`, `choose_partition`,
//! `partition_coords`, `segment_spline`, `split_stepped_spline`, `insert_spline_point`, `find_lesser_parts`.
//! (`textord_really_old_xheight` / `textord_old_xheight` off: x-height via makerow.)
#![allow(dead_code)]

use super::blobbox::Heap;
use super::elist::EIt;
use super::geom::{DetLineFit, FCoord, ICoord, QSpline, Qlsq, Stats, TBox};
use super::makerow::{TEXTORD_SPLINE_MEDIANWIN, compute_block_xheight, compute_row_xheight};
use crate::act::ContractFma;

const TEXTORD_OLDBL_JUMPLIMIT: f64 = 0.15;
const OLDBL_HOLED_LOSSCOUNT: i32 = 10;
const OLDBL_DOT_ERROR_SIZE: f64 = 1.26;
const TURNLIMIT: i32 = 1;
const MINASCRISE: f32 = 2.0;
const MAXHEIGHT: i32 = 300;
const MAXOVERLAP: f64 = 0.1;
const MAXBADRUN: i32 = 2;
const MAXPARTS: usize = 6;
const SPLINESIZE: usize = 23;

/// `Textord::make_old_baselines`
pub fn make_old_baselines(h: &mut Heap, tb: u32, gradient: f32) {
    let rl = h.to_blocks[tb as usize].rows;
    let mut prev_baseline: Option<QSpline> = None;
    for row in h.rowl.ids(rl) {
        find_textlines(h, tb, row, 2, None);
        if h.rows[row as usize].xheight <= 0.0
            && let Some(pb) = prev_baseline.clone()
        {
            find_textlines(h, tb, row, 2, Some(&pb));
        }
        if h.rows[row as usize].xheight > 0.0 {
            prev_baseline = Some(h.rows[row as usize].baseline.clone());
        } else {
            prev_baseline = None;
        }
    }
    correlate_lines(h, tb, gradient);
    let xh = h.to_blocks[tb as usize].xheight;
    let blk = h.to_blocks[tb as usize].block;
    h.ocr.blocks[blk as usize].xheight = xh as i32;
}

/// `Textord::correlate_lines`
fn correlate_lines(h: &mut Heap, tb: u32, gradient: f32) {
    let rl = h.to_blocks[tb as usize].rows;
    let rows = h.rowl.ids(rl);
    if rows.is_empty() {
        let ls = h.to_blocks[tb as usize].line_size;
        h.to_blocks[tb as usize].xheight = ls;
        return;
    }
    correlate_neighbours(h, tb, &rows);
    compute_block_xheight(h, tb, gradient);
}

/// `QSPLINE::overlap`
fn spline_overlap(a: &QSpline, b: &QSpline, fraction: f64) -> bool {
    let segs = a.segments();
    let leftlimit = a.xcoords[1];
    let rightlimit = a.xcoords[segs - 1];
    let bs = b.segments();
    !(bs < 3
        || b.xcoords[1] as f64
            > ((rightlimit - leftlimit) as f64).fma_c(fraction, leftlimit as f64)
        || (b.xcoords[bs - 1] as f64)
            < ((rightlimit - leftlimit) as f64).fma_c(-fraction, rightlimit as f64))
}

/// `Textord::correlate_neighbours`
fn correlate_neighbours(h: &mut Heap, tb: u32, rows: &[u32]) {
    let rowcount = rows.len() as i32;
    for rowindex in 0..rowcount {
        let row = rows[rowindex as usize];
        if h.rows[row as usize].xheight < 0.0 {
            let mut otherrow = rowindex - 2;
            while otherrow >= 0
                && (h.rows[rows[otherrow as usize] as usize].xheight < 0.0
                    || !spline_overlap(
                        &h.rows[row as usize].baseline,
                        &h.rows[rows[otherrow as usize] as usize].baseline,
                        MAXOVERLAP,
                    ))
            {
                otherrow -= 1;
            }
            let upperrow = otherrow;
            otherrow = rowindex + 1;
            while otherrow < rowcount
                && (h.rows[rows[otherrow as usize] as usize].xheight < 0.0
                    || !spline_overlap(
                        &h.rows[row as usize].baseline,
                        &h.rows[rows[otherrow as usize] as usize].baseline,
                        MAXOVERLAP,
                    ))
            {
                otherrow += 1;
            }
            let lowerrow = otherrow;
            if upperrow >= 0 {
                let sp = h.rows[rows[upperrow as usize] as usize].baseline.clone();
                find_textlines(h, tb, row, 2, Some(&sp));
            }
            if h.rows[row as usize].xheight < 0.0 && lowerrow < rowcount {
                let sp = h.rows[rows[lowerrow as usize] as usize].baseline.clone();
                find_textlines(h, tb, row, 2, Some(&sp));
            }
            if h.rows[row as usize].xheight < 0.0 {
                if upperrow >= 0 {
                    let sp = h.rows[rows[upperrow as usize] as usize].baseline.clone();
                    find_textlines(h, tb, row, 1, Some(&sp));
                } else if lowerrow < rowcount {
                    let sp = h.rows[rows[lowerrow as usize] as usize].baseline.clone();
                    find_textlines(h, tb, row, 1, Some(&sp));
                }
            }
        }
    }
    for &row in rows {
        let r = &mut h.rows[row as usize];
        if r.xheight < 0.0 {
            r.xheight = -r.xheight;
        }
    }
}

/// `Textord::find_textlines`
pub fn find_textlines(h: &mut Heap, tb: u32, row: u32, degree: i32, spline: Option<&QSpline>) {
    let ls = h.to_blocks[tb as usize].line_size;
    let blobcount_total = h.bbl.length(h.rows[row as usize].blobs) as usize;
    let mut partids = vec![0i32; blobcount_total];
    let mut xcoords = vec![0i32; blobcount_total];
    let mut ycoords = vec![0i32; blobcount_total];
    let mut blobcoords = vec![TBox::NULL; blobcount_total];
    let mut ydiffs = vec![0f32; blobcount_total];
    let (lineheight, holed_line, blobcount) = get_blob_coords(h, row, ls as i32, &mut blobcoords);
    let mut jumplimit = (lineheight as f64 * TEXTORD_OLDBL_JUMPLIMIT) as f32;
    if jumplimit < MINASCRISE {
        jumplimit = MINASCRISE;
    }
    let line_m = h.rows[row as usize].m;
    if holed_line {
        let b = make_holed_baseline(&blobcoords[..blobcount], spline, line_m);
        h.rows[row as usize].baseline = b;
    } else {
        let mut bl = h.rows[row as usize].baseline.clone();
        make_first_baseline(
            &blobcoords[..blobcount],
            &mut xcoords,
            &mut ycoords,
            spline,
            &mut bl,
            jumplimit,
        );
        h.rows[row as usize].baseline = bl;
    }
    if blobcount > 1 {
        let mut partsizes = [0i32; MAXPARTS];
        let (bestpart, partcount) = partition_line(
            &blobcoords[..blobcount],
            &mut partids,
            &mut partsizes,
            &h.rows[row as usize].baseline,
            jumplimit,
            &mut ydiffs,
        );
        let pointcount = partition_coords(
            &blobcoords[..blobcount],
            &partids,
            bestpart,
            &mut xcoords,
            &mut ycoords,
        );
        let mut xstarts = [0i32; SPLINESIZE + 1];
        let mut segments = segment_spline(&xcoords, &ycoords, degree, pointcount, &mut xstarts);
        if !holed_line {
            loop {
                h.rows[row as usize].baseline =
                    QSpline::fit(&xstarts, segments, &xcoords, &ycoords, pointcount, degree);
                if !split_stepped_spline(
                    &h.rows[row as usize].baseline,
                    jumplimit / 2.0,
                    &xcoords,
                    &mut xstarts,
                    &mut segments,
                ) {
                    break;
                }
            }
        }
        find_lesser_parts(
            h,
            row,
            &blobcoords[..blobcount],
            &partids,
            &partsizes,
            partcount,
            bestpart,
        );
    } else {
        let r = &mut h.rows[row as usize];
        r.xheight = -1.0;
        r.descdrop = 0.0;
        r.ascrise = 0.0;
    }
    let bb = h.ocr.blocks[h.to_blocks[tb as usize].block as usize].bx;
    let m = h.rows[row as usize].m;
    h.rows[row as usize]
        .baseline
        .extrapolate(m as f64, bb.l, bb.r);
    compute_row_xheight(h, tb, row, m, ls as i32);
}

/// `get_blob_coords`: (line height estimate, holed_line, blob count)
fn get_blob_coords(
    h: &Heap,
    row: u32,
    lineheight: i32,
    blobcoords: &mut [TBox],
) -> (i32, bool, usize) {
    let bl = h.rows[row as usize].blobs;
    let mut it = EIt::new(&h.bbl, bl);
    let mut heightstat = Stats::new(0, MAXHEIGHT - 1);
    if it.empty(&h.bbl) {
        return (0, false, 0);
    }
    let (mut maxlosscount, mut losscount) = (0, 0);
    it.mark_cycle_pt();
    let mut bi = 0usize;
    loop {
        blobcoords[bi] = h.box_next_pre_chopped(&mut it);
        let bc = blobcoords[bi];
        if bc.height() as f64 > lineheight as f64 * 0.25 {
            heightstat.add(bc.height(), 1);
        }
        if bi == 0 || bc.height() as f64 > lineheight as f64 * 0.25 || it.cycled_list(&h.bbl) {
            bi += 1;
            losscount = 0;
        } else if (bc.height() as f64) < bc.width() as f64 * OLDBL_DOT_ERROR_SIZE
            && (bc.width() as f64) < bc.height() as f64 * OLDBL_DOT_ERROR_SIZE
        {
            bi += 1;
            losscount = 0;
        } else {
            losscount += 1;
            if losscount > maxlosscount {
                maxlosscount = losscount;
            }
        }
        if it.cycled_list(&h.bbl) {
            break;
        }
    }
    let holed = maxlosscount > OLDBL_HOLED_LOSSCOUNT;
    let lh = if heightstat.get_total() > 1 {
        heightstat.ile(0.25) as i32
    } else {
        blobcoords[0].height()
    };
    (lh, holed, bi)
}

/// `make_first_baseline` (`textord_oldbl_paradef`: if no spline is given the default is kept)
fn make_first_baseline(
    blobcoords: &[TBox],
    _xcoords: &mut [i32],
    _ycoords: &mut [i32],
    spline: Option<&QSpline>,
    baseline: &mut QSpline,
    _jumplimit: f32,
) {
    let blobcount = blobcoords.len();
    let leftedge = blobcoords[0].l;
    let rightedge = blobcoords[blobcount - 1].r;
    let trivial = match spline {
        None => true,
        Some(sp) => {
            let segs = sp.segments();
            segs < 3
                || sp.xcoords[1] as f64
                    > ((rightedge - leftedge) as f64).fma_c(MAXOVERLAP, leftedge as f64)
                || (sp.xcoords[segs - 1] as f64)
                    < ((rightedge - leftedge) as f64).fma_c(-MAXOVERLAP, rightedge as f64)
        }
    };
    if trivial {
        // textord_oldbl_paradef: use the default
        return;
    }
    let sp = spline.unwrap();
    *baseline = sp.clone();
    let shift = ICoord::new(
        0,
        (blobcoords[0].b as f64 - sp.y(blobcoords[0].r as f64)) as i16 as i32,
    );
    baseline.move_by(shift);
}

/// `make_holed_baseline`
fn make_holed_baseline(blobcoords: &[TBox], spline: Option<&QSpline>, gradient: f32) -> QSpline {
    let blobcount = blobcoords.len();
    let leftedge = blobcoords[0].l;
    let rightedge = blobcoords[blobcount - 1].r;
    let mut lms = DetLineFit::default();
    for b in blobcoords {
        lms.add(ICoord::new((b.l + b.r) / 2, b.b));
    }
    let (_, c) = lms.constrained_fit_m(gradient as f64);
    let mut baseline =
        QSpline::from_coeffs(&[leftedge, rightedge], &[(0.0, gradient as f64, c as f64)]);
    if let Some(sp) = spline {
        let segs = sp.segments();
        if segs >= 3
            && sp.xcoords[1] as f64
                <= ((rightedge - leftedge) as f64).fma_c(MAXOVERLAP, leftedge as f64)
            && sp.xcoords[segs - 1] as f64
                >= ((rightedge - leftedge) as f64).fma_c(-MAXOVERLAP, rightedge as f64)
        {
            baseline = sp.clone();
            let x = ((leftedge + rightedge) as f64 / 2.0) as f32;
            let shift = ICoord::new(
                0,
                (gradient.fma_c(x, c) as f64 - sp.y(x as f64)) as i16 as i32,
            );
            baseline.move_by(shift);
        }
    }
    baseline
}

/// `partition_line`: (largest part, number of parts)
fn partition_line(
    blobcoords: &[TBox],
    partids: &mut [i32],
    partsizes: &mut [i32; MAXPARTS],
    spline: &QSpline,
    jumplimit: f32,
    ydiffs: &mut [f32],
) -> (i32, usize) {
    let n = blobcoords.len();
    let mut partdiffs = [0f32; MAXPARTS];
    for p in partsizes.iter_mut() {
        *p = 0;
    }
    let startx = get_ydiffs(blobcoords, spline, ydiffs);
    let mut numparts = 1usize;
    let (mut drift, mut last_delta) = (0f32, 0f32);
    let mut bestpart = -1;
    for i in startx..n {
        bestpart = choose_partition(
            ydiffs[i],
            &mut partdiffs,
            bestpart,
            jumplimit,
            &mut drift,
            &mut last_delta,
            &mut numparts,
        );
        partids[i] = bestpart;
        partsizes[bestpart as usize] += 1;
    }
    bestpart = -1;
    drift = 0.0;
    last_delta = 0.0;
    partsizes[0] -= 1;
    for i in (0..=startx).rev() {
        bestpart = choose_partition(
            ydiffs[i],
            &mut partdiffs,
            bestpart,
            jumplimit,
            &mut drift,
            &mut last_delta,
            &mut numparts,
        );
        partids[i] = bestpart;
        partsizes[bestpart as usize] += 1;
    }
    let mut biggest = 0usize;
    for p in 1..numparts {
        if partsizes[p] >= partsizes[biggest] {
            biggest = p;
        }
    }
    merge_oldbl_parts(blobcoords, partids, partsizes, biggest as i32, jumplimit);
    (biggest as i32, numparts)
}

fn merge_oldbl_parts(
    coords: &[TBox],
    partids: &mut [i32],
    partsizes: &mut [i32; MAXPARTS],
    biggestpart: i32,
    jumplimit: f32,
) {
    let n = coords.len();
    let mut prevpart = biggestpart;
    let mut runlength = 0;
    let mut startx = 0usize;
    let pt = |b: &TBox| FCoord::new(((b.l + b.r) as f64 / 2.0) as f32, b.b as f32);
    for blobindex in 0..n {
        if partids[blobindex] != prevpart {
            if prevpart != biggestpart && runlength > MAXBADRUN {
                let mut st = Qlsq::default();
                for b in &coords[startx..blobindex] {
                    let c = pt(b);
                    st.add(c.x as f64, c.y as f64);
                }
                let (_, bb, cc) = st.fit(1);
                let (m, c) = (bb as f32, cc as f32);
                let (mut found_one, mut close_one) = (false, false);
                let mut tb = 1usize;
                while !found_one && (startx >= tb || blobindex + tb <= n) {
                    if startx >= tb && partids[startx - tb] == biggestpart {
                        found_one = true;
                        let co = pt(&coords[startx - tb]);
                        let diff = m.fma_c(co.x, c) - co.y;
                        if diff < jumplimit && -diff < jumplimit {
                            close_one = true;
                        }
                    }
                    if blobindex + tb <= n && partids[blobindex + tb - 1] == biggestpart {
                        found_one = true;
                        let co = pt(&coords[blobindex + tb - 1]);
                        let diff = m.fma_c(co.x, c) - co.y;
                        if diff < jumplimit && -diff < jumplimit {
                            close_one = true;
                        }
                    }
                    tb += 1;
                }
                if close_one {
                    partsizes[prevpart as usize] -= runlength;
                    for p in partids.iter_mut().take(blobindex).skip(startx) {
                        *p = biggestpart;
                    }
                }
            }
            prevpart = partids[blobindex];
            runlength = 1;
            startx = blobindex;
        } else {
            runlength += 1;
        }
    }
}

fn get_ydiffs(coords: &[TBox], spline: &QSpline, ydiffs: &mut [f32]) -> usize {
    let mut diffsum = 0f32;
    let mut bestindex = 0usize;
    let mut bestsum = i32::MAX as f32;
    let mut drift = 0f32;
    let mut lastx = coords[0].l;
    for (i, b) in coords.iter().enumerate() {
        let xcentre = (b.l + b.r) >> 1;
        drift = (drift as f64 + spline.step(lastx as f64, xcentre as f64)) as f32;
        lastx = xcentre;
        let mut diff = b.b as f32;
        diff = (diff as f64 - spline.y(xcentre as f64)) as f32;
        diff += drift;
        ydiffs[i] = diff;
        if i > 2 {
            diffsum -= ydiffs[i - 3].abs();
        }
        diffsum += diff.abs();
        if i >= 2 && diffsum < bestsum {
            bestsum = diffsum;
            bestindex = i - 1;
        }
    }
    bestindex
}

fn choose_partition(
    diff: f32,
    partdiffs: &mut [f32; MAXPARTS],
    lastpart: i32,
    jumplimit: f32,
    drift: &mut f32,
    lastdelta: &mut f32,
    partcount: &mut usize,
) -> i32 {
    let mut lastpart = lastpart;
    if lastpart < 0 {
        partdiffs[0] = diff;
        lastpart = 0;
        *drift = 0.0;
        *lastdelta = 0.0;
    }
    let mut delta = diff - partdiffs[lastpart as usize] - *drift;

    let bestpart = if delta.abs() > jumplimit / 2.0 {
        let mut bestdelta = diff - partdiffs[0] - *drift;
        let mut bp = 0usize;
        for (p, &pd) in partdiffs.iter().enumerate().take(*partcount).skip(1) {
            let d = diff - pd - *drift;
            if d.abs() < bestdelta.abs() {
                bestdelta = d;
                bp = p;
            }
        }
        delta = bestdelta;
        if bestdelta.abs() > jumplimit && *partcount < MAXPARTS {
            bp = *partcount;
            *partcount += 1;
            partdiffs[bp] = diff - *drift;
            delta = 0.0;
        }
        bp as i32
    } else {
        lastpart
    };
    if bestpart == lastpart
        && ((delta - *lastdelta).abs() < jumplimit / 2.0 || delta.abs() < jumplimit / 2.0)
    {
        *drift = (*drift).fma_c(3.0, delta) / 3.0;
    }
    *lastdelta = delta;
    bestpart
}

fn partition_coords(
    coords: &[TBox],
    partids: &[i32],
    bestpart: i32,
    xcoords: &mut [i32],
    ycoords: &mut [i32],
) -> usize {
    let mut pc = 0;
    for (b, &p) in coords.iter().zip(partids) {
        if p == bestpart {
            xcoords[pc] = (b.l + b.r) >> 1;
            ycoords[pc] = b.b;
            pc += 1;
        }
    }
    pc
}

pub fn segment_spline(
    xcoords: &[i32],
    ycoords: &[i32],
    degree: i32,
    pointcount: usize,
    xstarts: &mut [i32],
) -> usize {
    xstarts[0] = xcoords[0] - 1;
    let max_x = xcoords[pointcount - 1] + 1;
    let pointcount = if degree < 2 { 0 } else { pointcount };
    let mut turnpoints = [0usize; SPLINESIZE];
    let mut turncount = 0usize;
    if pointcount > 3 {
        let mut ptindex = 1usize;
        let (mut lastmax, mut lastmin) = (0usize, 0usize);
        while ptindex < pointcount - 1 && turncount < SPLINESIZE - 1 {
            if ycoords[ptindex - 1] > ycoords[ptindex] && ycoords[ptindex] <= ycoords[ptindex + 1] {
                if ycoords[ptindex] < ycoords[lastmax] - TURNLIMIT {
                    if turncount == 0 || turnpoints[turncount - 1] != lastmax {
                        turnpoints[turncount] = lastmax;
                        turncount += 1;
                    }
                    lastmin = ptindex;
                } else if ycoords[ptindex] < ycoords[lastmin] {
                    lastmin = ptindex;
                }
            }
            if ycoords[ptindex - 1] < ycoords[ptindex] && ycoords[ptindex] >= ycoords[ptindex + 1] {
                if ycoords[ptindex] > ycoords[lastmin] + TURNLIMIT {
                    if turncount == 0 || turnpoints[turncount - 1] != lastmin {
                        turnpoints[turncount] = lastmin;
                        turncount += 1;
                    }
                    lastmax = ptindex;
                } else if ycoords[ptindex] > ycoords[lastmax] {
                    lastmax = ptindex;
                }
            }
            ptindex += 1;
        }
        if ycoords[ptindex] < ycoords[lastmax] - TURNLIMIT
            && (turncount == 0 || turnpoints[turncount - 1] != lastmax)
        {
            if turncount < SPLINESIZE - 1 {
                turnpoints[turncount] = lastmax;
                turncount += 1;
            }
            if turncount < SPLINESIZE - 1 {
                turnpoints[turncount] = ptindex;
                turncount += 1;
            }
        } else if ycoords[ptindex] > ycoords[lastmin] + TURNLIMIT
            && (turncount == 0 || turnpoints[turncount - 1] != lastmin)
        {
            if turncount < SPLINESIZE - 1 {
                turnpoints[turncount] = lastmin;
                turncount += 1;
            }
            if turncount < SPLINESIZE - 1 {
                turnpoints[turncount] = ptindex;
                turncount += 1;
            }
        } else if turncount > 0
            && turnpoints[turncount - 1] == lastmin
            && turncount < SPLINESIZE - 1
        {
            turnpoints[turncount] = if ycoords[ptindex] > ycoords[lastmax] {
                ptindex
            } else {
                lastmax
            };
            turncount += 1;
        } else if turncount > 0
            && turnpoints[turncount - 1] == lastmax
            && turncount < SPLINESIZE - 1
        {
            turnpoints[turncount] = if ycoords[ptindex] < ycoords[lastmin] {
                ptindex
            } else {
                lastmin
            };
            turncount += 1;
        }
    }
    let mut segment = 1usize;
    while segment < turncount {
        let (a, b) = (turnpoints[segment - 1], turnpoints[segment]);
        let centre = (ycoords[a] + ycoords[b]) / 2;
        let mut ptindex = a + 1;
        if ycoords[a] < ycoords[b] {
            while ptindex < b && ycoords[ptindex + 1] <= centre {
                ptindex += 1;
            }
        } else {
            while ptindex < b && ycoords[ptindex + 1] >= centre {
                ptindex += 1;
            }
        }
        xstarts[segment] =
            (xcoords[ptindex - 1] + xcoords[ptindex] + xcoords[a] + xcoords[b] + 2) / 4;
        segment += 1;
    }
    xstarts[segment] = max_x;
    segment
}

pub fn split_stepped_spline(
    baseline: &QSpline,
    jumplimit: f32,
    xcoords: &[i32],
    xstarts: &mut [i32],
    segments: &mut usize,
) -> bool {
    let xc = |i: usize| xcoords.get(i).copied().unwrap_or(0);
    let mw = TEXTORD_SPLINE_MEDIANWIN as usize;
    let mut doneany = false;
    let mut startindex = 0usize;
    let mut segment = 1usize;
    while segment + 1 < *segments {
        let mut step = baseline.step(
            (xstarts[segment - 1] + xstarts[segment]) as f64 / 2.0,
            (xstarts[segment] + xstarts[segment + 1]) as f64 / 2.0,
        ) as f32;
        if step < 0.0 {
            step = -step;
        }
        if step > jumplimit {
            while xc(startindex) < xstarts[segment - 1] {
                startindex += 1;
            }
            let mut centreindex = startindex;
            while xc(centreindex) < xstarts[segment] {
                centreindex += 1;
            }
            let mut endindex = centreindex;
            while xc(endindex) < xstarts[segment + 1] {
                endindex += 1;
            }
            if *segments >= SPLINESIZE {
                // cannot be split again
            } else if endindex - startindex >= mw * 3 {
                while centreindex - startindex < mw * 3 / 2 {
                    centreindex += 1;
                }
                while endindex - centreindex < mw * 3 / 2 {
                    centreindex -= 1;
                }
                let mut leftindex = (startindex + startindex + centreindex) / 3;
                let mut rightindex = (centreindex + endindex + endindex) / 3;
                let leftcoord = ((xc(startindex) * 2 + xc(centreindex)) as f64 / 3.0) as f32;
                let rightcoord = ((xc(centreindex) + xc(endindex) * 2) as f64 / 3.0) as f32;
                while xc(leftindex) as f32 > leftcoord && leftindex - startindex > mw {
                    leftindex -= 1;
                }
                while (xc(leftindex) as f32) < leftcoord && centreindex - leftindex > mw / 2 {
                    leftindex += 1;
                }
                if xc(leftindex) as f32 - leftcoord
                    > leftcoord - xc(leftindex.wrapping_sub(1)) as f32
                {
                    leftindex -= 1;
                }
                while xc(rightindex) as f32 > rightcoord && rightindex - centreindex > mw / 2 {
                    rightindex -= 1;
                }
                while (xc(rightindex) as f32) < rightcoord && endindex - rightindex > mw {
                    rightindex += 1;
                }
                if xc(rightindex) as f32 - rightcoord
                    > rightcoord - xc(rightindex.wrapping_sub(1)) as f32
                {
                    rightindex -= 1;
                }
                let c1 = (xc(leftindex - 1) + xc(leftindex)) / 2;
                let c2 = (xc(rightindex - 1) + xc(rightindex)) / 2;
                // insert_spline_point
                let mut index = *segments;
                while index > segment {
                    xstarts[index + 1] = xstarts[index];
                    index -= 1;
                }
                *segments += 1;
                xstarts[segment] = c1;
                xstarts[segment + 1] = c2;
                doneany = true;
            }
        }
        segment += 1;
    }
    doneany
}

/// `find_lesser_parts`
fn find_lesser_parts(
    h: &mut Heap,
    row: u32,
    blobcoords: &[TBox],
    partids: &[i32],
    partsizes: &[i32; MAXPARTS],
    partcount: usize,
    bestpart: i32,
) {
    let mut partsteps = [0f32; MAXPARTS];
    let mut biggestrun = 0;
    let mut runlength = 0;
    for (bi, b) in blobcoords.iter().enumerate() {
        let xcentre = (b.l + b.r) >> 1;
        let part_id = partids[bi] as u8 as i32;
        if part_id != bestpart {
            runlength += 1;
            if runlength > biggestrun {
                biggestrun = runlength;
            }
            partsteps[part_id as usize] = (partsteps[part_id as usize] as f64
                + (b.b as f64 - h.rows[row as usize].baseline.y(xcentre as f64)))
                as f32;
        } else {
            runlength = 0;
        }
    }
    let r = &mut h.rows[row as usize];
    r.xheight = if biggestrun > MAXBADRUN { -1.0 } else { 1.0 };
    let (mut poscount, mut negcount) = (0, 0);
    let mut bestneg = 0.0f32;
    for p in 0..partcount {
        if p as i32 != bestpart {
            if partsizes[p] == 0 {
                partsteps[p] = 0.0;
            } else {
                partsteps[p] /= partsizes[p] as f32;
            }
            if partsteps[p] >= MINASCRISE && partsizes[p] > poscount {
                poscount = partsizes[p];
            }
            if partsteps[p] <= -MINASCRISE && partsizes[p] > negcount {
                bestneg = partsteps[p];
                negcount = partsizes[p];
            }
        }
    }
    r.descdrop = bestneg;
}
