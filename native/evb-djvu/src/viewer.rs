use crate::{
    render,
    render::{dimensions, mask_bytes},
    DjVuPage, Document, Error, RenderOptions, Result,
};
use djvu_rs::{TextZone, TextZoneKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    pub width: usize,
    pub height: usize,
    pub raw_width: u16,
    pub raw_height: u16,
    pub rotation: u16,
    pub dpi: u16,
    pub page_type: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextZoneInfo {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub line_id: usize,
    pub text: String,
    pub xmin: i64,
    pub ymin: i64,
    pub xmax: i64,
    pub ymax: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageText {
    pub text: String,
    pub page_width: u16,
    pub page_height: u16,
    pub zones: Vec<TextZoneInfo>,
}

#[derive(Deserialize)]
struct Request {
    handle: u32,
    #[serde(flatten)]
    op: Command,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Command {
    Open,
    Close,
    Clear,
    Provide { name: String },
    Info,
    Outline,
    Metadata,
    Page { page: usize },
    Structure { page: usize },
    HasText { page: usize },
    Text { page: usize, limit: usize },
    Render { page: usize, options: RenderOptions },
}
#[derive(Default)]
pub struct Session {
    docs: BTreeMap<u32, OpenDocument>,
}
struct OpenDocument {
    input_bytes: usize,
    doc: Document,
    pending: BTreeMap<String, Vec<u8>>,
}

fn layer(p: &DjVuPage, ids: &[&[u8; 4]]) -> Option<Value> {
    let id = ids.iter().find(|id| p.raw_chunk(id).is_some())?;
    let chunks = p.all_chunks(id);
    let bytes: usize = chunks.iter().map(|b| b.len()).sum();
    let wh = if &id[2..] == b"44" {
        chunks.first()?.get(4..8).map(|b| {
            (
                u16::from_be_bytes([b[0], b[1]]),
                u16::from_be_bytes([b[2], b[3]]),
            )
        })
    } else {
        None
    };
    Some(json!({
        "present": true, "kind": String::from_utf8_lossy(*id), "bytes": bytes,
        "width": wh.map(|v| v.0), "height": wh.map(|v| v.1),
    }))
}

fn text_layer(page: &DjVuPage) -> Result<Option<std::sync::Arc<djvu_rs::TextLayer>>> {
    fn validate(nodes: &[TextZone], parent: Option<TextZoneKind>) -> Result<()> {
        for node in nodes {
            if parent.is_some_and(|p| p as u8 >= node.kind as u8) {
                return Err(Error::Invalid("corrupt_text: invalid DjVu zone hierarchy"));
            }
            validate(&node.children, Some(node.kind))?;
        }
        Ok(())
    }
    let layer = page.text_layer_shared()?;
    if let Some(l) = &layer {
        validate(&l.zones, None)?;
    }
    Ok(layer)
}

fn zones(
    nodes: &[TextZone],
    height: u32,
    line: &mut usize,
    limit: usize,
    out: &mut Vec<TextZoneInfo>,
) {
    use TextZoneKind::*;
    for node in nodes {
        if out.len() >= limit {
            break;
        }
        if node.kind == Line {
            *line += 1;
        }
        if !node.children.is_empty() && node.kind != Word {
            zones(&node.children, height, line, limit, out);
            continue;
        }
        let kind = match node.kind {
            Page => "page",
            Column => "column",
            Region => "region",
            Para => "paragraph",
            Line => "line",
            Word => "word",
            Character => "char",
        };
        let text = node
            .text
            .trim_end_matches([' ', '\n', '\r', '\x0b', '\x1d', '\x1f']);
        if text.is_empty() {
            continue;
        }
        let r = &node.rect;
        let ymax = i64::from(height) - i64::from(r.y);
        out.push(TextZoneInfo {
            kind,
            line_id: *line,
            text: text.to_owned(),
            xmin: i64::from(r.x),
            ymin: ymax - i64::from(r.height),
            xmax: i64::from(r.x) + i64::from(r.width),
            ymax,
        });
    }
}

pub fn page_info(page: &DjVuPage) -> PageInfo {
    let (width, height, rotation) = dimensions(page);
    let bg = layer(page, &[b"BG44", b"BGjp", b"BG2k"]);
    let fg = layer(page, &[b"FG44", b"FGjp", b"FGbz", b"FG2k"]);
    let mask = mask_bytes(page);
    let page_type = match (mask.is_some(), bg.is_some(), fg.is_some()) {
        (true, false, false) => "bitonal",
        (true, _, _) => "compound",
        (false, true, _) => "photo",
        _ => "unknown",
    };
    PageInfo {
        width,
        height,
        raw_width: page.width(),
        raw_height: page.height(),
        rotation,
        dpi: page.dpi(),
        page_type,
    }
}

pub fn page_has_text(page: &DjVuPage) -> Result<bool> {
    Ok(text_layer(page)?.is_some_and(|l| !l.text.trim().is_empty()))
}

pub fn page_text(page: &DjVuPage, limit: usize) -> Result<PageText> {
    let layer = text_layer(page)?;
    let mut output = Vec::new();
    if let Some(layer) = &layer {
        zones(
            &layer.zones,
            page.height().into(),
            &mut 0,
            limit.min(200_000),
            &mut output,
        );
    }
    Ok(PageText {
        text: layer.as_ref().map_or_else(String::new, |l| l.text.clone()),
        page_width: page.width(),
        page_height: page.height(),
        zones: output,
    })
}

impl OpenDocument {
    fn run(&mut self, cmd: Command) -> Result<Vec<u8>> {
        let doc = &mut self.doc;
        let read = |id: &str| {
            self.pending
                .get(id)
                .cloned()
                .ok_or_else(|| Error::Missing(id.to_owned()))
        };
        let value = match cmd {
            Command::Info => {
                json!({
                    "pageCount": doc.page_count, "files": doc.files,
                    "docType": doc.doc_type, "hasOutline": !doc.outline.is_empty(),
                })
            }
            Command::Outline => {
                crate::validate_outline(&doc.outline)?;
                return Ok(serde_json::to_vec(&doc.outline)?);
            }
            Command::Metadata => json!(doc.metadata(read)?),
            Command::Page { page } => {
                let p = doc.page(page, read)?;
                return Ok(serde_json::to_vec(&page_info(p))?);
            }
            Command::Structure { page } => {
                let size = doc.page_file(page).map(|file| file.size);
                let p = doc.page(page, read)?;
                let (w, h, rotation) = dimensions(p);
                let bg = layer(p, &[b"BG44", b"BGjp", b"BG2k"]);
                let fg = layer(p, &[b"FG44", b"FGjp", b"FGbz", b"FG2k"]);
                let mask = mask_bytes(p);
                json!({
                    "pageNumber": page, "pageBytes": size.unwrap_or(self.input_bytes),
                    "rotation": rotation, "info": {"width": w, "height": h, "dpi": p.dpi()},
                    "hasMask": mask.is_some(), "maskBytes": mask,
                    "background": bg, "foreground": fg,
                })
            }
            Command::HasText { page } => {
                json!(page_has_text(doc.page(page, read)?)?)
            }
            Command::Text { page, limit } => {
                return Ok(serde_json::to_vec(&page_text(
                    doc.page(page, read)?,
                    limit,
                )?)?);
            }
            Command::Render { page, options } => {
                let p = doc.page(page, read)?;
                let (w, h, _) = dimensions(p);
                let (mut bytes, w, h, present) = match render(p, &options)? {
                    Some(r) => (r.bytes, r.width, r.height, true),
                    None => (
                        vec![],
                        options.target_width.unwrap_or(w),
                        options.target_height.unwrap_or(h),
                        false,
                    ),
                };
                // Trailer keeps the pixels at offset zero, suitable for transfer to the UI.
                bytes.reserve_exact(9);
                bytes.extend_from_slice(&(w as u32).to_le_bytes());
                bytes.extend_from_slice(&(h as u32).to_le_bytes());
                bytes.push(u8::from(present));
                return Ok(bytes);
            }
            Command::Clear => {
                doc.clear();
                Value::Null
            }
            _ => return Err(Error::Invalid("Invalid DjVu session command")),
        };
        Ok(serde_json::to_vec(&value)?)
    }
}

impl Session {
    /// A JSON command, newline, then optional binary document or component.
    /// JSON and raster responses never end in '?', reserved for lazy reads.
    pub fn request(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        let end = request
            .iter()
            .position(|&v| v == b'\n')
            .ok_or(Error::Invalid("Missing DjVu header"))?;
        let Request { handle, op } = serde_json::from_slice(&request[..end])?;
        let bytes = &request[end + 1..];
        if bytes.len() > 64 * 1024 * 1024 {
            return Err(Error::Invalid("DjVu input exceeds limit"));
        }
        match op {
            Command::Open => {
                self.docs.insert(
                    handle,
                    OpenDocument {
                        doc: Document::open(bytes)?,
                        pending: BTreeMap::new(),
                        input_bytes: bytes.len(),
                    },
                );
            }
            Command::Close => {
                self.docs.remove(&handle);
            }
            cmd => {
                let entry = self
                    .docs
                    .get_mut(&handle)
                    .ok_or(Error::Invalid("Closed DjVu document"))?;
                if let Command::Provide { name } = cmd {
                    if entry.pending.values().map(Vec::len).sum::<usize>() + bytes.len()
                        > 128 * 1024 * 1024
                    {
                        return Err(Error::Invalid("DjVu page dependencies exceed limit"));
                    }
                    entry.pending.insert(name, bytes.to_vec());
                } else {
                    let result = entry.run(cmd);
                    if let Err(Error::Missing(mut name)) = result {
                        name.push('?');
                        return Ok(name.into_bytes());
                    }
                    entry.pending.clear();
                    return result;
                }
            }
        }
        Ok(b"null".to_vec())
    }
}
