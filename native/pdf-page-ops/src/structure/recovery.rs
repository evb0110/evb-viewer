//! Reading an input whose cross-reference data or page tree is damaged.
use super::*;
use lopdf::{LoadOptions, ObjectStream};
use std::collections::{HashMap, HashSet};

const ENDOBJ: &[u8] = b"endobj";

fn contains(bytes: &[u8], word: &[u8]) -> bool {
    bytes.windows(word.len()).any(|window| window == word)
}

/// Whether `bytes` end before the file did: past its last whole object a file
/// has its index or trailer, and never the start of another object.
pub(super) fn is_cut_off(bytes: &[u8]) -> bool {
    let end = bytes
        .windows(ENDOBJ.len())
        .rposition(|w| w == ENDOBJ)
        .map_or(0, |at| at + ENDOBJ.len());
    let tail = &bytes[end..];
    contains(tail, b" obj") || !(contains(tail, b"xref") || contains(tail, b"trailer"))
}

/// The last definition of every object number in `bytes`, by its offset from
/// the PDF header, if all of the file is accounted for: from the header to a
/// final `%%EOF` there is nothing but whole objects, cross-reference sections
/// and comments. `None` leaves open what the rest was. Stream data that looks
/// like an object does so too, which only costs the reader a new file name.
fn whole_objects(bytes: &[u8]) -> Option<HashMap<u32, (usize, u16)>> {
    let file = &bytes[bytes.windows(5).position(|w| w == b"%PDF-")?..];
    let find = |from: usize, word: &[u8]| {
        let at = file[from..].windows(word.len()).position(|w| w == word)?;
        Some(from + at)
    };
    let mut objects = HashMap::new();
    let mut at = 0;
    let mut ended = false;
    loop {
        // A run of zeros is white space to a reader, and what a lost block reads as.
        at += file[at..]
            .iter()
            .take_while(|byte| byte.is_ascii_whitespace())
            .count();
        let rest = &file[at..];
        if rest.is_empty() {
            return ended.then_some(objects);
        }
        ended = rest.starts_with(b"%%EOF");
        if rest[0] == b'%' {
            at += rest
                .iter()
                .take_while(|byte| !matches!(byte, b'\r' | b'\n'))
                .count();
        } else if rest.starts_with(b"xref") || rest.starts_with(b"trailer") {
            let end = find(at, b"startxref")?;
            if has_object_header(&file[at..end]) {
                return None;
            }
            at = end;
        } else if let Some(number) = rest.strip_prefix(b"startxref") {
            let number = number.trim_ascii_start();
            at = file.len() - number.len();
            at += number
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
        } else {
            let ((number, generation), body) = object_header(rest)?;
            let end = find(at + body, ENDOBJ)?;
            // Two headers in one object: the end of the first is lost.
            if has_object_header(&file[at + body..end]) {
                return None;
            }
            objects.insert(number, (at, generation));
            at = end + ENDOBJ.len();
        }
    }
}

/// The id in the object header that starts `bytes`, and where its body starts.
fn object_header(bytes: &[u8]) -> Option<(ObjectId, usize)> {
    let number = |bytes: &[u8]| {
        let digits = bytes
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let blanks = bytes[digits..]
            .iter()
            .take_while(|byte| byte.is_ascii_whitespace())
            .count();
        let number = std::str::from_utf8(&bytes[..digits])
            .ok()?
            .parse::<u32>()
            .ok()?;
        (blanks > 0).then_some((number, digits + blanks))
    };
    let (object, first) = number(bytes)?;
    let (generation, second) = number(&bytes[first..])?;
    let body = first + second;
    bytes[body..]
        .starts_with(b"obj")
        .then_some(((object, u16::try_from(generation).ok()?), body + 3))
}

fn has_object_header(bytes: &[u8]) -> bool {
    bytes.windows(4).enumerate().any(|(at, word)| {
        word[0].is_ascii_whitespace()
            && &word[1..] == b"obj"
            && bytes[..at]
                .trim_ascii_end()
                .last()
                .is_some_and(u8::is_ascii_digit)
    })
}

/// Whether nothing of a file that a repair read is lost: every object in
/// `bytes` was read, in its last version; no object names one that is not
/// there; and the one page tree has every page object. What the repair cannot
/// account for may be a page.
pub(super) fn is_all_there(bytes: &[u8], doc: &Document, pages: &[ObjectId]) -> bool {
    let Some(objects) = whole_objects(bytes) else {
        return false;
    };
    let every_object_read = objects.iter().all(|(&number, &(at, generation))| {
        doc.objects.contains_key(&(number, generation))
            && matches!(
                doc.reference_table.get(number),
                Some(&XrefEntry::Normal { offset, generation: read })
                    if offset as usize == at && read == generation
            )
    });
    let mut packed = HashSet::new();
    every_object_read
        && doc.objects.values().all(|object| {
            packed_objects_read(doc, object, &objects, &mut packed)
                && names_only_present(doc, object)
        })
        && has_every_page(doc, pages)
}

/// Whether the members of an object stream were all read. One that is also
/// defined elsewhere may have been read in an older version.
fn packed_objects_read(
    doc: &Document,
    object: &Object,
    objects: &HashMap<u32, (usize, u16)>,
    packed: &mut HashSet<ObjectId>,
) -> bool {
    let Object::Stream(stream) = object else {
        return true;
    };
    if !stream.dict.has_type(b"ObjStm") {
        return true;
    }
    let count = stream.dict.get_deref(b"N", doc).and_then(Object::as_i64);
    let members = ObjectStream::new_with_limit(stream, Some(MAX_DECOMPRESSED_PDF_STREAM_BYTES));
    let (Ok(count), Ok(members)) = (count, members) else {
        return false;
    };
    usize::try_from(count) == Ok(members.objects.len())
        && members.objects.keys().all(|id| {
            doc.objects.contains_key(id) && !objects.contains_key(&id.0) && packed.insert(*id)
        })
}

fn names_only_present(doc: &Document, object: &Object) -> bool {
    let entries = |dict: &Dictionary| dict.iter().all(|(_, value)| names_only_present(doc, value));
    match object {
        Object::Reference(id) => doc.objects.contains_key(id),
        Object::Array(items) => items.iter().all(|item| names_only_present(doc, item)),
        Object::Dictionary(dict) => entries(dict),
        Object::Stream(stream) => entries(&stream.dict),
        _ => true,
    }
}

/// A page outside the tree, or a second catalog, tells of another version of
/// the document than the one that was read.
fn has_every_page(doc: &Document, pages: &[ObjectId]) -> bool {
    let pages: HashSet<_> = pages.iter().collect();
    let mut catalogs = 0;
    doc.objects.iter().all(|(id, object)| {
        let Object::Dictionary(dict) = object else {
            return true;
        };
        catalogs += usize::from(dict.has_type(b"Catalog"));
        catalogs <= 1 && (!dict.has_type(b"Page") || pages.contains(id))
    })
}

/// If `bytes` looks like a PDF that lost its `%PDF-` header line, prepend one
/// and hide the now-shifted cross-reference pointer so repair rebuilds every
/// offset.
pub(super) fn restore_header(bytes: &mut Vec<u8>) -> Result<bool> {
    let head = &bytes[..bytes.len().min(1024)];
    let looks_headerless = !contains(head, b"%PDF-")
        && bytes.trim_ascii_end().ends_with(b"%%EOF")
        && head
            .split(|c| matches!(c, b'\r' | b'\n'))
            .map(<[u8]>::trim_ascii_start)
            .find(|line| !line.is_empty() && !line.starts_with(b"%"))
            .and_then(object_header)
            .is_some();
    if !looks_headerless {
        return Ok(false);
    }
    const HEADER: &[u8] = b"%PDF-1.7\n";
    ensure_eager_len(bytes.len().saturating_add(HEADER.len()) as u64)?;
    bytes
        .try_reserve_exact(HEADER.len())
        .map_err(|error| domain_error(NativeErrorCode::TooLarge, error.to_string()))?;
    bytes.splice(..0, HEADER.iter().copied());
    strip_index(bytes);
    Ok(true)
}

/// `bytes` with the unusable terminal pointer hidden. The normal reader still
/// applies structural, object and stream limits, then lopdf reconstructs from
/// object headers and the newest trailer, including incremental data.
pub(super) fn without_index(bytes: &[u8]) -> Vec<u8> {
    let mut copy = bytes.to_vec();
    strip_index(&mut copy);
    copy
}

fn strip_index(copy: &mut Vec<u8>) {
    // A file cut off in transfer ends inside an object, mostly in a stream
    // that no reader can bound. The objects before it are whole.
    if let Some(end) = copy.windows(ENDOBJ.len()).rposition(|w| w == ENDOBJ) {
        let end = end + ENDOBJ.len();
        if !contains(&copy[end..], b"startxref") && !contains(&copy[end..], b"trailer") {
            copy.truncate(end);
        }
    }
    let Some(marker) = copy.windows(9).rposition(|w| w == b"startxref") else {
        return;
    };
    copy[marker] = b'%';
    // A linearized PDF also has a first-page trailer with a dummy
    // startxref of zero. It cannot serve as a previous revision.
    if contains(&copy[..marker.min(1024)], b"/Linearized") {
        if let Some(first) = copy[..marker].windows(9).position(|w| w == b"startxref") {
            if copy[first + 9..]
                .trim_ascii_start()
                .strip_prefix(b"0")
                .is_some_and(|tail| tail.trim_ascii_start().starts_with(b"%%EOF"))
            {
                copy[first] = b'%';
            }
        }
    }
}

/// Loads `bytes` within the limits of `load_pdf_bytes`, whatever the state of
/// the page tree, for `mend_page_tree` to look at.
pub(super) fn load_with_any_page_tree(bytes: &[u8]) -> Result<Document> {
    preflight_pdf_object_graph(bytes, MAX_ENCODED_PDF_BYTES, MAX_PDF_OBJECTS)?;
    let options = LoadOptions::with_max_decompressed_size(MAX_DECOMPRESSED_PDF_STREAM_BYTES);
    let doc = Document::load_mem_with_options(bytes, options)
        .map_err(|error| domain_error(NativeErrorCode::CorruptXref, error.to_string()))?;
    if doc.objects.len() > MAX_PDF_OBJECTS {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("PDF exceeds the {MAX_PDF_OBJECTS}-object admission ceiling"),
        ));
    }
    Ok(doc)
}

/// Makes the page tree name exactly the pages that are in the file: a kid that
/// is not there or leads back to its own parent is left out, one listed twice is
/// there twice, and `/Count`, `/Type` and `/Parent` follow the kids. Returns
/// whether the tree was in doubt about its pages: a kid was left out, or a
/// `/Count` is not the number of pages found.
pub(super) fn mend_page_tree(doc: &mut Document) -> Result<bool> {
    let root = doc.catalog()?.get(b"Pages")?.as_reference()?;
    let mut mending = Mending {
        doc,
        placed: HashSet::new(),
        visits: 0,
        missing: false,
    };
    mending.place(root, &mut Vec::new())?;
    Ok(mending.missing)
}

struct Mending<'a> {
    doc: &'a mut Document,
    placed: HashSet<ObjectId>,
    visits: usize,
    missing: bool,
}

impl Mending<'_> {
    /// Places the node or page `id` below `parents` and returns where, with its
    /// page count.
    fn place(
        &mut self,
        id: ObjectId,
        parents: &mut Vec<ObjectId>,
    ) -> Result<Option<(ObjectId, i64)>> {
        // Branches that share a node multiply, so every visit counts.
        self.visits += 1;
        check_page_count_ceiling(self.visits)?;
        if parents.len() >= PAGE_TREE_DEPTH_LIMIT {
            return Err("PDF page tree exceeded the structural depth limit".into());
        }
        let Ok(dict) = self.doc.get_dictionary(id) else {
            self.missing = true;
            return Ok(None);
        };
        let mut dict = dict.clone();
        let kids = dict
            .get_deref(b"Kids", self.doc)
            .and_then(Object::as_array)
            .cloned();
        // A node without its kids can still hold the MediaBox they inherited.
        let is_page = match dict.get(b"Type").and_then(Object::as_name) {
            Ok(b"Page") => true,
            Ok(b"Pages") => dict.has(b"Contents"),
            _ => dict.has(b"Contents") || dict.has(b"MediaBox"),
        };
        if kids.is_err() && !is_page {
            self.missing = true;
            return Ok(None);
        }
        let place = if self.placed.insert(id) {
            id
        } else {
            self.doc.new_object_id()
        };
        let mut count = 1;
        if let Ok(kids) = kids {
            count = 0;
            let mut found = Vec::new();
            parents.push(id);
            for kid in kids {
                let kid = match kid {
                    Object::Reference(kid) if !parents.contains(&kid) => kid,
                    Object::Dictionary(_) => self.doc.add_object(kid),
                    // Also a way back to a parent, which stands where a page was named.
                    _ => {
                        self.missing = true;
                        continue;
                    }
                };
                if let Some((kid, pages)) = self.place(kid, parents)? {
                    self.doc.get_dictionary_mut(kid)?.set("Parent", place);
                    found.push(Object::Reference(kid));
                    count += pages;
                }
            }
            parents.pop();
            let declared = dict.get_deref(b"Count", self.doc).and_then(Object::as_i64);
            self.missing |= !declared.is_ok_and(|declared| declared == count);
            dict.set("Type", "Pages");
            dict.set("Kids", found);
            dict.set("Count", count);
        } else {
            dict.set("Type", "Page");
        }
        self.doc.objects.insert(place, Object::Dictionary(dict));
        Ok(Some((place, count)))
    }
}
