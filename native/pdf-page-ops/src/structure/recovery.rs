//! Reading an input whose cross-reference data or page tree is damaged.
use super::*;
use lopdf::LoadOptions;
use std::collections::HashSet;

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

/// `bytes` with the unusable terminal pointer hidden. The normal reader still
/// applies structural, object and stream limits, then lopdf reconstructs from
/// object headers and the newest trailer, including incremental data.
pub(super) fn without_index(bytes: &[u8]) -> Vec<u8> {
    let mut copy = bytes.to_vec();
    // A file cut off in transfer ends inside an object, mostly in a stream
    // that no reader can bound. The objects before it are whole.
    if let Some(end) = copy.windows(ENDOBJ.len()).rposition(|w| w == ENDOBJ) {
        let end = end + ENDOBJ.len();
        if !contains(&copy[end..], b"startxref") && !contains(&copy[end..], b"trailer") {
            copy.truncate(end);
        }
    }
    let Some(marker) = copy.windows(9).rposition(|w| w == b"startxref") else {
        return copy;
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
    copy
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
/// whether the tree named a page that is not in the file.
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
                    // A way back to a parent names no page of its own.
                    Object::Reference(_) => continue,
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
            self.missing |= declared.is_ok_and(|declared| declared > count);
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
