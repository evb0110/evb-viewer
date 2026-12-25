//! Desktop-only interactive DjVu read operations backed by `evb-djvu`.
//!
//! Bundled `FORM:DJVM` sources are indexed from `DIRM`/`NAVM` via positional
//! reads so single-page queries never buffer the whole file. Indirect sources
//! read only authorized sibling inputs passed by the host.

use crate::Result;
use evb_djvu::{
    DjVuBookmark, DjVuPage, Document, Error as DjvuError, Mode, PixelFormat, RenderOptions,
};
use evb_native_support::job::Host;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    io::{BufWriter, Write},
};

const IFF_MAGIC: &[u8; 4] = b"AT&T";
const FILE_HEADER_BYTES: u64 = 16;
const CHUNK_HEADER_BYTES: u64 = 8;
const PAGE_HEAD_BYTES: usize = 30;
const DIRM_BUNDLED_FLAG: u8 = 0x80;
const DEFAULT_SOURCE_DPI: u32 = 300;
const IW44_DEFAULT_DPI: u32 = 100;
const MAX_COMPONENT_BYTES: u64 = if cfg!(target_arch = "wasm32") {
    64 * 1024 * 1024
} else {
    256 * 1024 * 1024
};
const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LEGACY_BUNDLED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_OUTLINE_BYTES: usize = 1024 * 1024;
const MAX_PAGE_ZONES: usize = 200_000;

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DjvuReadOptions {
    pub task: DjvuReadTask,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub components: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum DjvuRenderFormat {
    Png,
    Ppm,
    Pgm,
    Pbm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum DjvuRenderMode {
    Color,
    Black,
    Mask,
    Background,
    Foreground,
}

impl From<DjvuRenderMode> for Mode {
    fn from(mode: DjvuRenderMode) -> Self {
        match mode {
            DjvuRenderMode::Color => Mode::Color,
            DjvuRenderMode::Black => Mode::Black,
            DjvuRenderMode::Mask => Mode::Mask,
            DjvuRenderMode::Background => Mode::Background,
            DjvuRenderMode::Foreground => Mode::Foreground,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum DjvuReadTask {
    DocInfo,
    PageInfo {
        #[serde(rename = "pageNumber")]
        page_number: u32,
    },
    PageSizes {
        #[serde(default, rename = "pageNumbers")]
        #[cfg_attr(test, ts(optional))]
        page_numbers: Option<Vec<u32>>,
    },
    Outline,
    Metadata,
    HasText,
    PageText {
        #[serde(rename = "pageNumber")]
        page_number: u32,
        #[serde(rename = "includeZones")]
        include_zones: bool,
    },
    RenderPage {
        #[serde(rename = "pageNumber")]
        page_number: u32,
        format: DjvuRenderFormat,
        #[serde(default)]
        #[cfg_attr(test, ts(optional))]
        mode: Option<DjvuRenderMode>,
        #[serde(default)]
        #[cfg_attr(test, ts(optional))]
        subsample: Option<u32>,
        #[serde(default, rename = "targetWidthPx")]
        #[cfg_attr(test, ts(optional))]
        target_width_px: Option<u32>,
        #[serde(default, rename = "targetHeightPx")]
        #[cfg_attr(test, ts(optional))]
        target_height_px: Option<u32>,
    },
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuDocFileReport {
    pub id: String,
    pub name: String,
    pub title: String,
    #[serde(rename = "type")]
    #[cfg_attr(test, ts(type = "'page' | 'include' | 'thumbnail' | 'shared-anno'"))]
    pub kind: String,
    pub page_number: Option<u32>,
    pub size: u64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuDocInfoReport {
    pub page_count: u32,
    #[cfg_attr(
        test,
        ts(type = "'single' | 'bundled' | 'indirect' | 'old-bundled' | 'old-indexed' | 'unknown'")
    )]
    pub doc_type: String,
    pub has_outline: bool,
    pub files: Vec<DjvuDocFileReport>,
    pub source_dpi: u32,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuPageInfoReport {
    pub width: u32,
    pub height: u32,
    pub raw_width: u32,
    pub raw_height: u32,
    pub dpi: u32,
    #[cfg_attr(test, ts(type = "0 | 90 | 180 | 270"))]
    pub rotation: u16,
    #[cfg_attr(test, ts(type = "'bitonal' | 'photo' | 'compound' | 'unknown'"))]
    pub page_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuPageSizeReport {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    /// The turn that made the page upright, for the view session only: the
    /// page-sizes reply does not carry it.
    #[serde(skip)]
    pub rotation: u16,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuOutlineItemReport {
    pub title: String,
    pub url: String,
    pub children: Vec<DjvuOutlineItemReport>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuOutlineReport {
    pub raw: Vec<DjvuOutlineItemReport>,
    pub page_components: BTreeMap<String, u32>,
    pub page_count: u32,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuTextZoneReport {
    #[serde(rename = "type")]
    pub kind: String,
    pub line_id: u32,
    pub xmin: i64,
    pub ymin: i64,
    pub xmax: i64,
    pub ymax: i64,
    pub text: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuPageTextReport {
    pub text: String,
    pub page_width: u32,
    pub page_height: u32,
    pub zones: Vec<DjvuTextZoneReport>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DjvuRenderPageReport {
    pub width: u32,
    pub height: u32,
    pub present: bool,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "op", content = "value", rename_all = "kebab-case")]
pub enum DjvuReadReport {
    DocInfo(DjvuDocInfoReport),
    PageInfo(DjvuPageInfoReport),
    PageSizes(Vec<DjvuPageSizeReport>),
    Outline(DjvuOutlineReport),
    Metadata(BTreeMap<String, String>),
    HasText(bool),
    PageText(DjvuPageTextReport),
    RenderPage(DjvuRenderPageReport),
}

enum SourceLayout {
    Single,
    OldBundled,
    Indirect,
    Bundled {
        offsets: Vec<u64>,
        file_len: u64,
        component_indices: BTreeMap<String, usize>,
        page_component_indices: Vec<usize>,
    },
}

/// Where each authorized component is among the host's inputs, by name.
pub(crate) type ComponentInputs = HashMap<String, usize>;

/// Input 0 is the document; the components follow in the order of `names`.
pub(crate) fn component_inputs<'a>(names: impl Iterator<Item = &'a str>) -> ComponentInputs {
    let mut inputs = ComponentInputs::new();
    for (index, name) in names.enumerate() {
        inputs.entry(name.to_owned()).or_insert(index + 1);
    }
    inputs
}

/// An open DjVu source: its index and how to reach each component. A job
/// answers one task from it, and a view session keeps it for many requests.
pub(crate) struct DjvuSource {
    doc: Document,
    doc_type: &'static str,
    layout: SourceLayout,
    /// Components read since open, counted for the view session.
    pub(crate) component_reads: u64,
}

fn read_exact_range(host: &impl Host, index: usize, offset: u64, length: usize) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(length)?;
    buf.resize(length, 0);
    host.read_at(index, offset, &mut buf)?;
    Ok(buf)
}

fn padded_chunk_len(data_len: u64) -> Option<u64> {
    CHUNK_HEADER_BYTES
        .checked_add(data_len)?
        .checked_add(data_len & 1)
}

fn build_indirect_index(dirm_data: &[u8], navm_chunk: Option<&[u8]>) -> Result<Vec<u8>> {
    let dirm_padded =
        padded_chunk_len(dirm_data.len() as u64).ok_or("DjVu DIRM length overflow")? as usize;
    let navm_len = navm_chunk.map_or(0, <[u8]>::len);
    let form_data_len = 4usize
        .checked_add(dirm_padded)
        .and_then(|v| v.checked_add(navm_len))
        .ok_or("DjVu index length overflow")?;
    let total = 12usize
        .checked_add(form_data_len)
        .ok_or("DjVu index length overflow")?;
    let mut out = vec![0u8; total];
    out[0..8].copy_from_slice(b"AT&TFORM");
    out[8..12].copy_from_slice(&(u32::try_from(form_data_len)?).to_be_bytes());
    out[12..20].copy_from_slice(b"DJVMDIRM");
    out[20..24].copy_from_slice(&(u32::try_from(dirm_data.len())?).to_be_bytes());
    out[24..24 + dirm_data.len()].copy_from_slice(dirm_data);
    if let Some(navm) = navm_chunk {
        let start = FILE_HEADER_BYTES as usize + dirm_padded;
        out[start..start + navm.len()].copy_from_slice(navm);
    }
    Ok(out)
}

impl DjvuSource {
    pub(crate) fn open(host: &impl Host) -> Result<Self> {
        let file_len = host.input_len(0)?;
        if file_len < FILE_HEADER_BYTES {
            return Err("The file is too short to be a DjVu document".into());
        }
        let mut header = [0u8; FILE_HEADER_BYTES as usize];
        host.read_at(0, 0, &mut header)?;
        if &header[0..8] != b"AT&TFORM" {
            return Err("The file is not a DjVu document".into());
        }
        if &header[12..16] != b"DJVM" {
            if file_len > MAX_COMPONENT_BYTES {
                return Err(format!(
                    "Single-page DjVu ({file_len} bytes) exceeds the {MAX_COMPONENT_BYTES}-byte limit"
                )
                .into());
            }
            let bytes = host.input(0)?;
            let doc = Document::open(&bytes)?;
            let doc_type = doc.doc_type;
            return Ok(Self {
                component_reads: 0,
                doc,
                doc_type,
                layout: SourceLayout::Single,
            });
        }
        if file_len < FILE_HEADER_BYTES + CHUNK_HEADER_BYTES {
            return Err("The multi-page DjVu header is truncated".into());
        }
        let mut first_chunk = [0u8; CHUNK_HEADER_BYTES as usize];
        host.read_at(0, FILE_HEADER_BYTES, &mut first_chunk)?;
        let chunk_id = &first_chunk[0..4];
        let chunk_len = u64::from(u32::from_be_bytes([
            first_chunk[4],
            first_chunk[5],
            first_chunk[6],
            first_chunk[7],
        ]));
        if chunk_id == b"DIR0" {
            if FILE_HEADER_BYTES + CHUNK_HEADER_BYTES + chunk_len > file_len {
                return Err("The DjVu DIR0 chunk is truncated".into());
            }
            if file_len > MAX_LEGACY_BUNDLED_BYTES {
                return Err(format!(
                    "Legacy bundled DjVu ({file_len} bytes) exceeds the {MAX_LEGACY_BUNDLED_BYTES}-byte limit"
                )
                .into());
            }
            let bytes = host.input(0)?;
            let doc = Document::open(&bytes)?;
            let doc_type = doc.doc_type;
            return Ok(Self {
                component_reads: 0,
                doc,
                doc_type,
                layout: SourceLayout::OldBundled,
            });
        }
        if chunk_id != b"DIRM" {
            return Err("A multi-page DjVu must start with its DIRM or DIR0 chunk".into());
        }
        let dirm_offset = FILE_HEADER_BYTES + CHUNK_HEADER_BYTES;
        if chunk_len < 3 || dirm_offset.saturating_add(chunk_len) > file_len {
            return Err("The DjVu DIRM chunk is truncated".into());
        }
        if chunk_len > MAX_INDEX_BYTES {
            return Err(format!(
                "The DjVu DIRM chunk ({chunk_len} bytes) exceeds the {MAX_INDEX_BYTES}-byte limit"
            )
            .into());
        }
        let dirm_data = read_exact_range(host, 0, dirm_offset, chunk_len as usize)?;
        let dflags = dirm_data[0];

        if dflags & DIRM_BUNDLED_FLAG == 0 {
            if file_len > MAX_INDEX_BYTES {
                return Err(format!(
                    "Indirect DjVu index ({file_len} bytes) exceeds the {MAX_INDEX_BYTES}-byte limit"
                )
                .into());
            }
            let bytes = host.input(0)?;
            let doc = Document::open(&bytes)?;
            let doc_type = doc.doc_type;
            return Ok(Self {
                component_reads: 0,
                doc,
                doc_type,
                layout: SourceLayout::Indirect,
            });
        }

        let navm_chunk = {
            let next_offset = FILE_HEADER_BYTES
                .checked_add(padded_chunk_len(chunk_len).ok_or("DjVu DIRM length overflow")?)
                .ok_or("DjVu DIRM offset overflow")?;
            if next_offset + CHUNK_HEADER_BYTES <= file_len {
                let mut next_header = [0u8; CHUNK_HEADER_BYTES as usize];
                host.read_at(0, next_offset, &mut next_header)?;
                if &next_header[0..4] == b"NAVM" {
                    let navm_len = u64::from(u32::from_be_bytes([
                        next_header[4],
                        next_header[5],
                        next_header[6],
                        next_header[7],
                    ]));
                    let end = next_offset
                        .saturating_add(CHUNK_HEADER_BYTES)
                        .saturating_add(navm_len);
                    if end > file_len {
                        // A damaged length. The pages can be read without the table of contents.
                        None
                    } else if navm_len > MAX_INDEX_BYTES {
                        return Err(format!(
                            "The DjVu NAVM chunk ({navm_len} bytes) exceeds the {MAX_INDEX_BYTES}-byte limit"
                        )
                        .into());
                    } else {
                        let padded = padded_chunk_len(navm_len)
                            .ok_or("DjVu NAVM length overflow")?
                            .min(file_len - next_offset);
                        Some(read_exact_range(host, 0, next_offset, padded as usize)?)
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        let file_count = u16::from_be_bytes([dirm_data[1], dirm_data[2]]) as usize;
        let dirm_version = dflags & 0x7f;
        let record_bytes = if dirm_version == 0 { 7usize } else { 4usize };
        let offset_table_bytes = file_count
            .checked_mul(record_bytes)
            .ok_or("DjVu DIRM offset table overflow")?;
        if 3usize.saturating_add(offset_table_bytes) > dirm_data.len() {
            return Err("The DjVu DIRM offset table is truncated".into());
        }
        let mut offsets = Vec::with_capacity(file_count);
        for index in 0..file_count {
            let pos = 3 + index * record_bytes;
            let offset = u64::from(u32::from_be_bytes([
                dirm_data[pos],
                dirm_data[pos + 1],
                dirm_data[pos + 2],
                dirm_data[pos + 3],
            ]));
            offsets.push(offset);
        }
        let mut indirect_dirm = Vec::with_capacity(dirm_data.len() - offset_table_bytes);
        indirect_dirm.push(dflags & !DIRM_BUNDLED_FLAG);
        indirect_dirm.extend_from_slice(&dirm_data[1..3]);
        indirect_dirm.extend_from_slice(&dirm_data[3 + offset_table_bytes..]);

        let synthetic_index = build_indirect_index(&indirect_dirm, navm_chunk.as_deref())?;
        let doc = Document::open(&synthetic_index)?;
        let mut component_indices = BTreeMap::new();
        let mut page_component_indices = Vec::new();
        for (index, file) in doc.files.iter().enumerate() {
            if file.kind == "page" {
                page_component_indices.push(index);
            }
            if !file.id.is_empty() {
                component_indices.entry(file.id.clone()).or_insert(index);
            }
            if !file.name.is_empty() {
                component_indices.entry(file.name.clone()).or_insert(index);
            }
        }
        Ok(Self {
            component_reads: 0,
            doc,
            doc_type: "bundled",
            layout: SourceLayout::Bundled {
                offsets,
                file_len,
                component_indices,
                page_component_indices,
            },
        })
    }

    fn read_page_size_fast(
        &self,
        host: &impl Host,
        components: &ComponentInputs,
        page_number: usize,
    ) -> Option<DjvuPageSizeReport> {
        match &self.layout {
            SourceLayout::Bundled {
                offsets,
                file_len,
                page_component_indices,
                ..
            } => {
                let &comp_idx = page_component_indices.get(page_number.checked_sub(1)?)?;
                let &offset = offsets.get(comp_idx)?;
                if offset < FILE_HEADER_BYTES || offset >= *file_len {
                    return None;
                }
                let to_read = (*file_len - offset).min(PAGE_HEAD_BYTES as u64) as usize;
                let mut head = [0u8; PAGE_HEAD_BYTES];
                host.read_at(0, offset, &mut head[..to_read]).ok()?;
                parse_page_head(&head[..to_read])
            }
            SourceLayout::Indirect => {
                let file = self.doc.page_file(page_number)?;
                let input_index = *components.get(&file.id)?;
                let len = host.input_len(input_index).ok()?;
                if len == 0 {
                    return None;
                }
                let max_bytes = IFF_MAGIC.len() + PAGE_HEAD_BYTES;
                let to_read = len.min(max_bytes as u64) as usize;
                let mut buf = [0u8; 4 + PAGE_HEAD_BYTES];
                host.read_at(input_index, 0, &mut buf[..to_read]).ok()?;
                let slice = if to_read >= 4 && &buf[0..4] == IFF_MAGIC {
                    &buf[4..to_read]
                } else {
                    &buf[..to_read]
                };
                parse_page_head(slice)
            }
            SourceLayout::Single | SourceLayout::OldBundled => None,
        }
    }

    pub(crate) fn page_count(&self) -> usize {
        self.doc.page_count
    }

    pub(crate) fn doc_type(&self) -> &'static str {
        self.doc_type
    }

    /// Drops the decoded page this source keeps for its next request.
    pub(crate) fn clear(&mut self) {
        self.doc.clear();
    }

    /// One-based page, reading only components in `components`.
    pub(crate) fn page(
        &mut self,
        host: &impl Host,
        components: &ComponentInputs,
        page_number: usize,
    ) -> evb_djvu::Result<&DjVuPage> {
        let (layout, reads) = (&self.layout, &mut self.component_reads);
        self.doc.page(page_number, |id| {
            read_component_with(host, components, layout, id).inspect(|_| *reads += 1)
        })
    }

    pub(crate) fn page_size(
        &mut self,
        host: &impl Host,
        components: &ComponentInputs,
        page_number: usize,
    ) -> Result<DjvuPageSizeReport> {
        if page_number == 0 || page_number > self.doc.page_count {
            return Err(format!(
                "Requested DjVu page {page_number} is outside 1..{}",
                self.doc.page_count
            )
            .into());
        }
        if let Some(size) = self.read_page_size_fast(host, components, page_number) {
            return Ok(size);
        }
        let info = evb_djvu::page_info(self.page(host, components, page_number)?);
        Ok(DjvuPageSizeReport {
            width: u32::try_from(info.width)?,
            height: u32::try_from(info.height)?,
            dpi: u32::from(info.dpi),
            rotation: info.rotation,
        })
    }
}

fn read_component_with(
    host: &impl Host,
    components: &ComponentInputs,
    layout: &SourceLayout,
    id: &str,
) -> evb_djvu::Result<Vec<u8>> {
    match layout {
        SourceLayout::Indirect => {
            let Some(&input_index) = components.get(id) else {
                return Err(DjvuError::Missing(id.to_owned()));
            };
            let len = host.input_len(input_index).map_err(DjvuError::Io)?;
            if len > MAX_COMPONENT_BYTES {
                return Err(DjvuError::Invalid("DjVu component exceeds size limit"));
            }
            host.input(input_index).map_err(DjvuError::Io)
        }
        SourceLayout::Bundled {
            offsets,
            file_len,
            component_indices,
            ..
        } => {
            let Some(&index) = component_indices.get(id) else {
                return Err(DjvuError::Missing(id.to_owned()));
            };
            let Some(&offset) = offsets.get(index) else {
                return Err(DjvuError::Missing(id.to_owned()));
            };
            if offset < FILE_HEADER_BYTES || offset + CHUNK_HEADER_BYTES > *file_len {
                return Err(DjvuError::Invalid("DjVu component has no valid offset"));
            }
            let mut head = [0u8; CHUNK_HEADER_BYTES as usize];
            host.read_at(0, offset, &mut head).map_err(DjvuError::Io)?;
            if &head[0..4] != b"FORM" {
                return Err(DjvuError::Invalid("DjVu component is not a FORM chunk"));
            }
            let form_len = u64::from(u32::from_be_bytes([head[4], head[5], head[6], head[7]]));
            let total_len = CHUNK_HEADER_BYTES
                .checked_add(form_len)
                .ok_or(DjvuError::Invalid("DjVu component length overflow"))?;
            if offset.saturating_add(total_len) > *file_len {
                return Err(DjvuError::Invalid(
                    "DjVu component runs past the end of the file",
                ));
            }
            let wrapped_len = 4u64
                .checked_add(total_len)
                .ok_or(DjvuError::Invalid("DjVu component length overflow"))?;
            if wrapped_len > MAX_COMPONENT_BYTES {
                return Err(DjvuError::Invalid("DjVu component exceeds size limit"));
            }
            let mut wrapped = Vec::new();
            wrapped
                .try_reserve_exact(wrapped_len as usize)
                .map_err(|_| DjvuError::Invalid("DjVu component allocation failed"))?;
            wrapped.extend_from_slice(IFF_MAGIC);
            wrapped.resize(wrapped_len as usize, 0);
            host.read_at(0, offset, &mut wrapped[4..])
                .map_err(DjvuError::Io)?;
            Ok(wrapped)
        }
        SourceLayout::Single | SourceLayout::OldBundled => Err(DjvuError::Missing(id.to_owned())),
    }
}

fn parse_page_head(head: &[u8]) -> Option<DjvuPageSizeReport> {
    if head.len() < 20 || &head[0..4] != b"FORM" {
        return None;
    }
    let form_type = &head[8..12];
    let first_chunk = &head[12..16];
    let chunk_len = u32::from_be_bytes([head[16], head[17], head[18], head[19]]) as usize;
    let payload = &head[20..];
    if form_type == b"DJVU" && first_chunk == b"INFO" {
        if chunk_len < 5 || payload.len() < chunk_len.min(10) {
            return None;
        }
        let raw_w = u16::from_be_bytes([payload[0], payload[1]]);
        let raw_h = u16::from_be_bytes([payload[2], payload[3]]);
        if raw_w == 0 || raw_h == 0 {
            return None;
        }
        let raw_dpi = if chunk_len > 7 && payload.len() >= 8 {
            u16::from_le_bytes([payload[6], payload[7]])
        } else {
            DEFAULT_SOURCE_DPI as u16
        };
        let dpi = if (25..=6000).contains(&raw_dpi) {
            u32::from(raw_dpi)
        } else {
            DEFAULT_SOURCE_DPI
        };
        let orientation = if chunk_len >= 10 && payload.len() >= 10 {
            payload[9] & 7
        } else {
            1
        };
        let swap = orientation == 5 || orientation == 6;
        return Some(DjvuPageSizeReport {
            width: u32::from(if swap { raw_h } else { raw_w }),
            height: u32::from(if swap { raw_w } else { raw_h }),
            dpi,
            rotation: match orientation {
                6 => 90,
                2 => 180,
                5 => 270,
                _ => 0,
            },
        });
    }
    if matches!(form_type, b"BM44" | b"PM44") && matches!(first_chunk, b"BM44" | b"PM44") {
        if chunk_len < 8 || payload.len() < 8 {
            return None;
        }
        let serial = payload[0];
        let major = payload[2] & 0x7f;
        let minor = payload[3];
        let width = u16::from_be_bytes([payload[4], payload[5]]);
        let height = u16::from_be_bytes([payload[6], payload[7]]);
        if serial != 0 || major != 1 || minor > 2 || width == 0 || height == 0 {
            return None;
        }
        return Some(DjvuPageSizeReport {
            width: u32::from(width),
            height: u32::from(height),
            dpi: IW44_DEFAULT_DPI,
            rotation: 0,
        });
    }
    None
}

fn convert_bookmarks(items: &[DjVuBookmark]) -> Vec<DjvuOutlineItemReport> {
    items
        .iter()
        .map(|item| DjvuOutlineItemReport {
            title: item.title.clone(),
            url: item.url.clone(),
            children: convert_bookmarks(&item.children),
        })
        .collect()
}

fn build_page_components(doc: &Document) -> Result<BTreeMap<String, u32>> {
    let mut map = BTreeMap::new();
    for file in &doc.files {
        if file.kind != "page" {
            continue;
        }
        let Some(page_number) = file.page_number.filter(|&n| n >= 1) else {
            continue;
        };
        let page_index = u32::try_from(page_number - 1)?;
        if !file.id.is_empty() {
            map.insert(file.id.clone(), page_index);
        }
        if !file.name.is_empty() && !map.contains_key(&file.name) {
            map.insert(file.name.clone(), page_index);
        }
    }
    Ok(map)
}

fn write_fill(writer: &mut impl Write, total_bytes: usize, byte: u8) -> std::io::Result<()> {
    let chunk_size = total_bytes.clamp(1, 1 << 20);
    let fill = vec![byte; chunk_size];
    let mut remaining = total_bytes;
    while remaining > 0 {
        let count = remaining.min(chunk_size);
        writer.write_all(&fill[..count])?;
        remaining -= count;
    }
    Ok(())
}

fn write_rendered_output(
    host: &impl Host,
    format: DjvuRenderFormat,
    width: usize,
    height: usize,
    present: bool,
    bytes: &[u8],
) -> Result<()> {
    let mut out = BufWriter::new(host.create("output")?);
    match format {
        DjvuRenderFormat::Pbm => {
            write!(out, "P4\n{width} {height}\n")?;
            if present && !bytes.is_empty() {
                out.write_all(bytes)?;
            } else {
                write_fill(&mut out, width.div_ceil(8) * height, 0)?;
            }
        }
        DjvuRenderFormat::Pgm => {
            write!(out, "P5\n{width} {height}\n255\n")?;
            if present && !bytes.is_empty() {
                let mut row_gray = Vec::with_capacity(width);
                for row in bytes.chunks_exact(width * 3) {
                    row_gray.clear();
                    for rgb in row.chunks_exact(3) {
                        let r = u32::from(rgb[0]);
                        let g = u32::from(rgb[1]);
                        let b = u32::from(rgb[2]);
                        row_gray.push(((5 * r + 9 * g + 2 * b) >> 4) as u8);
                    }
                    out.write_all(&row_gray)?;
                }
            } else {
                write_fill(&mut out, width * height, 255)?;
            }
        }
        DjvuRenderFormat::Ppm => {
            write!(out, "P6\n{width} {height}\n255\n")?;
            if present && !bytes.is_empty() {
                out.write_all(bytes)?;
            } else {
                write_fill(&mut out, width * height * 3, 255)?;
            }
        }
        DjvuRenderFormat::Png => {
            let mut encoder =
                png::Encoder::new(&mut out, u32::try_from(width)?, u32::try_from(height)?);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_filter(png::Filter::Up);
            let mut writer = encoder.write_header()?;
            if present && !bytes.is_empty() {
                writer.write_image_data(bytes)?;
            } else {
                let white = vec![255u8; width * height * 3];
                writer.write_image_data(&white)?;
            }
            writer.finish()?;
        }
    }
    out.flush()?;
    Ok(())
}

pub fn run(host: &impl Host, options: &DjvuReadOptions, inputs: usize) -> Result<DjvuReadReport> {
    let components = options.components.as_deref().unwrap_or_default();
    if components.len() + 1 != inputs {
        return Err("Each DjVu component needs a source".into());
    }
    let components = component_inputs(components.iter().map(String::as_str));
    DjvuSource::open(host)?.answer(host, &components, &options.task)
}

impl DjvuSource {
    /// Answers one read task. `render-page` writes the host's `output` file.
    pub(crate) fn answer(
        &mut self,
        host: &impl Host,
        components: &ComponentInputs,
        task: &DjvuReadTask,
    ) -> Result<DjvuReadReport> {
        match task {
            DjvuReadTask::DocInfo => {
                let source_dpi = self
                    .page_size(host, components, 1)
                    .map(|size| size.dpi)
                    .unwrap_or(DEFAULT_SOURCE_DPI);
                let files = self
                    .doc
                    .files
                    .iter()
                    .map(|file| {
                        Ok(DjvuDocFileReport {
                            id: file.id.clone(),
                            name: file.name.clone(),
                            title: file.title.clone(),
                            kind: file.kind.to_owned(),
                            page_number: file.page_number.map(u32::try_from).transpose()?,
                            size: u64::try_from(file.size)?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(DjvuReadReport::DocInfo(DjvuDocInfoReport {
                    page_count: u32::try_from(self.doc.page_count)?,
                    doc_type: self.doc_type.to_owned(),
                    has_outline: !self.doc.outline.is_empty(),
                    files,
                    source_dpi,
                }))
            }
            DjvuReadTask::PageInfo { page_number } => {
                let page = self.page(host, components, *page_number as usize)?;
                let info = evb_djvu::page_info(page);
                Ok(DjvuReadReport::PageInfo(DjvuPageInfoReport {
                    width: u32::try_from(info.width)?,
                    height: u32::try_from(info.height)?,
                    raw_width: u32::from(info.raw_width),
                    raw_height: u32::from(info.raw_height),
                    dpi: u32::from(info.dpi),
                    rotation: info.rotation,
                    page_type: info.page_type.to_owned(),
                }))
            }
            DjvuReadTask::PageSizes { page_numbers } => {
                let pages: Vec<usize> = match page_numbers {
                    Some(list) => list.iter().map(|&p| p as usize).collect(),
                    None => (1..=self.doc.page_count).collect(),
                };
                let mut sizes = Vec::with_capacity(pages.len());
                for (index, page_number) in pages.iter().copied().enumerate() {
                    if index % 128 == 0 {
                        host.progress(index as u32, pages.len() as u32)?;
                    }
                    sizes.push(self.page_size(host, components, page_number)?);
                }
                Ok(DjvuReadReport::PageSizes(sizes))
            }
            DjvuReadTask::Outline => {
                let raw = convert_bookmarks(&self.doc.outline);
                let serialized_len = serde_json::to_vec(&raw)?.len();
                if serialized_len > MAX_OUTLINE_BYTES {
                    return Err(format!(
                        "DjVu outline metadata exceeded {MAX_OUTLINE_BYTES} bytes"
                    )
                    .into());
                }
                let page_components = build_page_components(&self.doc)?;
                Ok(DjvuReadReport::Outline(DjvuOutlineReport {
                    raw,
                    page_components,
                    page_count: u32::try_from(self.doc.page_count)?,
                }))
            }
            DjvuReadTask::Metadata => {
                let (layout, reads) = (&self.layout, &mut self.component_reads);
                let metadata = self.doc.metadata(|id| {
                    read_component_with(host, components, layout, id).inspect(|_| *reads += 1)
                })?;
                Ok(DjvuReadReport::Metadata(metadata))
            }
            DjvuReadTask::HasText => {
                let total = self.doc.page_count;
                for page_number in 1..=total {
                    host.progress((page_number - 1) as u32, total as u32)?;
                    let page = self.page(host, components, page_number)?;
                    if evb_djvu::page_has_text(page)? {
                        return Ok(DjvuReadReport::HasText(true));
                    }
                }
                Ok(DjvuReadReport::HasText(false))
            }
            DjvuReadTask::PageText {
                page_number,
                include_zones,
            } => {
                let page = self.page(host, components, *page_number as usize)?;
                let limit = if *include_zones { MAX_PAGE_ZONES } else { 0 };
                let extracted = evb_djvu::page_text(page, limit)?;
                let zones = extracted
                    .zones
                    .into_iter()
                    .map(|z| {
                        Ok(DjvuTextZoneReport {
                            kind: z.kind.to_owned(),
                            line_id: u32::try_from(z.line_id)?,
                            xmin: z.xmin,
                            ymin: z.ymin,
                            xmax: z.xmax,
                            ymax: z.ymax,
                            text: z.text,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(DjvuReadReport::PageText(DjvuPageTextReport {
                    text: extracted.text,
                    page_width: u32::from(extracted.page_width),
                    page_height: u32::from(extracted.page_height),
                    zones,
                }))
            }
            DjvuReadTask::RenderPage {
                page_number,
                format,
                mode,
                subsample,
                target_width_px,
                target_height_px,
            } => {
                let page = self.page(host, components, *page_number as usize)?;
                let (native_w, native_h, _) = evb_djvu::dimensions(page);
                let (target_width, target_height) = match (*target_width_px, *target_height_px) {
                    (Some(w), Some(h)) => (Some(w as usize), Some(h as usize)),
                    _ => match subsample.filter(|&s| s > 1) {
                        Some(s) => {
                            let sub = s as usize;
                            (
                                Some(native_w.div_ceil(sub).max(1)),
                                Some(native_h.div_ceil(sub).max(1)),
                            )
                        }
                        None => (None, None),
                    },
                };
                let pixel_format = match format {
                    DjvuRenderFormat::Pbm => PixelFormat::Pbm,
                    DjvuRenderFormat::Pgm | DjvuRenderFormat::Ppm | DjvuRenderFormat::Png => {
                        PixelFormat::Rgb
                    }
                };
                let render_options = RenderOptions {
                    mode: mode.map_or(Mode::Color, Mode::from),
                    pixel_format,
                    target_width,
                    target_height,
                    rect: None,
                };
                let (width, height, present, bytes) = match evb_djvu::render(page, &render_options)?
                {
                    Some(raster) => (raster.width, raster.height, true, raster.bytes),
                    None => (
                        target_width.unwrap_or(native_w),
                        target_height.unwrap_or(native_h),
                        false,
                        Vec::new(),
                    ),
                };
                write_rendered_output(host, *format, width, height, present, &bytes)?;
                Ok(DjvuReadReport::RenderPage(DjvuRenderPageReport {
                    width: u32::try_from(width)?,
                    height: u32::try_from(height)?,
                    present,
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{run as engine_run, Control};
    use serde_json::{json, Value};
    use std::{fs, path::Path};

    fn run_read(inputs: &[&Path], scratch: &Path, options: Value) -> Value {
        let request = json!({
            "inputs": inputs,
            "scratch": scratch,
            "job": { "kind": "djvu-read", "options": options },
        });
        serde_json::to_value(engine_run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        ))
        .unwrap()
    }

    #[test]
    fn a_book_opens_without_a_table_of_contents_longer_than_the_file() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let scratch =
            std::env::temp_dir().join(format!("evb-djvu-contents-test-{}", std::process::id()));
        fs::create_dir_all(&scratch).unwrap();
        let mut book =
            fs::read(root.join("tests/fixtures/djvu/sources/bookmark-component-ids.djvu")).unwrap();
        let contents = book.windows(4).position(|name| name == b"NAVM").unwrap();
        book[contents + 4..contents + 8].copy_from_slice(&0x00ff_ffff_u32.to_be_bytes());
        let path = scratch.join("damaged.djvu");
        fs::write(&path, book).unwrap();
        let read = |op: &str| run_read(&[&path], &scratch, json!({ "task": { "op": op } }));

        let sizes = read("page-sizes");
        assert_eq!(sizes["type"], "result", "{sizes}");
        let info = read("doc-info");
        let info = &info["result"]["report"]["value"];
        assert!(info["pageCount"].as_u64().unwrap() > 1, "{info}");
        assert_eq!(info["hasOutline"], false);
        let sizes = sizes["result"]["report"]["value"].as_array().unwrap();
        assert_eq!(sizes.len() as u64, info["pageCount"].as_u64().unwrap());

        fs::remove_dir_all(&scratch).unwrap();
    }

    #[test]
    fn reads_bundled_indirect_outline_text_and_renders_staged_bytes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let scratch =
            std::env::temp_dir().join(format!("evb-djvu-read-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);

        // Bundled searchable fixture
        let searchable = root.join("tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu");
        let doc_info = run_read(
            &[&searchable],
            &scratch,
            json!({ "task": { "op": "doc-info" } }),
        );
        assert_eq!(doc_info["type"], "result", "{doc_info}");
        assert_eq!(doc_info["result"]["report"]["value"]["pageCount"], 2);
        assert_eq!(doc_info["result"]["report"]["value"]["docType"], "bundled");

        let has_text = run_read(
            &[&searchable],
            &scratch,
            json!({ "task": { "op": "has-text" } }),
        );
        assert_eq!(has_text["result"]["report"]["value"], true);

        let text = run_read(
            &[&searchable],
            &scratch,
            json!({ "task": { "op": "page-text", "pageNumber": 1, "includeZones": true } }),
        );
        assert_eq!(
            text["result"]["report"]["value"]["text"]
                .as_str()
                .unwrap()
                .trim(),
            "djvuwin"
        );

        // Bookmark component IDs fixture
        let bookmarked = root.join("tests/fixtures/djvu/sources/bookmark-component-ids.djvu");
        let outline = run_read(
            &[&bookmarked],
            &scratch,
            json!({ "task": { "op": "outline" } }),
        );
        assert_eq!(outline["type"], "result", "{outline}");
        assert!(!outline["result"]["report"]["value"]["raw"]
            .as_array()
            .unwrap()
            .is_empty());

        // Indirect fixture with component inputs
        let indirect_dir = root.join("tests/fixtures/djvu/sources/indirect");
        let index_path = indirect_dir.join("index.djvu");
        let low_path = indirect_dir.join("low-dpi.djvu");
        let high_path = indirect_dir.join("high-dpi.djvu");
        let indirect_sizes = run_read(
            &[&index_path, &low_path, &high_path],
            &scratch,
            json!({
                "components": ["low-dpi.djvu", "high-dpi.djvu"],
                "task": { "op": "page-sizes" }
            }),
        );
        assert_eq!(indirect_sizes["type"], "result", "{indirect_sizes}");
        assert_eq!(
            indirect_sizes["result"]["report"]["value"],
            json!([
                { "width": 640, "height": 480, "dpi": 72 },
                { "width": 512, "height": 512, "dpi": 300 }
            ])
        );

        // Render PNG and PPM to staged file
        let layered = root.join("tests/fixtures/djvu/sources/layered.djvu");
        let rendered_png = run_read(
            &[&layered],
            &scratch,
            json!({
                "task": {
                    "op": "render-page",
                    "pageNumber": 1,
                    "format": "png",
                    "targetWidthPx": 13,
                    "targetHeightPx": 7
                }
            }),
        );
        assert_eq!(rendered_png["type"], "result", "{rendered_png}");
        assert_eq!(
            rendered_png["result"]["report"]["value"],
            json!({ "width": 13, "height": 7, "present": true })
        );
        let png_bytes =
            fs::read(scratch.join(rendered_png["result"]["output"].as_str().unwrap())).unwrap();
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        // Missing mask renders white fill with present = false
        let photo = root.join("tests/fixtures/djvu/sources/photo-art.djvu");
        let missing_pbm = run_read(
            &[&photo],
            &scratch,
            json!({
                "task": {
                    "op": "render-page",
                    "pageNumber": 1,
                    "format": "pbm",
                    "mode": "mask",
                    "targetWidthPx": 13,
                    "targetHeightPx": 7
                }
            }),
        );
        assert_eq!(missing_pbm["type"], "result", "{missing_pbm}");
        assert_eq!(
            missing_pbm["result"]["report"]["value"],
            json!({ "width": 13, "height": 7, "present": false })
        );
        let pbm_bytes =
            fs::read(scratch.join(missing_pbm["result"]["output"].as_str().unwrap())).unwrap();
        assert_eq!(
            pbm_bytes,
            [b"P4\n13 7\n".as_slice(), &[0u8; 2 * 7]].concat()
        );

        fs::remove_dir_all(&scratch).unwrap();
    }
}
