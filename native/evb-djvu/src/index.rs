use crate::{Error, Result};
use djvu_rs::{
    bzz::bzz_decode,
    iff::{parse_form, partial_emit, EmitPart},
    DjVuBookmark, DjVuDocument, DjVuPage,
};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct File {
    pub id: String,
    pub name: String,
    pub title: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub page_number: Option<usize>,
    pub size: usize,
}

// The synchronous upstream resolver eagerly opens every page. The viewer
// supplies a DIRM/NAVM index and permits reads only for the page in use.
pub struct Document {
    legacy: BTreeMap<String, Vec<u8>>,
    pub files: Vec<File>,
    pub outline: Vec<DjVuBookmark>,
    pub page_count: usize,
    pub doc_type: &'static str,
    pages: Vec<usize>,
    source: Option<DjVuDocument>,
    current: Option<(usize, DjVuDocument)>,
}

fn read_directory(data: &[u8]) -> Result<(Vec<File>, Vec<usize>)> {
    let invalid = Error::Invalid("Invalid DjVu DIRM");
    let &[flags, hi, lo, ref tail @ ..] = data else {
        return Err(invalid);
    };
    let n = u16::from_be_bytes([hi, lo]) as usize;
    let offset = if flags & 128 == 0 {
        0
    } else if flags & 127 == 0 {
        n * 7
    } else {
        n * 4
    };
    let decoded = bzz_decode(tail.get(offset..).ok_or(invalid)?)?;
    let sizes = if flags & 127 == 0 { 0 } else { n * 3 };
    let mut strings = decoded
        .get(sizes + n..)
        .ok_or(Error::Invalid("Truncated DjVu directory"))?
        .split(|&b| b == 0);
    let mut string = || {
        strings
            .next()
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .ok_or(Error::Invalid("Missing DjVu component name"))
    };
    let mut files = Vec::with_capacity(n);
    let mut pages = Vec::new();
    for i in 0..n {
        let flag = decoded[sizes + i];
        let id = string()?;
        if id.is_empty() {
            return Err(Error::Invalid("Empty DjVu component id"));
        }
        let name = if flag & 128 != 0 {
            string()?
        } else {
            id.clone()
        };
        let title = if flag & 64 != 0 {
            string()?
        } else {
            id.clone()
        };
        let kind = match flag & 63 {
            1 => "page",
            2 => "thumbnail",
            3 => "shared-anno",
            _ => "include",
        };
        let page_number = if kind == "page" {
            pages.push(i);
            Some(pages.len())
        } else {
            None
        };
        let size = if sizes == 0 {
            0
        } else {
            be24(&decoded[i * 3..])
        };
        files.push(File {
            id,
            name,
            title,
            kind,
            page_number,
            size,
        });
    }
    Ok((files, pages))
}
fn be24(b: &[u8]) -> usize {
    u32::from_be_bytes([0, b[0], b[1], b[2]]) as usize
}

fn outline(data: &[u8]) -> Result<Vec<DjVuBookmark>> {
    fn string(input: &mut &[u8]) -> Result<String> {
        let len = be24(
            input
                .split_off(..3)
                .ok_or(Error::Invalid("Truncated NAVM length"))?,
        );
        let text = input
            .split_off(..len)
            .ok_or(Error::Invalid("Truncated NAVM text"))?;
        Ok(String::from_utf8_lossy(text).into_owned())
    }
    fn node(input: &mut &[u8], remaining: &mut usize, depth: usize) -> Result<DjVuBookmark> {
        if depth > 64 || *remaining == 0 {
            return Err(Error::Invalid("Invalid DjVu outline hierarchy"));
        }
        *remaining -= 1;
        let n = *input
            .split_off_first()
            .ok_or(Error::Invalid("Truncated NAVM"))?;
        let title = string(input)?;
        let url = string(input)?;
        let children = (0..n)
            .map(|_| node(input, remaining, depth + 1))
            .collect::<Result<_>>()?;
        Ok(DjVuBookmark {
            title,
            url,
            children,
        })
    }
    let decoded = bzz_decode(data)?;
    let [hi, lo, rest @ ..] = decoded.as_slice() else {
        return Err(Error::Invalid("Truncated NAVM"));
    };
    let mut rest = rest;
    let mut count = u16::from_be_bytes([*hi, *lo]) as usize;
    if count > 10000 {
        return Err(Error::Invalid("DjVu outline is too large"));
    }
    let mut items = Vec::new();
    while count > 0 {
        items.push(node(&mut rest, &mut count, 1)?);
    }
    Ok(items)
}

// Old single-image forms can also carry annotation chunks. Normalize to
// INFO + BG44 so the decoder can retain those chunks alongside the image.
fn parse_document(data: &[u8]) -> Result<DjVuDocument> {
    let form = parse_form(data)?;
    if !matches!(&form.form_type, b"BM44" | b"PM44") {
        return Ok(DjVuDocument::parse(data)?);
    }
    let header = form
        .chunks
        .iter()
        .find(|c| c.id == form.form_type)
        .and_then(|c| c.data.get(4..8))
        .ok_or(Error::Invalid("Missing legacy IW44 header"))?;
    let mut info = header.to_vec();
    info.extend_from_slice(&[24, 0, 100, 0, 22, 1]);
    let mut chunks = vec![djvu_rs::iff::Chunk::Leaf {
        id: *b"INFO",
        data: info,
    }];
    for c in form.chunks {
        let id = if c.id == form.form_type {
            *b"BG44"
        } else {
            c.id
        };
        chunks.push(djvu_rs::iff::Chunk::Leaf {
            id,
            data: c.data.to_vec(),
        });
    }
    let parts = chunks.iter().map(EmitPart::Chunk).collect::<Vec<_>>();
    let normalized =
        partial_emit(*b"DJVU", &parts).ok_or(Error::Invalid("Legacy DjVu page too large"))?;
    Ok(DjVuDocument::parse(&normalized)?)
}

impl Document {
    fn legacy(data: &[u8], mut directory: &[u8]) -> Result<Self> {
        let mut files = vec![];
        let mut pages = vec![];
        let mut legacy = BTreeMap::new();
        let count = directory
            .split_off(..2)
            .ok_or(Error::Invalid("Truncated DIR0 header"))?;
        let mut total = 0usize;
        for _ in 0..u16::from_be_bytes([count[0], count[1]]) {
            let len = directory
                .iter()
                .position(|&b| b == 0)
                .ok_or(Error::Invalid("Truncated DIR0 name"))?;
            let id = String::from_utf8_lossy(&directory[..len]).into_owned();
            directory = &directory[len + 1..];
            let item = directory
                .split_off(..9)
                .ok_or(Error::Invalid("Truncated DIR0 entry"))?;
            let offset = u32::from_be_bytes([item[1], item[2], item[3], item[4]]) as usize;
            let size = u32::from_be_bytes([item[5], item[6], item[7], item[8]]) as usize;
            let bytes = data
                .get(offset..offset.saturating_add(size))
                .ok_or(Error::Invalid("Invalid DIR0 offset"))?;
            total = total.saturating_add(size);
            if total > data.len() {
                return Err(Error::Invalid("Overlapping DIR0 entries"));
            }
            if item[0] == 0 {
                continue;
            }
            let component = if bytes.starts_with(b"AT&T") {
                bytes.to_vec()
            } else {
                [b"AT&T".as_slice(), bytes].concat()
            };
            let kind = match &parse_form(&component)?.form_type {
                b"DJVU" | b"BM44" | b"PM44" => "page",
                b"DJVI" => "include",
                _ => continue,
            };
            let page_number = if kind == "page" {
                pages.push(files.len());
                Some(pages.len())
            } else {
                None
            };
            files.push(File {
                id: id.clone(),
                name: id.clone(),
                title: id.clone(),
                kind,
                page_number,
                size,
            });
            legacy.insert(id, component);
        }
        if pages.is_empty() {
            return Err(Error::Invalid("Empty DIR0 document"));
        }
        Ok(Self {
            files,
            page_count: pages.len(),
            pages,
            legacy,
            source: None,
            current: None,
            outline: vec![],
            doc_type: "old-bundled",
        })
    }

    pub fn open(data: &[u8]) -> Result<Self> {
        let form = parse_form(data)?;
        let chunk = |id: &[u8; 4]| form.chunks.iter().find(|c| &c.id == id).map(|c| c.data);
        let (files, pages, doc_type) = if &form.form_type == b"DJVM" {
            if let Some(dir) = chunk(b"DIR0") {
                return Self::legacy(data, dir);
            }
            let dir = chunk(b"DIRM").ok_or(Error::Invalid("Missing DjVu DIRM"))?;
            let (files, pages) = read_directory(dir)?;
            (
                files,
                pages,
                if dir[0] & 128 == 0 {
                    "indirect"
                } else {
                    "bundled"
                },
            )
        } else {
            (vec![], vec![], "single")
        };
        let source = if doc_type == "indirect" {
            None
        } else {
            Some(parse_document(data)?)
        };
        let page_count = source
            .as_ref()
            .map_or(pages.len(), DjVuDocument::page_count);
        if page_count == 0 {
            return Err(Error::Invalid("Empty DjVu document"));
        }
        let outline = if let Some(doc) = &source {
            doc.bookmarks().to_vec()
        } else {
            chunk(b"NAVM").map(outline).transpose()?.unwrap_or_default()
        };
        Ok(Self {
            legacy: BTreeMap::new(),
            files,
            pages,
            doc_type,
            source,
            current: None,
            page_count,
            outline,
        })
    }
    pub fn clear(&mut self) {
        self.current = None;
        if let Some(doc) = &mut self.source {
            doc.evict_render_caches();
        }
    }
    pub fn page_file(&self, page: usize) -> Option<&File> {
        self.pages
            .get(page.checked_sub(1)?)
            .map(|&i| &self.files[i])
    }
    /// One-based page, with a capability-scoped resolver for indirect files.
    pub fn page(
        &mut self,
        page: usize,
        mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<&DjVuPage> {
        if page == 0 || page > self.page_count {
            return Err(Error::Invalid("DjVu page out of bounds"));
        }
        if let Some(doc) = &self.source {
            doc.retain_render_caches(&[page - 1]);
            return Ok(doc.page(page - 1)?);
        }
        if !matches!(&self.current,Some((number,_)) if *number==page) {
            self.current = None;
            let file = &self.files[self.pages[page - 1]];
            let mut read = |id: &str| self.legacy.get(id).cloned().map_or_else(|| read(id), Ok);
            let data = read(&file.id)?;
            let form = parse_form(&data)
                .map_err(|_| Error::Invalid("Invalid DjVu page or unexpected EOF"))?;
            if !matches!(&form.form_type, b"DJVU" | b"BM44" | b"PM44") {
                return Err(Error::Invalid("Expected a DjVu page component"));
            }
            let mut includes = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            let mut total = data.len();
            for chunk in form.chunks.iter().filter(|c| &c.id == b"INCL") {
                let id = std::str::from_utf8(chunk.data)
                    .map_err(|_| Error::Invalid("Invalid INCL id"))?
                    .trim_end_matches(['\0', ' ', '\n', '\r', '\t']);
                if !seen.insert(id) {
                    continue;
                }
                if seen.len() > 63 {
                    return Err(Error::Invalid("Too many DjVu components on page"));
                }
                if !self
                    .files
                    .iter()
                    .any(|f| f.id == id && matches!(f.kind, "include" | "shared-anno"))
                {
                    return Err(Error::Invalid("Unknown DjVu include"));
                }
                let bytes = read(id)?;
                total = total.saturating_add(bytes.len());
                if total > 128 * 1024 * 1024 {
                    return Err(Error::Invalid("DjVu page dependencies exceed limit"));
                }
                if &parse_form(&bytes)?.form_type != b"DJVI" {
                    return Err(Error::Invalid("Expected a DjVu shared component"));
                }
                includes.push(bytes);
            }
            // Inline the shared chunks into this page only. The decoder accepts an
            // inline Djbz in exactly the same place as a resolved JB2 dictionary.
            let doc = if includes.is_empty() {
                parse_document(&data)?
            } else {
                let parts = std::iter::once(&data)
                    .chain(&includes)
                    .map(|b| {
                        let len = u32::from_be_bytes([b[8], b[9], b[10], b[11]]) as usize;
                        EmitPart::Verbatim(&b[16..12 + len])
                    })
                    .collect::<Vec<_>>();
                let bytes = partial_emit(form.form_type, &parts)
                    .ok_or(Error::Invalid("DjVu page too large"))?;
                DjVuDocument::parse(&bytes)?
            };
            self.current = Some((page, doc));
        }
        Ok(self
            .current
            .as_ref()
            .ok_or(Error::Invalid("Missing DjVu page"))?
            .1
            .page(0)?)
    }
    /// Shared document metadata, overridden by the first page's annotations.
    pub fn metadata(
        &mut self,
        mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<BTreeMap<String, String>> {
        let mut values = BTreeMap::new();
        if let Some(source) = &self.source {
            if let Some(meta) = source.metadata()? {
                merge_metadata(&mut values, meta);
            }
        } else if let Some(file) = self.files.iter().find(|f| f.kind == "shared-anno") {
            let bytes = read(&file.id)?;
            let form = parse_form(&bytes)?;
            if &form.form_type != b"DJVI" {
                return Err(Error::Invalid("Invalid shared annotation"));
            }
            for chunk in form.chunks {
                merge_annotation(&mut values, &chunk.id, chunk.data)?;
            }
        }
        if self.doc_type != "single" {
            let page = self.page(1, read)?;
            for id in [b"ANTa", b"ANTz", b"METa", b"METz"] {
                for raw in page.all_chunks(id) {
                    merge_annotation(&mut values, id, raw)?;
                }
            }
        }
        Ok(values)
    }
}

fn merge_annotation(values: &mut BTreeMap<String, String>, id: &[u8; 4], raw: &[u8]) -> Result<()> {
    let decoded;
    let payload = match id {
        b"ANTa" | b"METa" => raw,
        b"ANTz" | b"METz" => {
            decoded = bzz_decode(raw)?;
            &decoded
        }
        _ => return Ok(()),
    };
    let meta = djvu_rs::metadata::parse_metadata(payload)
        .map_err(|_| Error::Invalid("Invalid DjVu metadata"))?;
    merge_metadata(values, meta);
    Ok(())
}

fn merge_metadata(values: &mut BTreeMap<String, String>, m: djvu_rs::metadata::DjVuMetadata) {
    values.extend(m.extra);
    for (key, value) in [
        ("Title", m.title),
        ("Author", m.author),
        ("Subject", m.subject),
        ("Publisher", m.publisher),
        ("Year", m.year),
        ("Keywords", m.keywords),
    ] {
        if let Some(v) = value {
            values.insert(key.into(), v);
        }
    }
}
