//! Use lopdf's object serializer with a streaming xref table. Holding an
//! entire lopdf Document would retain every compressed page until save_to.
use super::{
    layers::{Page, Paint},
    DrawnFont, DrawnText,
};
use crate::{DjVuBookmark, Document, Error, Result};
use lopdf::{dictionary, text_string, Dictionary, Object, ObjectId, Stream, Writer};
use std::{
    collections::BTreeMap,
    io::{self, Write},
};

struct Output<W> {
    sink: W,
    position: u64,
    limit: u64,
}
impl<W: Write> Write for Output<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.limit - self.position {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                Error::OutputTooLarge,
            ));
        }
        let n = self.sink.write(buf)?;
        self.position += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        if matches!(
            error.get_ref().and_then(|e| e.downcast_ref::<Error>()),
            Some(Error::OutputTooLarge)
        ) {
            Self::OutputTooLarge
        } else {
            Self::Io(error)
        }
    }
}

// Keep the same serialized NAVM limit and diagnostic as the viewer. Count
// bytes without allocating a second copy of an untrusted outline.
pub(super) fn check_outline_size(nodes: &[DjVuBookmark]) -> Result<()> {
    let counter = Output {
        sink: io::sink(),
        position: 0,
        limit: 1024 * 1024,
    };
    serde_json::to_writer(counter, nodes)
        .map_err(|_| Error::Invalid("DjVu outline metadata exceeded 1048576 bytes"))
}

pub(super) struct Pdf<W> {
    dst: Output<W>,
    offsets: Vec<u64>,
    pages: Vec<Object>,
    targets: BTreeMap<usize, ObjectId>,
    /// The fonts already written, by key.
    fonts: BTreeMap<Vec<u8>, ObjectId>,
    outline_nodes: usize,
    unresolved: u32,
    title_chars: usize,
}

const PAGES: ObjectId = (1, 0);

fn external_uri(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    if rest.is_empty() || rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    scheme.eq_ignore_ascii_case("mailto")
        || ((scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && rest
                .strip_prefix("//")
                .is_some_and(|host| !host.starts_with(['/', '?', '#']) && !host.is_empty()))
}

impl<W: Write> Pdf<W> {
    pub fn new(sink: W, limit: u64) -> Result<Self> {
        let mut dst = Output {
            sink,
            position: 0,
            limit: limit.min(9_999_999_999),
        };
        dst.write_all(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(Self {
            dst,
            offsets: vec![0, 0],
            pages: Vec::new(),
            targets: BTreeMap::new(),
            fonts: BTreeMap::new(),
            outline_nodes: 0,
            unresolved: 0,
            title_chars: 0,
        })
    }

    fn reserve(&mut self) -> ObjectId {
        let id = self.offsets.len() as u32;
        self.offsets.push(0);
        (id, 0)
    }

    fn put(&mut self, id: ObjectId, value: impl Into<Object>) -> Result<()> {
        self.offsets[id.0 as usize] = self.dst.position;
        writeln!(self.dst, "{} 0 obj", id.0)?;
        Writer::write_object(&mut self.dst, &value.into())?;
        self.dst.write_all(b"\nendobj\n")?;
        Ok(())
    }

    fn add(&mut self, value: impl Into<Object>) -> Result<ObjectId> {
        let id = self.reserve();
        self.put(id, value)?;
        Ok(id)
    }

    fn font(&mut self, font: DrawnFont) -> Result<ObjectId> {
        if let Some(&id) = self.fonts.get(&font.key) {
            return Ok(id);
        }
        let objects = font.objects.objects;
        let ids: BTreeMap<_, _> = objects.keys().map(|&id| (id, self.reserve())).collect();
        for (id, mut object) in objects {
            relink(&mut object, &ids);
            self.put(ids[&id], object)?;
        }
        let root = *ids
            .get(&font.root)
            .ok_or(Error::Invalid("Missing text font"))?;
        self.fonts.insert(font.key, root);
        Ok(root)
    }

    pub fn page(&mut self, number: usize, page: Page, text: Option<DrawnText>) -> Result<()> {
        let [w, h] = page.points;
        let mut images = Dictionary::new();
        let mut content = format!("q\n{w} 0 0 {h} 0 0 cm\n0 g\n");
        for (index, image) in page.images.into_iter().enumerate() {
            let mut dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => image.width,
                "Height" => image.height,
            };
            let name = if let Paint::Ink(color, [a, d, e, f]) = image.paint {
                dict.set("Filter", "JBIG2Decode");
                dict.set("ImageMask", true);
                dict.set("BitsPerComponent", 1);
                if color != [0; 3] {
                    let [r, g, b] = color.map(|v| f64::from(v) / 255.);
                    let name = format!("S{index}");
                    content.push_str(&format!("q {a:.10} 0 0 {d:.10} {e:.10} {f:.10} cm {r:.6} {g:.6} {b:.6} rg /{name} Do Q\n"));
                    images.set(name.into_bytes(), self.add(Stream::new(dict, image.bytes))?);
                    continue;
                }
                "Mask"
            } else {
                dict.set("Filter", "DCTDecode");
                dict.set("ColorSpace", "DeviceRGB");
                dict.set("BitsPerComponent", 8);
                "Photo"
            };
            images.set(name, self.add(Stream::new(dict, image.bytes))?);
            content.push_str(&format!("/{name} Do\n"));
        }
        content.push_str("Q\n");
        let mut resources = dictionary! { "XObject" => images };
        let image = self.add(Stream::new(Dictionary::new(), content.into_bytes()))?;
        let mut contents = Object::Reference(image);
        // The text comes first, as in the pages the engine recognizes. It is invisible either way.
        if let Some(text) = text {
            let mut fonts = Dictionary::new();
            for mut font in text.fonts {
                let name = std::mem::take(&mut font.name);
                fonts.set(name, self.font(font)?);
            }
            resources.set("Font", fonts);
            let mut stream = Stream::new(Dictionary::new(), text.content);
            // Failure leaves the stream as it was.
            let _ = stream.compress();
            contents = vec![Object::Reference(self.add(stream)?), contents].into();
        }
        let id = self.add(dictionary! {
            "Type" => "Page",
            "Parent" => PAGES,
            "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
            "Resources" => resources,
            "Contents" => contents,
        })?;
        self.pages.push(id.into());
        self.targets.insert(number, id);
        Ok(())
    }

    fn outline(
        &mut self,
        parent: ObjectId,
        dict: &mut Dictionary,
        nodes: &[DjVuBookmark],
        components: &BTreeMap<&str, usize>,
        depth: u32,
    ) -> Result<usize> {
        if nodes.is_empty() {
            return Ok(0);
        }
        // Match the viewer's outline budget, including JS UTF-16 string lengths.
        self.outline_nodes += nodes.len();
        if depth > 64 || self.outline_nodes > 10_000 {
            return Err(Error::Invalid("DjVu outline hierarchy exceeds limit"));
        }
        let ids: Vec<_> = nodes.iter().map(|_| self.reserve()).collect();
        let mut count = nodes.len();
        for (i, node) in nodes.iter().enumerate() {
            self.title_chars += node.title.encode_utf16().count();
            if self.title_chars > 1_000_000 {
                return Err(Error::Invalid("DjVu outline text exceeds limit"));
            }
            let mut item = dictionary! {
                "Parent" => parent,
                "Title" => text_string(&node.title),
            };
            if i > 0 {
                item.set("Prev", ids[i - 1]);
            }
            if let Some(&next) = ids.get(i + 1) {
                item.set("Next", next);
            }
            let number = node.url.strip_prefix('#').and_then(|s| {
                components.get(s).copied().or_else(|| {
                    if s.bytes().all(|b| b.is_ascii_digit()) {
                        s.parse::<usize>().ok()
                    } else {
                        None
                    }
                })
            });
            if let Some(&target) = number.and_then(|n| self.targets.get(&n)) {
                item.set("Dest", vec![Object::Reference(target), "Fit".into()]);
            } else if external_uri(&node.url) {
                item.set("A", dictionary! { "S" => "URI", "URI" => Object::string_literal(node.url.as_bytes()) });
            } else if !node.url.is_empty() {
                self.unresolved += 1;
            }
            count += self.outline(ids[i], &mut item, &node.children, components, depth + 1)?;
            self.put(ids[i], item)?;
        }
        dict.set("First", ids[0]);
        dict.set("Last", ids[ids.len() - 1]);
        dict.set("Count", count as i64);
        Ok(count)
    }

    pub fn finish(
        mut self,
        doc: &Document,
        metadata: &BTreeMap<String, String>,
        bookmarks: bool,
    ) -> Result<u32> {
        let pages = std::mem::take(&mut self.pages);
        self.put(
            PAGES,
            dictionary! { "Type" => "Pages", "Count" => pages.len() as i64, "Kids" => pages },
        )?;
        let mut catalog = dictionary! { "Type" => "Catalog", "Pages" => PAGES };
        if bookmarks && !doc.outline.is_empty() {
            let mut components = BTreeMap::new();
            for file in &doc.files {
                if let Some(n) = file.page_number {
                    components.insert(file.id.as_str(), n);
                    if !file.name.is_empty() {
                        components.entry(file.name.as_str()).or_insert(n);
                    }
                }
            }
            let id = self.reserve();
            let mut outlines = dictionary! { "Type" => "Outlines" };
            self.outline(id, &mut outlines, &doc.outline, &components, 1)?;
            self.put(id, outlines)?;
            catalog.set("Outlines", id);
        }
        let root = self.add(catalog)?;
        let mut info = Dictionary::new();
        for (key, value) in metadata {
            if !key.is_empty() && key.len() <= 127 {
                info.set(key.as_bytes(), text_string(value));
            }
        }
        let find_metadata = |target: &str| {
            metadata.get(target).or_else(|| {
                metadata
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(target))
                    .map(|(_, value)| value)
            })
        };
        for (pdf_key, value) in [
            ("Title", find_metadata("Title")),
            ("Author", find_metadata("Author")),
            (
                "Subject",
                find_metadata("Subject").or_else(|| find_metadata("Description")),
            ),
            (
                "Keywords",
                find_metadata("Keywords").or_else(|| find_metadata("Keyword")),
            ),
            ("Creator", find_metadata("Creator")),
        ] {
            if let Some(value) = value {
                info.set(pdf_key, text_string(value));
            }
        }
        info.set("Producer", text_string("EVB Viewer"));
        let info = self.add(info)?;
        let xref = self.dst.position;
        let size = self.offsets.len();
        writeln!(self.dst, "xref\n0 {size}\n0000000000 65535 f ")?;
        for &offset in &self.offsets[1..] {
            writeln!(self.dst, "{offset:010} 00000 n ")?;
        }
        self.dst.write_all(b"trailer\n")?;
        Writer::write_object(
            &mut self.dst,
            &dictionary! { "Root" => root, "Info" => info, "Size" => size as i64 }.into(),
        )?;
        writeln!(self.dst, "\nstartxref\n{xref}\n%%EOF")?;
        self.dst.flush()?;
        Ok(self.unresolved)
    }
}

/// Moves an object's references to the numbers its document has here.
fn relink(object: &mut Object, ids: &BTreeMap<ObjectId, ObjectId>) {
    match object {
        Object::Reference(id) => {
            if let Some(&moved) = ids.get(id) {
                *id = moved;
            }
        }
        Object::Array(items) => items.iter_mut().for_each(|item| relink(item, ids)),
        Object::Dictionary(dict) => dict.iter_mut().for_each(|(_, item)| relink(item, ids)),
        Object::Stream(stream) => stream
            .dict
            .iter_mut()
            .for_each(|(_, item)| relink(item, ids)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_serialized_outline_is_a_metadata_error_not_a_pdf_size_retry() {
        let nodes = [DjVuBookmark {
            title: "Հ".repeat(524_288),
            url: "#1".into(),
            children: Vec::new(),
        }];
        assert!(matches!(
            check_outline_size(&nodes),
            Err(Error::Invalid(
                "DjVu outline metadata exceeded 1048576 bytes"
            ))
        ));
    }
}
