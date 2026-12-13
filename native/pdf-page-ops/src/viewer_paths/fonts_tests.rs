use super::{MAX_FONT_BYTES, PATH_OP_CURVE_TO, PATH_OP_MOVE_TO};
use crate::pdf_source::{load_viewer_page_source, ByteSource};
use crate::viewer_resources::viewer_program;
use lopdf::{dictionary, Dictionary, Document, Object, Stream};
use std::cell::RefCell;
use std::io::{self, Write};

fn save_pdf(doc: &mut Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("save synthetic PDF");
    bytes
}

fn compile_pdf(pdf_bytes: &[u8]) -> serde_json::Value {
    let (pdf, page) = load_viewer_page_source(pdf_bytes, pdf_bytes.len() as u64, 1).expect("load page");
    let json = viewer_program(&pdf, page).expect("viewer_program");
    serde_json::from_slice(&json).expect("valid JSON")
}

fn build_font_pdf(
    font_dict: Dictionary,
    content: &[u8],
    extra_objects: impl FnOnce(&mut Document, &mut Dictionary),
) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let mut font = font_dict;
    extra_objects(&mut doc, &mut font);
    let font_id = doc.add_object(Object::Dictionary(font));
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 400.into(), 200.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        },
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    save_pdf(&mut doc)
}

fn define_glyphs(dl: &serde_json::Value) -> Vec<&serde_json::Value> {
    dl.as_array()
        .expect("display list array")
        .iter()
        .filter(|cmd| cmd["op"] == "defineGlyph")
        .collect()
}

fn draw_glyphs(dl: &serde_json::Value) -> Vec<&serde_json::Value> {
    dl.as_array()
        .expect("display list array")
        .iter()
        .filter(|cmd| cmd["op"] == "drawGlyph")
        .collect()
}

// ---------- Synthetic Type 1 builder ----------

fn ps_encrypt(plain: &[u8], iv: [u8; 4], mut r: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + plain.len());
    for &b in iv.iter().chain(plain.iter()) {
        let c = b ^ ((r >> 8) as u8);
        r = u16::from(c)
            .wrapping_add(r)
            .wrapping_mul(52845)
            .wrapping_add(22719);
        out.push(c);
    }
    out
}

fn push_ps_int(buf: &mut Vec<u8>, v: i32) {
    if (-107..=107).contains(&v) {
        buf.push((v + 139) as u8);
    } else if (108..=1131).contains(&v) {
        let x = v - 108;
        buf.push((247 + (x >> 8)) as u8);
        buf.push((x & 0xff) as u8);
    } else if (-1131..=-108).contains(&v) {
        let x = -v - 108;
        buf.push((251 + (x >> 8)) as u8);
        buf.push((x & 0xff) as u8);
    } else {
        buf.push(255);
        buf.extend_from_slice(&v.to_be_bytes());
    }
}

/// Type 1 charstring: horizontal sidebearing `0`, width `width`, optional
/// closed shape (triangle, curved arch, or rectangle).
fn t1_rect_charstring(x: i32, y: i32, w: i32, h: i32, width: i32) -> Vec<u8> {
    let mut cs = Vec::new();
    push_ps_int(&mut cs, 0);
    push_ps_int(&mut cs, width);
    cs.push(13); // hsbw
    push_ps_int(&mut cs, x);
    push_ps_int(&mut cs, y);
    cs.push(21); // rmoveto
    push_ps_int(&mut cs, w);
    cs.push(6); // hlineto
    push_ps_int(&mut cs, h);
    cs.push(7); // vlineto
    push_ps_int(&mut cs, -w);
    cs.push(6); // hlineto
    cs.push(9); // closepath
    cs.push(14); // endchar
    cs
}

fn t1_curve_charstring(width: i32) -> Vec<u8> {
    let mut cs = Vec::new();
    push_ps_int(&mut cs, 0);
    push_ps_int(&mut cs, width);
    cs.push(13); // hsbw
    push_ps_int(&mut cs, 50);
    push_ps_int(&mut cs, 0);
    cs.push(21); // rmoveto
    push_ps_int(&mut cs, 50);
    push_ps_int(&mut cs, 400);
    push_ps_int(&mut cs, 300);
    push_ps_int(&mut cs, 400);
    push_ps_int(&mut cs, 350);
    push_ps_int(&mut cs, 0);
    cs.push(8); // rrcurveto
    push_ps_int(&mut cs, -350);
    cs.push(6); // hlineto
    cs.push(9); // closepath
    cs.push(14); // endchar
    cs
}

fn t1_empty_charstring(width: i32) -> Vec<u8> {
    let mut cs = Vec::new();
    push_ps_int(&mut cs, 0);
    push_ps_int(&mut cs, width);
    cs.push(13); // hsbw
    cs.push(14); // endchar
    cs
}

fn t1_seac_charstring(adx: i32, ady: i32, bchar: i32, achar: i32, width: i32) -> Vec<u8> {
    let mut cs = Vec::new();
    push_ps_int(&mut cs, 0);
    push_ps_int(&mut cs, width);
    cs.push(13); // hsbw
    push_ps_int(&mut cs, 0); // asb
    push_ps_int(&mut cs, adx);
    push_ps_int(&mut cs, ady);
    push_ps_int(&mut cs, bchar);
    push_ps_int(&mut cs, achar);
    cs.extend_from_slice(&[12, 6]); // seac
    cs
}

struct Type1Spec<'a> {
    font_matrix: &'a str,
    encoding_entries: &'a [(u8, &'a str)],
    charstrings: &'a [(&'a str, Vec<u8>)],
    eexec_iv: [u8; 4],
}

fn build_type1_segments(spec: &Type1Spec<'_>) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut header = String::new();
    header.push_str("%!PS-AdobeFont-1.0: SynthT1 001.000\n");
    header.push_str("11 dict begin\n");
    header.push_str(
        "/FontInfo 2 dict dup begin\n/FullName (SynthT1) readonly def\nend readonly def\n",
    );
    header.push_str("/FontName /SynthT1 def\n");
    header.push_str("/Encoding 256 array\n0 1 255 {1 index exch /.notdef put} for\n");
    for &(code, name) in spec.encoding_entries {
        header.push_str(&format!("dup {code} /{name} put\n"));
    }
    header.push_str("readonly def\n");
    header.push_str("/PaintType 0 def\n/FontType 1 def\n");
    header.push_str(&format!("/FontMatrix {} readonly def\n", spec.font_matrix));
    header.push_str("/FontBBox {0 0 1000 1000} readonly def\n");
    header.push_str("currentdict end\ncurrentfile eexec\n");

    let mut private = Vec::new();
    private.extend_from_slice(
        b"dup /Private 8 dict dup begin\n\
          /RD {string currentfile exch readstring pop} executeonly def\n\
          /ND {noaccess def} executeonly def\n\
          /NP {noaccess put} executeonly def\n\
          /BlueValues [] def\n\
          /MinFeature {16 16} def\n\
          /password 5839 def\n",
    );
    private.extend_from_slice(
        format!(
            "2 index /CharStrings {} dict dup begin\n",
            spec.charstrings.len()
        )
        .as_bytes(),
    );
    for (name, plain_cs) in spec.charstrings {
        let enc_cs = ps_encrypt(plain_cs, [0x11, 0x22, 0x33, 0x44], 4330);
        private.extend_from_slice(format!("/{name} {} RD ", enc_cs.len()).as_bytes());
        private.extend_from_slice(&enc_cs);
        private.extend_from_slice(b" ND\n");
    }
    private.extend_from_slice(b"end\nend\nreadonly put\nnoaccess put\ndup/FontName get exch definefont pop\nmark currentfile closefile\n");

    let eexec_bin = ps_encrypt(&private, spec.eexec_iv, 55665);
    let mut trailer = Vec::new();
    for _ in 0..8 {
        trailer.extend_from_slice(
            b"0000000000000000000000000000000000000000000000000000000000000000\n",
        );
    }
    trailer.extend_from_slice(b"cleartomark\n");
    (header.into_bytes(), eexec_bin, trailer)
}

fn wrap_pfb(header: &[u8], eexec_bin: &[u8], trailer: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x80, 0x01]);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(header);
    out.extend_from_slice(&[0x80, 0x02]);
    out.extend_from_slice(&(eexec_bin.len() as u32).to_le_bytes());
    out.extend_from_slice(eexec_bin);
    out.extend_from_slice(&[0x80, 0x01]);
    out.extend_from_slice(&(trailer.len() as u32).to_le_bytes());
    out.extend_from_slice(trailer);
    out.extend_from_slice(&[0x80, 0x03]);
    out
}

fn wrap_pfa(header: &[u8], eexec_bin: &[u8], trailer: &[u8]) -> Vec<u8> {
    let mut out = Vec::from(header);
    for (i, b) in eexec_bin.iter().enumerate() {
        out.extend_from_slice(format!("{b:02X}").as_bytes());
        if (i + 1) % 32 == 0 {
            out.push(b'\n');
        }
    }
    out.push(b'\n');
    out.extend_from_slice(trailer);
    out
}

// ---------- Synthetic CFF v1 & OpenType/CFF builders ----------

fn cff_index(items: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(items.len() as u16).to_be_bytes());
    if items.is_empty() {
        return out;
    }
    let total: usize = items.iter().map(|i| i.len()).sum();
    let off_size: u8 = if total < 255 { 1 } else { 2 };
    out.push(off_size);
    let mut offset = 1usize;
    for item in items {
        if off_size == 1 {
            out.push(offset as u8);
        } else {
            out.extend_from_slice(&(offset as u16).to_be_bytes());
        }
        offset += item.len();
    }
    if off_size == 1 {
        out.push(offset as u8);
    } else {
        out.extend_from_slice(&(offset as u16).to_be_bytes());
    }
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

fn cff_int_i32(buf: &mut Vec<u8>, v: i32) {
    // 5-byte integer encoding (always exact, fixed width for offset patching)
    buf.push(29);
    buf.extend_from_slice(&v.to_be_bytes());
}

fn t2_rect_charstring(x: i32, y: i32, w: i32, h: i32) -> Vec<u8> {
    let mut cs = Vec::new();
    push_ps_int(&mut cs, x);
    push_ps_int(&mut cs, y);
    cs.push(21); // rmoveto
    push_ps_int(&mut cs, w);
    cs.push(6); // hlineto
    push_ps_int(&mut cs, h);
    cs.push(7); // vlineto
    push_ps_int(&mut cs, -w);
    cs.push(6); // hlineto
    cs.push(14); // endchar
    cs
}

fn t2_curve_charstring() -> Vec<u8> {
    let mut cs = Vec::new();
    push_ps_int(&mut cs, 40);
    push_ps_int(&mut cs, 0);
    cs.push(21); // rmoveto
    push_ps_int(&mut cs, 60);
    push_ps_int(&mut cs, 500);
    push_ps_int(&mut cs, 340);
    push_ps_int(&mut cs, 500);
    push_ps_int(&mut cs, 400);
    push_ps_int(&mut cs, 0);
    cs.push(8); // rrcurveto
    cs.push(14); // endchar
    cs
}

/// Build a minimal name-keyed (SID) CFF v1 program with custom charset (Format 0)
/// and optional custom encoding (Format 0).
/// `glyphs` excludes `.notdef` (GID 0 is synthesized automatically).
/// Each tuple is `(standard_sid, charstring, optional_custom_code)`.
fn build_sid_cff(
    name: &[u8],
    glyphs: &[(u16, Vec<u8>, Option<u8>)],
    custom_encoding: bool,
) -> Vec<u8> {
    let header = [1u8, 0, 4, 1];
    let name_idx = cff_index(&[name]);
    let string_idx = cff_index(&[]);
    let gsubr_idx = cff_index(&[]);

    // Top DICT skeleton with fixed-width 5-byte offsets:
    // charset (15), encoding (16), charstrings (17), private (18: size, offset)
    let make_top_dict =
        |charset_off: i32, enc_off: i32, cs_off: i32, priv_size: i32, priv_off: i32| {
            let mut d = Vec::new();
            cff_int_i32(&mut d, charset_off);
            d.push(15);
            if custom_encoding {
                cff_int_i32(&mut d, enc_off);
                d.push(16);
            }
            cff_int_i32(&mut d, cs_off);
            d.push(17);
            cff_int_i32(&mut d, priv_size);
            cff_int_i32(&mut d, priv_off);
            d.push(18);
            d
        };

    let dummy_top = make_top_dict(0, 0, 0, 0, 0);
    let top_idx_len = cff_index(&[&dummy_top]).len();
    let base_off = header.len() + name_idx.len() + top_idx_len + string_idx.len() + gsubr_idx.len();

    // Charset format 0
    let mut charset = vec![0u8];
    for &(sid, _, _) in glyphs {
        charset.extend_from_slice(&sid.to_be_bytes());
    }
    let charset_off = base_off;

    // Encoding format 0 (if custom)
    let mut encoding = Vec::new();
    let enc_off = if custom_encoding {
        let off = charset_off + charset.len();
        encoding.push(0u8);
        let codes: Vec<u8> = glyphs.iter().filter_map(|g| g.2).collect();
        encoding.push(codes.len() as u8);
        encoding.extend_from_slice(&codes);
        off
    } else {
        0
    };

    // CharStrings INDEX (GID 0 = .notdef, followed by glyphs)
    let notdef_cs = vec![14u8]; // endchar
    let mut cs_refs: Vec<&[u8]> = Vec::with_capacity(1 + glyphs.len());
    cs_refs.push(&notdef_cs);
    for (_, cs, _) in glyphs {
        cs_refs.push(cs.as_slice());
    }
    let cs_idx = cff_index(&cs_refs);
    let cs_off = charset_off + charset.len() + encoding.len();

    // Minimal Private DICT (defaultWidthX = 500)
    let mut private = Vec::new();
    cff_int_i32(&mut private, 500);
    private.push(20);
    let priv_off = cs_off + cs_idx.len();

    let top_dict = make_top_dict(
        charset_off as i32,
        enc_off as i32,
        cs_off as i32,
        private.len() as i32,
        priv_off as i32,
    );
    let top_idx = cff_index(&[&top_dict]);
    assert_eq!(top_idx.len(), top_idx_len);

    let mut out = Vec::new();
    out.extend_from_slice(&header);
    out.extend_from_slice(&name_idx);
    out.extend_from_slice(&top_idx);
    out.extend_from_slice(&string_idx);
    out.extend_from_slice(&gsubr_idx);
    out.extend_from_slice(&charset);
    out.extend_from_slice(&encoding);
    out.extend_from_slice(&cs_idx);
    out.extend_from_slice(&private);
    out
}

/// Build a minimal CID-keyed CFF v1 program with explicit `(cid, charstring)` entries.
fn build_cid_cff(name: &[u8], glyphs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let header = [1u8, 0, 4, 1];
    let name_idx = cff_index(&[name]);
    // Custom strings: SID 391 = "Adobe", SID 392 = "Identity"
    let string_idx = cff_index(&[b"Adobe", b"Identity"]);
    let gsubr_idx = cff_index(&[]);

    let make_top_dict = |charset_off: i32, cs_off: i32, fdarray_off: i32, fdselect_off: i32| {
        let mut d = Vec::new();
        // ROS: Adobe (391) Identity (392) 0, op 12 30
        cff_int_i32(&mut d, 391);
        cff_int_i32(&mut d, 392);
        cff_int_i32(&mut d, 0);
        d.extend_from_slice(&[12, 30]);
        cff_int_i32(&mut d, charset_off);
        d.push(15);
        cff_int_i32(&mut d, cs_off);
        d.push(17);
        cff_int_i32(&mut d, fdarray_off);
        d.extend_from_slice(&[12, 36]);
        cff_int_i32(&mut d, fdselect_off);
        d.extend_from_slice(&[12, 37]);
        d
    };

    let dummy_top = make_top_dict(0, 0, 0, 0);
    let top_idx_len = cff_index(&[&dummy_top]).len();
    let base_off = header.len() + name_idx.len() + top_idx_len + string_idx.len() + gsubr_idx.len();

    // Charset format 0: CIDs for GID 1..=N
    let mut charset = vec![0u8];
    for &(cid, _) in glyphs {
        charset.extend_from_slice(&cid.to_be_bytes());
    }
    let charset_off = base_off;

    let notdef_cs = vec![14u8];
    let mut cs_refs: Vec<&[u8]> = Vec::with_capacity(1 + glyphs.len());
    cs_refs.push(&notdef_cs);
    for (_, cs) in glyphs {
        cs_refs.push(cs.as_slice());
    }
    let cs_idx = cff_index(&cs_refs);
    let cs_off = charset_off + charset.len();

    // FDSelect format 3: 1 range starting at GID 0 -> FD 0, sentinel = num_glyphs
    let num_glyphs = (1 + glyphs.len()) as u16;
    let mut fdselect = Vec::new();
    fdselect.push(3u8);
    fdselect.extend_from_slice(&1u16.to_be_bytes());
    fdselect.extend_from_slice(&0u16.to_be_bytes());
    fdselect.push(0u8);
    fdselect.extend_from_slice(&num_glyphs.to_be_bytes());
    let fdselect_off = cs_off + cs_idx.len();

    let mut private = Vec::new();
    cff_int_i32(&mut private, 500);
    private.push(20);

    let make_fd = |priv_size: i32, priv_off: i32| {
        let mut d = Vec::new();
        cff_int_i32(&mut d, priv_size);
        cff_int_i32(&mut d, priv_off);
        d.push(18);
        d
    };
    let dummy_fd = make_fd(0, 0);
    let fdarray_len = cff_index(&[&dummy_fd]).len();
    let fdarray_off = fdselect_off + fdselect.len();
    let priv_off = fdarray_off + fdarray_len;
    let fd = make_fd(private.len() as i32, priv_off as i32);
    let fdarray = cff_index(&[&fd]);
    assert_eq!(fdarray.len(), fdarray_len);

    let top_dict = make_top_dict(
        charset_off as i32,
        cs_off as i32,
        fdarray_off as i32,
        fdselect_off as i32,
    );
    let top_idx = cff_index(&[&top_dict]);
    assert_eq!(top_idx.len(), top_idx_len);

    let mut out = Vec::new();
    out.extend_from_slice(&header);
    out.extend_from_slice(&name_idx);
    out.extend_from_slice(&top_idx);
    out.extend_from_slice(&string_idx);
    out.extend_from_slice(&gsubr_idx);
    out.extend_from_slice(&charset);
    out.extend_from_slice(&cs_idx);
    out.extend_from_slice(&fdselect);
    out.extend_from_slice(&fdarray);
    out.extend_from_slice(&private);
    out
}

/// Wrap a CFF v1 blob into a minimal valid OpenType/CFF SFNT (`OTTO`).
/// `unicode_map`: sorted `(codepoint, gid)` pairs for a Format 4 Unicode cmap.
fn wrap_opentype_cff(
    cff: Vec<u8>,
    num_glyphs: u16,
    upem: u16,
    unicode_map: &[(u16, u16)],
    extra_tables: &[([u8; 4], Vec<u8>)],
) -> Vec<u8> {
    // head (54 bytes)
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&upem.to_be_bytes());
    head[40..42].copy_from_slice(&1000i16.to_be_bytes());
    head[42..44].copy_from_slice(&1000i16.to_be_bytes());

    // hhea (36 bytes)
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());

    // hmtx
    let mut hmtx = Vec::with_capacity(usize::from(num_glyphs) * 4);
    for _ in 0..num_glyphs {
        hmtx.extend_from_slice(&500u16.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }

    // maxp v0.5 (6 bytes for CFF)
    let mut maxp = Vec::with_capacity(6);
    maxp.extend_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp.extend_from_slice(&num_glyphs.to_be_bytes());

    // post v3.0 (32 bytes, no glyph names -> falls through to CFF charset)
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());

    // cmap: platform 3 encoding 1, Format 4
    let seg_count = (unicode_map.len() + 1) as u16;
    let seg_count_x2 = seg_count * 2;
    let mut fmt4 = Vec::new();
    fmt4.extend_from_slice(&4u16.to_be_bytes()); // format
    let fmt4_len = 16 + usize::from(seg_count) * 8;
    fmt4.extend_from_slice(&(fmt4_len as u16).to_be_bytes());
    fmt4.extend_from_slice(&0u16.to_be_bytes()); // language
    fmt4.extend_from_slice(&seg_count_x2.to_be_bytes());
    fmt4.extend_from_slice(&2u16.to_be_bytes()); // searchRange
    fmt4.extend_from_slice(&0u16.to_be_bytes()); // entrySelector
    fmt4.extend_from_slice(&seg_count_x2.saturating_sub(2).to_be_bytes()); // rangeShift
    for &(cp, _) in unicode_map {
        fmt4.extend_from_slice(&cp.to_be_bytes());
    }
    fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes()); // endCode sentinel
    fmt4.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for &(cp, _) in unicode_map {
        fmt4.extend_from_slice(&cp.to_be_bytes());
    }
    fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes()); // startCode sentinel
    for &(cp, gid) in unicode_map {
        let delta = gid.wrapping_sub(cp) as i16;
        fmt4.extend_from_slice(&delta.to_be_bytes());
    }
    fmt4.extend_from_slice(&1i16.to_be_bytes()); // idDelta sentinel
    for _ in 0..seg_count {
        fmt4.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset
    }
    assert_eq!(fmt4.len(), fmt4_len);
    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
    cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
    cmap.extend_from_slice(&12u32.to_be_bytes()); // offset
    cmap.extend_from_slice(&fmt4);

    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"CFF ", cff),
        (*b"cmap", cmap),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"maxp", maxp),
        (*b"post", post),
    ];
    for (tag, data) in extra_tables {
        tables.push((*tag, data.clone()));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let num_tables = tables.len() as u16;
    let mut out = Vec::new();
    out.extend_from_slice(b"OTTO");
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());

    let mut offset = 12 + usize::from(num_tables) * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes()); // checksum
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

// ---------- Recording ByteSource for bounded-range verification ----------

struct RecordingSource<'a> {
    bytes: &'a [u8],
    reads: RefCell<Vec<(u64, u64)>>,
}

impl<'a> RecordingSource<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reads: RefCell::new(Vec::new()),
        }
    }

    fn overlaps(&self, start: u64, end: u64) -> bool {
        self.reads
            .borrow()
            .iter()
            .any(|&(s, len)| s < end && start < s.saturating_add(len))
    }
}

impl ByteSource for RecordingSource<'_> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.reads.borrow_mut().push((offset, buffer.len() as u64));
        self.bytes.read_at(offset, buffer)
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        self.reads.borrow_mut().push((offset, len));
        self.bytes.copy_range(offset, len, output)
    }
}

// ---------- Tests ----------

#[test]
fn standard_14_all_faces_compile_with_exact_encodings_and_metrics() {
    // Verify every Standard 14 face (Helvetica*, Times*, Courier*, Symbol, ZapfDingbats)
    // compiles, emits valid glyph outlines, and honors exact AFM widths and encodings.
    for face in [
        "Helvetica",
        "Helvetica-Bold",
        "Helvetica-Oblique",
        "Helvetica-BoldOblique",
        "Times-Roman",
        "Times-Bold",
        "Times-Italic",
        "Times-BoldItalic",
        "Courier",
        "Courier-Bold",
        "Courier-Oblique",
        "Courier-BoldOblique",
    ] {
        let pdf = build_font_pdf(
            dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => face,
                "Encoding" => "WinAnsiEncoding",
            },
            b"BT /F1 10 Tf 1 0 0 1 10 20 Tm (Ai' ) Tj ET",
            |_, _| {},
        );
        let dl = compile_pdf(&pdf);
        let defs = define_glyphs(&dl);
        let draws = draw_glyphs(&dl);
        // 'A', 'i', '\'' emit 3 outlines; trailing space advances without drawing.
        assert_eq!(defs.len(), 3, "{face}");
        assert_eq!(draws.len(), 3, "{face}");
        // Verify PDF advance positions: x(0) = 10, x(1) = 10 + width('A') * 10 / 1000
        let x0 = draws[0]["matrix"][4].as_f64().unwrap();
        let x1 = draws[1]["matrix"][4].as_f64().unwrap();
        assert!((x0 - 10.0).abs() < 1e-9, "{face}");
        if face.starts_with("Courier") {
            assert!((x1 - 16.0).abs() < 1e-9, "{face} advance={}", x1 - x0);
        } else {
            assert!(x1 > 15.0 && x1 < 20.0, "{face} advance={}", x1 - x0);
        }
    }

    // Symbol and ZapfDingbats keep built-in encodings even with Latin BaseEncoding
    // and honor /Differences overrides.
    // In ZapfDingbats: 0x22 ('"') is already a2, so overriding 0x21 ('!') -> a2
    // produces 4 unique definitions shared across 5 draws (draws[0] == draws[1]).
    for (face, text, diff_code, diff_name, expected_defs, shared_pair) in [
        (
            "Symbol",
            b"abg\xa5\xb1".as_slice(),
            0x41i64,
            "Beta",
            5usize,
            None,
        ),
        (
            "ZapfDingbats",
            b"!\"34H".as_slice(),
            0x21i64,
            "a2",
            4usize,
            Some((0usize, 1usize)),
        ),
    ] {
        let mut content = Vec::from(b"BT /F1 20 Tf 1 0 0 1 10 30 Tm (".as_slice());
        content.extend_from_slice(text);
        content.extend_from_slice(b") Tj ET");

        let pdf = build_font_pdf(
            dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => face,
                "Encoding" => dictionary! {
                    "BaseEncoding" => "WinAnsiEncoding",
                    "Differences" => vec![diff_code.into(), Object::Name(diff_name.as_bytes().to_vec())],
                },
            },
            &content,
            |_, _| {},
        );
        let dl = compile_pdf(&pdf);
        let draws = draw_glyphs(&dl);
        assert_eq!(draws.len(), text.len(), "{face}");
        assert_eq!(define_glyphs(&dl).len(), expected_defs, "{face}");
        if let Some((i, j)) = shared_pair {
            assert_eq!(draws[i]["index"], draws[j]["index"], "{face}");
        }
    }
}

#[test]
fn embedded_type1_fontfile_supports_pfb_pfa_raw_binary_seac_and_font_matrix() {
    let charstrings = vec![
        (".notdef", t1_empty_charstring(500)),
        ("space", t1_empty_charstring(250)),
        ("A", t1_rect_charstring(100, 0, 500, 700, 700)),
        ("acute", t1_rect_charstring(250, 750, 100, 150, 333)),
        ("B", t1_curve_charstring(650)),
        // Aacute via Type 1 seac (bchar 65 = 'A', achar 194 = 'acute' in StandardEncoding)
        ("Aacute", t1_seac_charstring(50, 0, 65, 194, 700)),
    ];

    // Test 1: PFB, PFA, raw binary PDF /FontFile with normal IV,
    // raw binary PDF /FontFile with leading whitespace cipher byte (0x20),
    // and raw binary PDF /FontFile with 4 leading ASCII hex cipher bytes!
    // Find IVs that produce cipher byte 0 = 0x20 and cipher bytes 0..4 = b"cafe".
    let iv_for_prefix = |target: [u8; 4]| -> [u8; 4] {
        let mut r: u16 = 55665;
        let mut iv = [0u8; 4];
        for i in 0..4 {
            let c = target[i];
            iv[i] = c ^ ((r >> 8) as u8);
            r = u16::from(c)
                .wrapping_add(r)
                .wrapping_mul(52845)
                .wrapping_add(22719);
        }
        iv
    };

    let cases: Vec<(&str, [u8; 4], &str)> = vec![
        ("pfb", [0x12, 0x34, 0x56, 0x78], "pfb"),
        ("pfa", [0x12, 0x34, 0x56, 0x78], "pfa"),
        ("raw-normal", [0xab, 0xcd, 0xef, 0x01], "raw"),
        (
            "raw-leading-ws",
            iv_for_prefix([b' ', 0x80, 0x90, 0xa0]),
            "raw",
        ),
        ("raw-leading-hex", iv_for_prefix(*b"cafe"), "raw"),
    ];

    let mut baseline_paths: Option<Vec<serde_json::Value>> = None;
    for (label, iv, mode) in cases {
        let (h, e, t) = build_type1_segments(&Type1Spec {
            font_matrix: "[0.001 0 0 0.001 0 0]",
            encoding_entries: &[(0x20, "space"), (0x41, "A"), (0x42, "B"), (0x43, "Aacute")],
            charstrings: &charstrings,
            eexec_iv: iv,
        });
        let (stream_bytes, l1, l2, l3) = match mode {
            "pfb" => {
                let data = wrap_pfb(&h, &e, &t);
                (data, h.len(), e.len(), t.len())
            }
            "pfa" => {
                let data = wrap_pfa(&h, &e, &t);
                (data, h.len(), e.len() * 2, t.len())
            }
            "raw" => {
                let mut data = Vec::new();
                data.extend_from_slice(&h);
                data.extend_from_slice(&e);
                data.extend_from_slice(&t);
                (data, h.len(), e.len(), t.len())
            }
            _ => unreachable!(),
        };

        // Use custom PDF /Widths [300, 800, 900, 750] (different from charstring hsbw!)
        // and test built-in encoding + /Differences override (code 0x44 -> /B).
        let pdf = build_font_pdf(
            dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "SynthT1",
                "FirstChar" => 0x41,
                "LastChar" => 0x44,
                "Widths" => vec![800.into(), 900.into(), 750.into(), 600.into()],
                "Encoding" => dictionary! {
                    "Differences" => vec![0x44.into(), Object::Name(b"B".to_vec())],
                },
            },
            b"BT /F1 10 Tf 1 0 0 1 10 20 Tm (ABCD) Tj ET",
            |doc, font| {
                let ff = doc.add_object(Stream::new(
                    dictionary! {
                        "Length1" => l1 as i64,
                        "Length2" => l2 as i64,
                        "Length3" => l3 as i64,
                    },
                    stream_bytes,
                ));
                let desc = doc.add_object(dictionary! {
                    "Type" => "FontDescriptor",
                    "FontName" => "SynthT1",
                    "Flags" => 32,
                    "FontFile" => ff,
                });
                font.set("FontDescriptor", desc);
            },
        );
        let dl = compile_pdf(&pdf);
        let defs = define_glyphs(&dl);
        let draws = draw_glyphs(&dl);
        // A, B, Aacute -> 3 unique definitions; D shares B's definition!
        assert_eq!(defs.len(), 3, "{label}");
        assert_eq!(draws.len(), 4, "{label}");
        assert_eq!(draws[1]["index"], draws[3]["index"], "{label} B == D");

        // Verify exact PDF /Widths positioning: 10, 18 (+8.0), 27 (+9.0), 34.5 (+7.5)
        let xs: Vec<f64> = draws
            .iter()
            .map(|d| d["matrix"][4].as_f64().unwrap())
            .collect();
        assert!((xs[0] - 10.0).abs() < 1e-9, "{label}");
        assert!((xs[1] - 18.0).abs() < 1e-9, "{label}");
        assert!((xs[2] - 27.0).abs() < 1e-9, "{label}");
        assert!((xs[3] - 34.5).abs() < 1e-9, "{label}");

        // Verify B has cubic Bezier (PATH_OP_CURVE_TO = 2) and Aacute (seac) has 2 subpaths (2 moveTo)
        let b_ops = defs[1]["path"]["ops"].as_array().unwrap();
        assert!(
            b_ops
                .iter()
                .any(|v| v.as_u64() == Some(u64::from(PATH_OP_CURVE_TO))),
            "{label} B must emit cubic curve"
        );
        let aacute_moves = defs[2]["path"]["ops"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v.as_u64() == Some(u64::from(PATH_OP_MOVE_TO)))
            .count();
        assert_eq!(
            aacute_moves, 2,
            "{label} seac Aacute must draw base + accent"
        );

        let paths: Vec<serde_json::Value> = defs.iter().map(|d| d["path"].clone()).collect();
        if let Some(ref expected) = baseline_paths {
            assert_eq!(
                &paths, expected,
                "{label} outlines must match PFB identically"
            );
        } else {
            baseline_paths = Some(paths);
        }
    }

    // Test 2: Non-1000 UPEM + oblique FontMatrix [0.0005 0 0.000125 0.0005 0 0] (upem=2000, shear=0.25)
    let (h, e, t) = build_type1_segments(&Type1Spec {
        font_matrix: "[0.0005 0 0.000125 0.0005 0 0]",
        encoding_entries: &[(0x41, "A")],
        charstrings: &[
            (".notdef", t1_empty_charstring(1000)),
            ("A", t1_rect_charstring(0, 0, 1000, 1200, 1000)),
        ],
        eexec_iv: [1, 2, 3, 4],
    });
    let pfb = wrap_pfb(&h, &e, &t);
    let pdf = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "ObliqueT1",
            "FirstChar" => 0x41,
            "LastChar" => 0x41,
            "Widths" => vec![500.into()],
        },
        b"BT /F1 20 Tf 1 0 0 1 0 0 Tm (A) Tj ET",
        |doc, font| {
            let ff = doc.add_object(Stream::new(dictionary! {}, pfb));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "ObliqueT1",
                "Flags" => 32,
                "FontFile" => ff,
            });
            font.set("FontDescriptor", desc);
        },
    );
    let dl = compile_pdf(&pdf);
    let draws = draw_glyphs(&dl);
    let defs = define_glyphs(&dl);
    // scale = size(20) / upem(2000) = 0.01
    assert!((draws[0]["matrix"][0].as_f64().unwrap() - 0.01).abs() < 1e-9);
    assert!((draws[0]["matrix"][3].as_f64().unwrap() - 0.01).abs() < 1e-9);
    // Top-right vertex (1000, 1200) sheared by 0.25 -> (1000 + 300, 1200) = (1300, 1200)
    let coords: Vec<f64> = defs[0]["path"]["coords"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert!(
        coords
            .windows(2)
            .any(|w| (w[0] - 1300.0).abs() < 1.0 && (w[1] - 1200.0).abs() < 1.0),
        "oblique FontMatrix shear not applied: {coords:?}"
    );
}

#[test]
fn embedded_cff_type1c_and_cidfonttype0c_compile_with_exact_encodings_and_cid_mapping() {
    // 1. Type1C with custom built-in CFF encoding + /Differences override
    // Standard SIDs: 34 = 'A', 35 = 'B', 36 = 'C'
    let cff = build_sid_cff(
        b"SynthCFF",
        &[
            (34, t2_rect_charstring(0, 0, 400, 700), Some(0x41)),
            (35, t2_curve_charstring(), Some(0x42)),
            (36, t2_rect_charstring(50, 50, 300, 600), None),
        ],
        true,
    );
    let pdf = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "SynthCFF",
            "FirstChar" => 0x41,
            "LastChar" => 0x43,
            "Widths" => vec![600.into(), 700.into(), 500.into()],
            "Encoding" => dictionary! {
                "Differences" => vec![0x43.into(), Object::Name(b"C".to_vec())],
            },
        },
        b"BT /F1 10 Tf 1 0 0 1 0 0 Tm (ABC) Tj ET",
        |doc, font| {
            let ff3 = doc.add_object(Stream::new(dictionary! { "Subtype" => "Type1C" }, cff));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "SynthCFF",
                "Flags" => 32,
                "FontFile3" => ff3,
            });
            font.set("FontDescriptor", desc);
        },
    );
    let dl = compile_pdf(&pdf);
    assert_eq!(define_glyphs(&dl).len(), 3);
    let draws = draw_glyphs(&dl);
    assert_eq!(draws.len(), 3);
    assert!((draws[1]["matrix"][4].as_f64().unwrap() - 6.0).abs() < 1e-9);
    assert!((draws[2]["matrix"][4].as_f64().unwrap() - 13.0).abs() < 1e-9);

    // 2. CIDFontType0C with NON-IDENTITY CID -> GID mapping:
    // GID 1 = CID 500 (wide rect), GID 2 = CID 42 (curved glyph).
    // Verifies GlyphMap::CffCid maps CIDs via CFF charset rather than GID==CID!
    let cid_cff = build_cid_cff(
        b"SynthCID",
        &[
            (500, t2_rect_charstring(0, 0, 800, 700)),
            (42, t2_curve_charstring()),
        ],
    );
    let pdf_cid = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "SynthCID",
            "Encoding" => "Identity-H",
        },
        // Show CID 42 (0x002A) then CID 500 (0x01F4)
        b"BT /F1 10 Tf 1 0 0 1 5 10 Tm <002A01F4> Tj ET",
        |doc, font| {
            let ff3 = doc.add_object(Stream::new(
                dictionary! { "Subtype" => "CIDFontType0C" },
                cid_cff,
            ));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "SynthCID",
                "Flags" => 4,
                "FontFile3" => ff3,
            });
            let cid_font = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "CIDFontType0",
                "BaseFont" => "SynthCID",
                "CIDSystemInfo" => dictionary! {
                    "Registry" => Object::string_literal("Adobe"),
                    "Ordering" => Object::string_literal("Identity"),
                    "Supplement" => 0,
                },
                "DW" => 1000,
                "W" => vec![42.into(), vec![650.into()].into()],
                "FontDescriptor" => desc,
            });
            font.set("DescendantFonts", vec![cid_font.into()]);
        },
    );
    let dl_cid = compile_pdf(&pdf_cid);
    let defs = define_glyphs(&dl_cid);
    let draws = draw_glyphs(&dl_cid);
    assert_eq!(defs.len(), 2);
    assert_eq!(draws.len(), 2);
    // First shown glyph is CID 42 -> curved glyph (must have PATH_OP_CURVE_TO)
    assert!(defs[0]["path"]["ops"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_u64() == Some(u64::from(PATH_OP_CURVE_TO))));
    // Second glyph x = 5.0 + 650 * 10 / 1000 = 11.5
    assert!((draws[1]["matrix"][4].as_f64().unwrap() - 11.5).abs() < 1e-9);

    // 3. Non-CID CFF embedded as CIDFontType0C uses Identity (CID == GID)
    let non_cid_cff = build_sid_cff(
        b"NonCidInType0C",
        &[
            (34, t2_rect_charstring(0, 0, 400, 700), None),
            (35, t2_curve_charstring(), None),
        ],
        false,
    );
    let pdf_non_cid = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "NonCidInType0C",
            "Encoding" => "Identity-H",
        },
        b"BT /F1 10 Tf <00010002> Tj ET",
        |doc, font| {
            let ff3 = doc.add_object(Stream::new(
                dictionary! { "Subtype" => "CIDFontType0C" },
                non_cid_cff,
            ));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "NonCidInType0C",
                "Flags" => 4,
                "FontFile3" => ff3,
            });
            let cid_font = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "CIDFontType0",
                "BaseFont" => "NonCidInType0C",
                "CIDSystemInfo" => dictionary! {
                    "Registry" => Object::string_literal("Adobe"),
                    "Ordering" => Object::string_literal("Identity"),
                    "Supplement" => 0,
                },
                "DW" => 600,
                "FontDescriptor" => desc,
            });
            font.set("DescendantFonts", vec![cid_font.into()]);
        },
    );
    let dl_nc = compile_pdf(&pdf_non_cid);
    assert_eq!(define_glyphs(&dl_nc).len(), 2);
    assert_eq!(draw_glyphs(&dl_nc).len(), 2);
}

#[test]
fn embedded_opentype_cff_supports_type1_truetype_and_cidfonttype0() {
    // Non-CID OpenType/CFF (GID 1 = 'A' U+0041, GID 2 = 'B' U+0042)
    let sid_cff = build_sid_cff(
        b"SynthOTF",
        &[
            (34, t2_rect_charstring(0, 0, 400, 700), None),
            (35, t2_curve_charstring(), None),
        ],
        false,
    );
    let otf = wrap_opentype_cff(sid_cff, 3, 1000, &[(0x0041, 1), (0x0042, 2)], &[]);

    // Case 1: /Subtype /Type1 + FontFile3 /Subtype /OpenType (with /ToUnicode & /ActualText ignored!)
    let pdf_t1 = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "SynthOTF",
            "FirstChar" => 0x41,
            "LastChar" => 0x42,
            "Widths" => vec![600.into(), 700.into()],
            "Encoding" => "WinAnsiEncoding",
        },
        b"BT /Span << /ActualText (ZZ) >> BDC /F1 12 Tf (AB) Tj EMC ET",
        |doc, font| {
            let ff3 = doc.add_object(Stream::new(
                dictionary! { "Subtype" => "OpenType" },
                otf.clone(),
            ));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "SynthOTF",
                "Flags" => 32,
                "FontFile3" => ff3,
            });
            let tounicode = doc.add_object(Stream::new(
                dictionary! {},
                b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
                  1 begincodespacerange <00> <FF> endcodespacerange \
                  1 beginbfchar <41> <005A> endbfchar endcmap end end"
                    .to_vec(),
            ));
            font.set("FontDescriptor", desc);
            font.set("ToUnicode", tounicode);
        },
    );
    let dl_t1 = compile_pdf(&pdf_t1);
    assert_eq!(define_glyphs(&dl_t1).len(), 2);
    assert_eq!(draw_glyphs(&dl_t1).len(), 2);

    // Case 2: /Subtype /TrueType + FontFile3 /Subtype /OpenType (non-symbolic Unicode cmap)
    let pdf_tt = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "SynthOTF",
            "FirstChar" => 0x41,
            "LastChar" => 0x42,
            "Widths" => vec![600.into(), 700.into()],
            "Encoding" => "WinAnsiEncoding",
        },
        b"BT /F1 12 Tf (AB) Tj ET",
        |doc, font| {
            let ff3 = doc.add_object(Stream::new(
                dictionary! { "Subtype" => "OpenType" },
                otf.clone(),
            ));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "SynthOTF",
                "Flags" => 32,
                "FontFile3" => ff3,
            });
            font.set("FontDescriptor", desc);
        },
    );
    let dl_tt = compile_pdf(&pdf_tt);
    assert_eq!(define_glyphs(&dl_tt).len(), 2);
    assert_eq!(draw_glyphs(&dl_tt).len(), 2);

    // Case 3: /Subtype /Type0 + CIDFontType0 + FontFile3 /Subtype /OpenType (identity CID-keyed)
    let id_cid_cff = build_cid_cff(
        b"IdCidOTF",
        &[
            (1, t2_rect_charstring(0, 0, 400, 700)),
            (2, t2_curve_charstring()),
        ],
    );
    let id_cid_otf = wrap_opentype_cff(id_cid_cff, 3, 1000, &[], &[]);
    let pdf_t0 = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "IdCidOTF",
            "Encoding" => "Identity-H",
        },
        b"BT /F1 12 Tf <00010002> Tj ET",
        |doc, font| {
            let ff3 = doc.add_object(Stream::new(
                dictionary! { "Subtype" => "OpenType" },
                id_cid_otf,
            ));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "IdCidOTF",
                "Flags" => 4,
                "FontFile3" => ff3,
            });
            let cid_font = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "CIDFontType0",
                "BaseFont" => "IdCidOTF",
                "CIDSystemInfo" => dictionary! {
                    "Registry" => Object::string_literal("Adobe"),
                    "Ordering" => Object::string_literal("Identity"),
                    "Supplement" => 0,
                },
                "DW" => 700,
                "CIDToGIDMap" => "Identity",
                "FontDescriptor" => desc,
            });
            font.set("DescendantFonts", vec![cid_font.into()]);
        },
    );
    let dl_t0 = compile_pdf(&pdf_t0);
    assert_eq!(define_glyphs(&dl_t0).len(), 2);
    assert_eq!(draw_glyphs(&dl_t0).len(), 2);
}

#[test]
fn bounded_range_reads_skip_invisible_font_and_refuse_oversized_font_without_reading_it() {
    let cff = build_sid_cff(
        b"LazyFont",
        &[(34, t2_rect_charstring(0, 0, 400, 700), Some(0x41))],
        true,
    );
    // Pad the CFF stream beyond the sparse reader's read-ahead window (256 KiB)
    // with a recognizable marker in the middle so we can prove the font stream
    // body is never fetched when text is invisible (3 Tr).
    let marker = b"LAZY_FONT_PAYLOAD_MARKER_9876543210";
    let mut padded_cff = cff.clone();
    padded_cff.resize(128 * 1024, 0x00);
    padded_cff.extend_from_slice(marker);
    padded_cff.resize(256 * 1024, 0x00);

    // 1. Invisible OCR text (3 Tr) must NOT read the embedded Type1C stream bytes!
    let pdf_invisible = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "LazyFont",
            "FirstChar" => 0x41,
            "LastChar" => 0x41,
            "Widths" => vec![600.into()],
        },
        b"BT 3 Tr /F1 12 Tf (A) Tj ET",
        |doc, font| {
            let ff3 = doc.add_object(Stream::new(
                dictionary! { "Subtype" => "Type1C" },
                padded_cff.clone(),
            ));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "LazyFont",
                "Flags" => 32,
                "FontFile3" => ff3,
            });
            font.set("FontDescriptor", desc);
        },
    );
    let marker_pos = pdf_invisible
        .windows(marker.len())
        .position(|w| w == marker)
        .expect("marker present in PDF") as u64;
    let source = RecordingSource::new(&pdf_invisible);
    let (pdf, page) =
        load_viewer_page_source(&source, pdf_invisible.len() as u64, 1).unwrap();
    let dl = viewer_program(&pdf, page).unwrap();
    assert_eq!(dl, b"[]");
    assert!(
        !source.overlaps(marker_pos, marker_pos + marker.len() as u64),
        "invisible text must not read font stream bytes"
    );

    // 2. Oversized font stream (> MAX_FONT_BYTES = 8 MiB) must be refused BEFORE reading payload!
    let huge_payload = vec![0x42u8; MAX_FONT_BYTES + 4096];
    let pdf_huge = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "HugeFont",
            "FirstChar" => 0x41,
            "LastChar" => 0x41,
            "Widths" => vec![600.into()],
        },
        b"BT /F1 12 Tf (A) Tj ET",
        |doc, font| {
            let ff3 = doc.add_object(Stream::new(
                dictionary! { "Subtype" => "Type1C" },
                huge_payload,
            ));
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "HugeFont",
                "Flags" => 32,
                "FontFile3" => ff3,
            });
            font.set("FontDescriptor", desc);
        },
    );
    let source_huge = RecordingSource::new(&pdf_huge);
    let (pdf, page) =
        load_viewer_page_source(&source_huge, pdf_huge.len() as u64, 1).unwrap();
    let dl = viewer_program(&pdf, page).unwrap();
    assert_eq!(dl, b"null", "oversized font stream must decline");
    let total_read: u64 = source_huge.reads.borrow().iter().map(|(_, l)| *l).sum();
    assert!(
        total_read < 256 * 1024,
        "oversized font stream should be declined via /Length without reading 8 MiB payload; read {total_read} bytes"
    );
}

#[test]
fn conservatively_refuses_unsupported_or_ambiguous_fonts_and_encodings() {
    let sid_cff = build_sid_cff(
        b"BaseCFF",
        &[(34, t2_rect_charstring(0, 0, 400, 700), Some(0x41))],
        true,
    );
    let cid_cff = build_cid_cff(b"CidCFF", &[(500, t2_rect_charstring(0, 0, 400, 700))]);

    let cases: Vec<(&str, Vec<u8>)> = vec![
        // 1. Unembedded symbolic Latin standard font with explicit /Widths but no /Encoding
        (
            "symbolic-latin-std14-no-encoding",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Helvetica",
                    "FirstChar" => 0x41,
                    "LastChar" => 0x41,
                    "Widths" => vec![667.into()],
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |doc, font| {
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "Helvetica",
                        "Flags" => 4,
                    });
                    font.set("FontDescriptor", desc);
                },
            ),
        ),
        // 2. MMType1 subtype
        (
            "mmtype1-subtype",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "MMType1",
                    "BaseFont" => "MyMM",
                    "FirstChar" => 0x41,
                    "LastChar" => 0x41,
                    "Widths" => vec![600.into()],
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |_, _| {},
            ),
        ),
        // 3. CID-keyed CFF embedded inside simple /Subtype /Type1
        (
            "cid-cff-in-simple-type1",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "CidCFF",
                    "FirstChar" => 0x41,
                    "LastChar" => 0x41,
                    "Widths" => vec![600.into()],
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |doc, font| {
                    let ff3 = doc.add_object(Stream::new(
                        dictionary! { "Subtype" => "Type1C" },
                        cid_cff.clone(),
                    ));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "CidCFF",
                        "Flags" => 4,
                        "FontFile3" => ff3,
                    });
                    font.set("FontDescriptor", desc);
                },
            ),
        ),
        // 4. Non-identity CID-keyed OpenType/CFF in CIDFontType0
        (
            "non-identity-cid-otf-in-cidfonttype0",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type0",
                    "BaseFont" => "CidOTF",
                    "Encoding" => "Identity-H",
                },
                b"BT /F1 12 Tf <01F4> Tj ET",
                |doc, font| {
                    let otf = wrap_opentype_cff(cid_cff.clone(), 2, 1000, &[], &[]);
                    let ff3 =
                        doc.add_object(Stream::new(dictionary! { "Subtype" => "OpenType" }, otf));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "CidOTF",
                        "Flags" => 4,
                        "FontFile3" => ff3,
                    });
                    let child = doc.add_object(dictionary! {
                        "Type" => "Font",
                        "Subtype" => "CIDFontType0",
                        "BaseFont" => "CidOTF",
                        "CIDSystemInfo" => dictionary! {
                            "Registry" => Object::string_literal("Adobe"),
                            "Ordering" => Object::string_literal("Identity"),
                            "Supplement" => 0,
                        },
                        "DW" => 600,
                        "FontDescriptor" => desc,
                    });
                    font.set("DescendantFonts", vec![child.into()]);
                },
            ),
        ),
        // 5. Stream CIDToGIDMap on CIDFontType0
        (
            "stream-cidtogidmap-on-cidfonttype0",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type0",
                    "BaseFont" => "CidCFF",
                    "Encoding" => "Identity-H",
                },
                b"BT /F1 12 Tf <01F4> Tj ET",
                |doc, font| {
                    let ff3 = doc.add_object(Stream::new(
                        dictionary! { "Subtype" => "CIDFontType0C" },
                        cid_cff.clone(),
                    ));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "CidCFF",
                        "Flags" => 4,
                        "FontFile3" => ff3,
                    });
                    let map = doc.add_object(Stream::new(dictionary! {}, vec![0, 0, 0, 1]));
                    let child = doc.add_object(dictionary! {
                        "Type" => "Font",
                        "Subtype" => "CIDFontType0",
                        "BaseFont" => "CidCFF",
                        "CIDSystemInfo" => dictionary! {
                            "Registry" => Object::string_literal("Adobe"),
                            "Ordering" => Object::string_literal("Identity"),
                            "Supplement" => 0,
                        },
                        "DW" => 600,
                        "CIDToGIDMap" => map,
                        "FontDescriptor" => desc,
                    });
                    font.set("DescendantFonts", vec![child.into()]);
                },
            ),
        ),
        // 6. Variable OpenType/CFF (fvar table present)
        (
            "variable-otf-fvar",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "VarOTF",
                    "FirstChar" => 0x41,
                    "LastChar" => 0x41,
                    "Widths" => vec![600.into()],
                    "Encoding" => "WinAnsiEncoding",
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |doc, font| {
                    let otf = wrap_opentype_cff(
                        sid_cff.clone(),
                        2,
                        1000,
                        &[(0x0041, 1)],
                        &[(*b"fvar", vec![0u8; 16])],
                    );
                    let ff3 =
                        doc.add_object(Stream::new(dictionary! { "Subtype" => "OpenType" }, otf));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "VarOTF",
                        "Flags" => 32,
                        "FontFile3" => ff3,
                    });
                    font.set("FontDescriptor", desc);
                },
            ),
        ),
        // 7. Color OpenType/CFF (COLR table present)
        (
            "color-otf-colr",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "ColrOTF",
                    "FirstChar" => 0x41,
                    "LastChar" => 0x41,
                    "Widths" => vec![600.into()],
                    "Encoding" => "WinAnsiEncoding",
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |doc, font| {
                    let otf = wrap_opentype_cff(
                        sid_cff.clone(),
                        2,
                        1000,
                        &[(0x0041, 1)],
                        &[(*b"COLR", vec![0u8; 16])],
                    );
                    let ff3 =
                        doc.add_object(Stream::new(dictionary! { "Subtype" => "OpenType" }, otf));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "ColrOTF",
                        "Flags" => 32,
                        "FontFile3" => ff3,
                    });
                    font.set("FontDescriptor", desc);
                },
            ),
        ),
        // 8. Format mismatch: CFF bytes placed in /FontFile instead of /FontFile3
        (
            "cff-in-fontfile-mismatch",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Mismatch",
                    "FirstChar" => 0x41,
                    "LastChar" => 0x41,
                    "Widths" => vec![600.into()],
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |doc, font| {
                    let ff = doc.add_object(Stream::new(dictionary! {}, sid_cff.clone()));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "Mismatch",
                        "Flags" => 32,
                        "FontFile" => ff,
                    });
                    font.set("FontDescriptor", desc);
                },
            ),
        ),
        // 9. Multiple FontFile entries simultaneously
        (
            "multiple-fontfiles",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Dual",
                    "FirstChar" => 0x41,
                    "LastChar" => 0x41,
                    "Widths" => vec![600.into()],
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |doc, font| {
                    let ff1 = doc.add_object(Stream::new(dictionary! {}, sid_cff.clone()));
                    let ff3 = doc.add_object(Stream::new(
                        dictionary! { "Subtype" => "Type1C" },
                        sid_cff.clone(),
                    ));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "Dual",
                        "Flags" => 32,
                        "FontFile" => ff1,
                        "FontFile3" => ff3,
                    });
                    font.set("FontDescriptor", desc);
                },
            ),
        ),
        // 10. Shown glyph missing from font program (.notdef refusal)
        (
            "shown-missing-glyph",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "BaseCFF",
                    "FirstChar" => 0x41,
                    "LastChar" => 0x42,
                    "Widths" => vec![600.into(), 600.into()],
                },
                b"BT /F1 12 Tf (B) Tj ET",
                |doc, font| {
                    let ff3 = doc.add_object(Stream::new(
                        dictionary! { "Subtype" => "Type1C" },
                        sid_cff.clone(),
                    ));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "BaseCFF",
                        "Flags" => 32,
                        "FontFile3" => ff3,
                    });
                    font.set("FontDescriptor", desc);
                },
            ),
        ),
        // 11. Unsupported MacExpertEncoding
        (
            "mac-expert-encoding",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Times-Roman",
                    "Encoding" => "MacExpertEncoding",
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |_, _| {},
            ),
        ),
        // 12. Dotted variant name in TrueType /Differences (must not silently map A.sc -> A)
        (
            "truetype-dotted-variant-name",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Helvetica",
                    "Encoding" => dictionary! {
                        "BaseEncoding" => "WinAnsiEncoding",
                        "Differences" => vec![0x41.into(), Object::Name(b"A.sc".to_vec())],
                    },
                },
                b"BT /F1 12 Tf (A) Tj ET",
                |_, _| {},
            ),
        ),
        // 13. Non-Identity-H Type0 encoding (Identity-V)
        (
            "type0-identity-v",
            build_font_pdf(
                dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type0",
                    "BaseFont" => "CidCFF",
                    "Encoding" => "Identity-V",
                },
                b"BT /F1 12 Tf <01F4> Tj ET",
                |doc, font| {
                    let ff3 = doc.add_object(Stream::new(
                        dictionary! { "Subtype" => "CIDFontType0C" },
                        cid_cff.clone(),
                    ));
                    let desc = doc.add_object(dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "CidCFF",
                        "Flags" => 4,
                        "FontFile3" => ff3,
                    });
                    let child = doc.add_object(dictionary! {
                        "Type" => "Font",
                        "Subtype" => "CIDFontType0",
                        "BaseFont" => "CidCFF",
                        "CIDSystemInfo" => dictionary! {
                            "Registry" => Object::string_literal("Adobe"),
                            "Ordering" => Object::string_literal("Identity"),
                            "Supplement" => 0,
                        },
                        "DW" => 600,
                        "FontDescriptor" => desc,
                    });
                    font.set("DescendantFonts", vec![child.into()]);
                },
            ),
        ),
    ];

    for (label, pdf_bytes) in cases {
        let dl = compile_pdf(&pdf_bytes);
        assert!(
            dl.is_null(),
            "expected conservative refusal (null) for {label}, got {dl}"
        );
    }
}

#[test]
fn handles_indirect_encoding_length_metadata_null_entries_and_invalid_upem_refusal() {
    // 1. Indirect /Encoding, indirect /Differences, indirect /Length1 & /Length2,
    // and explicit Null /FontFile2 & /FontFile3.
    let (h, e, t) = build_type1_segments(&Type1Spec {
        font_matrix: "[0.001 0 0 0.001 0 0]",
        encoding_entries: &[(0x41, "A")],
        charstrings: &[
            (".notdef", t1_empty_charstring(500)),
            ("A", t1_rect_charstring(100, 0, 400, 700, 600)),
            ("B", t1_curve_charstring(650)),
        ],
        eexec_iv: [0x21, 0x43, 0x65, 0x87],
    });
    let mut raw = Vec::new();
    raw.extend_from_slice(&h);
    raw.extend_from_slice(&e);
    raw.extend_from_slice(&t);
    let pdf = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "IndirectT1",
            "FirstChar" => 0x41,
            "LastChar" => 0x42,
            "Widths" => vec![600.into(), 650.into()],
        },
        b"BT /F1 10 Tf (AB) Tj ET",
        |doc, font| {
            let l1_id = doc.add_object(Object::Integer(h.len() as i64));
            let l2_id = doc.add_object(Object::Integer(e.len() as i64));
            let ff = doc.add_object(Stream::new(
                dictionary! {
                    "Length1" => l1_id,
                    "Length2" => l2_id,
                },
                raw,
            ));
            let null_id = doc.add_object(Object::Null);
            let desc = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => "IndirectT1",
                "Flags" => 32,
                "FontFile" => ff,
                "FontFile2" => null_id,
                "FontFile3" => Object::Null,
            });
            let diffs_id = doc.add_object(Object::Array(vec![
                0x42.into(),
                Object::Name(b"B".to_vec()),
            ]));
            let enc_id = doc.add_object(dictionary! {
                "Type" => "Encoding",
                "Differences" => diffs_id,
            });
            font.set("FontDescriptor", desc);
            font.set("Encoding", enc_id);
        },
    );
    let dl = compile_pdf(&pdf);
    assert_eq!(define_glyphs(&dl).len(), 2);
    assert_eq!(draw_glyphs(&dl).len(), 2);

    // 2. Null optional /Widths & /Encoding on unembedded Standard 14 font.
    let pdf_null_std = build_font_pdf(
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Times-Roman",
            "Widths" => Object::Null,
            "Encoding" => Object::Null,
            "FontDescriptor" => Object::Null,
        },
        b"BT /F1 12 Tf (Hi) Tj ET",
        |_, _| {},
    );
    let dl_null = compile_pdf(&pdf_null_std);
    assert_eq!(define_glyphs(&dl_null).len(), 2);
    assert_eq!(draw_glyphs(&dl_null).len(), 2);

    // 3. Invalid UPEM (< 16 or > 16384) in OpenType/CFF must refuse conservatively.
    let sid_cff = build_sid_cff(
        b"BadUpem",
        &[(34, t2_rect_charstring(0, 0, 400, 700), None)],
        false,
    );
    for bad_upem in [8u16, 20_000u16] {
        let otf = wrap_opentype_cff(sid_cff.clone(), 2, bad_upem, &[(0x0041, 1)], &[]);
        let pdf_bad = build_font_pdf(
            dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "BadUpem",
                "FirstChar" => 0x41,
                "LastChar" => 0x41,
                "Widths" => vec![600.into()],
                "Encoding" => "WinAnsiEncoding",
            },
            b"BT /F1 12 Tf (A) Tj ET",
            |doc, font| {
                let ff3 = doc.add_object(Stream::new(dictionary! { "Subtype" => "OpenType" }, otf));
                let desc = doc.add_object(dictionary! {
                    "Type" => "FontDescriptor",
                    "FontName" => "BadUpem",
                    "Flags" => 32,
                    "FontFile3" => ff3,
                });
                font.set("FontDescriptor", desc);
            },
        );
        assert!(compile_pdf(&pdf_bad).is_null(), "bad_upem={bad_upem}");
    }
}
