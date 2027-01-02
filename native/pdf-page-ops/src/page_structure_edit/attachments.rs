use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::annotation_parse::{annotation_subtype_name, for_each_tolerant_page, TolerantPageSlot};
use crate::internal_destinations::walk_name_tree;
#[cfg(not(target_family = "wasm"))]
use crate::terminal_xref::ByteSourceReadSeek;
#[cfg(not(target_family = "wasm"))]
use std::io::{self, Read};

/// A name tree entry: the name and its file specification.
type Entry<'a> = (&'a Object, &'a Object);
type AssociatedFile<'a> = (Option<ObjectId>, &'a Object);

/// Adds the files attached to the other inputs to the output's /EmbeddedFiles, which holds those
/// of the first. A later file whose name is taken becomes `name (2)`. Returns the inputs whose
/// list is damaged; the files that can still be read there are kept.
pub(super) fn merge_attachments(
    clone_context: &mut PageCloneContext,
    contributing: &[usize],
    catalog: &mut Dictionary,
) -> Result<Vec<usize>> {
    let mut damaged = Vec::new();
    let mut associated = Vec::new();
    let mut added_names = false;
    let mut merged: Vec<(Object, Object)> = Vec::new();
    let mut keys = HashMap::new();
    let mut shown = HashMap::new();
    for &source_index in contributing {
        let source = clone_context.sources[source_index];
        let (entries, files, whole) = attached_files(source, &[], |_| {}, |_| true)?;
        added_names |= source_index != 0 && !entries.is_empty();
        let mut listed = HashMap::new();
        for (key, original) in entries {
            let mut key = key.clone();
            let mut file = clone_context.clone_object_references(source_index, original.clone())?;
            let unique_key = unique_file_name(&mut keys, &text(&key));
            let specification = deref_local(&clone_context.target, &file)
                .and_then(|file| file.as_dict().ok())
                .cloned()
                .unwrap_or_default();
            let unique_shown = shown_name(&clone_context.target, &specification)
                .and_then(|name| unique_file_name(&mut shown, &name));
            // The first input keeps its names.
            if source_index > 0 {
                if let Some(name) = unique_key {
                    key = lopdf::text_string(&name);
                }
                if let Some(name) = unique_shown {
                    // An annotation may show the same specification: it keeps its own name.
                    let mut renamed = specification;
                    for entry in [b"F".as_slice(), b"UF"] {
                        if renamed.has(entry) {
                            renamed.set(entry, lopdf::text_string(&name));
                        }
                    }
                    file = Object::Reference(clone_context.target.add_object(renamed));
                }
            }
            if let Ok(id) = original.as_reference() {
                listed.entry(id).or_insert_with(|| file.clone());
            }
            merged.push((key, file));
        }
        // A catalog can associate a file with the whole document (e.g. invoice XML).
        // Use the same specification as the name tree, even after a rename.
        for (_, file) in files {
            let copy = file.as_reference().ok().and_then(|id| listed.get(&id));
            associated.push(match copy {
                Some(copy) => copy.clone(),
                None => clone_context.clone_object_references(source_index, file.clone())?,
            });
        }
        if !whole {
            damaged.push(source_index);
        }
    }
    if !associated.is_empty() {
        catalog.set("AF", associated);
    }
    // Without named files to add, the first input's tree stays as it is.
    if !added_names {
        return Ok(damaged);
    }
    merged.sort_by(|(left, _), (right, _)| left.as_str().ok().cmp(&right.as_str().ok()));
    set_files(catalog, merged);
    Ok(damaged)
}

fn set_files(catalog: &mut Dictionary, entries: Vec<(Object, Object)>) {
    let pairs: Vec<_> = entries.into_iter().flat_map(|(k, f)| [k, f]).collect();
    let mut names = catalog
        .remove(b"Names")
        .and_then(|n| n.as_dict().ok().cloned())
        .unwrap_or_default();
    names.set("EmbeddedFiles", dictionary! { "Names" => pairs });
    catalog.set("Names", names);
}

/// Collect valid named and associated specifications without reading their streams.
fn attached_files<'a>(
    source: &'a Document,
    pages: &[(ObjectId, ObjectId)],
    mut lost: impl FnMut(String),
    mut admit: impl FnMut(HashSet<ObjectId>) -> bool,
) -> Result<(Vec<Entry<'a>>, Vec<AssociatedFile<'a>>, bool)> {
    let mut entries = Vec::new();
    let mut associated = Vec::new();
    let mut whole = true;
    let mut work = MAX_COLLECTION_ITEMS;
    let mut keep = |file| file_objects(source, file, &mut work).is_some_and(&mut admit);
    let catalog = source.catalog()?;
    let owners = pages
        .iter()
        .map(|&(id, output)| Ok((Some(output), source.get_dictionary(id)?)));
    for owner in std::iter::once(Ok::<_, lopdf::Error>((None, catalog))).chain(owners) {
        let (page, dict) = owner?;
        let files = dict.get(b"AF").ok();
        match files.map(|f| deref_local(source, f)) {
            Some(Some(Object::Array(files))) => {
                for file in files {
                    if keep(file) {
                        associated.push((page, file));
                        continue;
                    }
                    whole = false;
                    let spec = deref_local(source, file).and_then(|v| v.as_dict().ok());
                    if let Some(name) = spec.and_then(|d| shown_name(source, d)) {
                        lost(name);
                    }
                }
            }
            None | Some(Some(Object::Null)) => (),
            _ => whole = false,
        }
    }
    let names = action_dictionary(source, catalog, b"Names");
    whole &= !catalog.has(b"Names") || names.is_some();
    let Some(tree) = names
        .and_then(|names| names.get(b"EmbeddedFiles").ok())
        .filter(|tree| !matches!(tree, Object::Null))
    else {
        return Ok((entries, associated, whole));
    };
    // A list over the limits is a damaged one: it must not refuse the whole edit.
    let walked = walk_name_tree(source, tree, &mut |key, file| {
        if entries.len() >= MAX_COLLECTION_ITEMS {
            return Err("Too many attached files".into());
        }
        if keep(file) {
            entries.push((key, file));
        } else {
            lost(text(key));
            whole = false;
        }
        Ok(())
    });
    let walked = matches!(walked, Ok(true));
    Ok((entries, associated, whole && walked))
}

/// A file attached to the document. Name and size are what the document says.
#[cfg(not(target_family = "wasm"))]
#[derive(serde::Serialize)]
pub(crate) struct AttachedFile {
    name: String,
    size: Option<i64>,
    /// The annotations on pages that open it, named as the viewer names them.
    links: Vec<String>,
    #[serde(skip)]
    stream: ObjectId,
}

/// The files attached to the document, then those only a page's paper clip holds, and whether some
/// of the list is damaged. Without `pages`, the document's own files alone.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn listed_attachments(
    source: &Document,
    pages: bool,
) -> Result<(Vec<AttachedFile>, bool)> {
    let (entries, associated, mut whole) = attached_files(source, &[], |_| {}, |_| true)?;
    let named = entries.into_iter().map(|(key, file)| (Some(key), file));
    let mut files: Vec<AttachedFile> = Vec::new();
    let (mut seen, mut keys, mut streams) = (HashMap::new(), HashMap::new(), HashMap::new());
    for (key, file) in named.chain(associated.into_iter().map(|(_, file)| (None, file))) {
        let Some(file) = listed_file(source, key, file) else {
            continue;
        };
        let place = (file.stream, file.name.clone());
        let at = *seen.entry(place).or_insert(files.len());
        streams.entry(file.stream).or_insert(at);
        if let Some(key) = key {
            keys.entry(text(key)).or_insert(at);
        }
        if at == files.len() {
            files.push(file);
        }
    }
    if !pages {
        return Ok((files, !whole));
    }
    let mut work = MAX_COLLECTION_ITEMS;
    // Pages can share one list of annotations.
    let mut left = 10 * MAX_COLLECTION_ITEMS;
    let walked = for_each_tolerant_page(source, |page, slot| {
        let TolerantPageSlot::Readable(id) = slot else {
            whole = false;
            return Ok(());
        };
        let annots = source.get_dictionary(id)?.get(b"Annots").ok();
        let annots = annots.and_then(|annots| deref_local(source, annots)?.as_array().ok());
        for (slot, annot) in annots.into_iter().flatten().enumerate() {
            left = left.checked_sub(1).ok_or("Too many annotations")?;
            let Some((id, Object::Dictionary(annot))) = deref_local_with_id(source, annot) else {
                continue;
            };
            let at = match annotation_subtype_name(source, annot).as_str() {
                "FileAttachment" => {
                    // A name alone is a file elsewhere.
                    let file = (annot.get(b"FS").ok())
                        .filter(|f| !matches!(deref_local(source, f), Some(Object::String(..))));
                    let sound = file.filter(|f| file_objects(source, f, &mut work).is_some());
                    whole &= file.is_some() == sound.is_some();
                    let file = sound.and_then(|file| listed_file(source, None, file));
                    file.map(|file| {
                        let at = *streams.entry(file.stream).or_insert(files.len());
                        if at == files.len() {
                            files.push(file);
                        }
                        at
                    })
                }
                "Link" => embedded_target(source, annot).and_then(|key| keys.get(&key).copied()),
                _ => None,
            };
            if let Some(at) = at {
                files[at].links.push(match id {
                    Some(id) => format_pdf_object_ref(id),
                    None => format!("inline_{}_{slot}", page + 1),
                });
            }
        }
        Ok(())
    });
    Ok((files, !(whole && walked.is_ok())))
}

/// The file that a specification embeds. Without /EF it only names a file elsewhere.
#[cfg(not(target_family = "wasm"))]
fn listed_file(source: &Document, key: Option<&Object>, file: &Object) -> Option<AttachedFile> {
    let specification = deref_local(source, file)?.as_dict().ok()?;
    let streams = action_dictionary(source, specification, b"EF")?;
    let stream = [b"UF".as_slice(), b"F", b"Unix", b"Mac", b"DOS"]
        .into_iter()
        .find_map(|entry| streams.get(entry).ok())?;
    let (id, stream) = deref_local_with_id(source, stream)?;
    let name = shown_name(source, specification).or_else(|| key.map(text));
    let size = action_dictionary(source, &stream.as_stream().ok()?.dict, b"Params")
        .and_then(|params| {
            deref_local(source, params.get(b"Size").ok()?)?
                .as_i64()
                .ok()
        })
        .filter(|&size| size >= 0);
    Some(AttachedFile {
        name: name.unwrap_or_default(),
        size,
        links: Vec::new(),
        stream: id?,
    })
}

/// The key of the attached file that a link goes to. Another file (/F), or one inside the attached
/// file (/T), is none of this document.
#[cfg(not(target_family = "wasm"))]
fn embedded_target(source: &Document, link: &Dictionary) -> Option<String> {
    let action = action_dictionary(source, link, b"A")?;
    let target = action_dictionary(source, action, b"T")?;
    let name = |dict: &Dictionary, key: &[u8], name: &[u8]| {
        let value = dict.get(key).ok().and_then(|v| deref_local(source, v));
        value.is_some_and(|value| value.as_name().ok() == Some(name))
    };
    let here = name(action, b"S", b"GoToE") && name(target, b"R", b"C");
    let key = deref_local(source, target.get(b"N").ok()?)?;
    (here && !action.has(b"F") && !target.has(b"T") && key.as_str().is_ok()).then(|| text(key))
}

/// Hands the content of `file` to `write` in blocks. `false`: it is damaged, and what was written is no
/// file. The usual encoding is decoded as it is read; any other one within a limit.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn write_attachment<S: ByteSource>(
    pdf: &SourcePdf<S>,
    file: &AttachedFile,
    mut write: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<bool> {
    const MAX_DECODED: usize = 256 << 20;
    let source = &pdf.document;
    let stream = source.get_object(file.stream)?.as_stream()?;
    let Some((bytes, start, length)) = pdf.stream_range(file.stream) else {
        return Ok(false);
    };
    let mut range = ByteSourceReadSeek::new(bytes, start.saturating_add(length));
    range.seek(io::SeekFrom::Start(start))?;
    let entry = |key: &[u8]| {
        let value = stream.dict.get(key).ok();
        match value.and_then(|value| deref_local(source, value)) {
            Some(Object::Array(values)) if values.len() == 1 => deref_local(source, &values[0]),
            value => value,
        }
        .filter(|value| !value.is_null())
    };
    let decoded;
    let mut reader: Box<dyn Read + '_> = match (entry(b"Filter"), entry(b"DecodeParms")) {
        (None, _) => Box::new(range),
        (Some(Object::Name(name)), None) if name == b"FlateDecode" => {
            Box::new(flate2::read::ZlibDecoder::new(range))
        }
        _ => {
            let read = pdf.with_bytes(file.stream, stream, MAX_DECODED);
            let Ok(all) = read.and_then(|stream| {
                decompressed_stream_with_limit_in_document(source, &stream, MAX_DECODED)
            }) else {
                return Ok(false);
            };
            decoded = all;
            Box::new(decoded.as_slice())
        }
    };
    let mut buffer = vec![0; 1 << 18];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(true),
            Ok(count) => write(&buffer[..count]).map_err(crate::types::io_domain_error)?,
            Err(_) => return Ok(false),
        }
    }
}

/// Reuse Combine's admission and keep source identities for the final catalog import.
pub(crate) fn restore_attachments<S: ByteSource>(
    source: &Document,
    pdf: &SourcePdf<S>,
    catalog: &mut Dictionary,
    pages: &[(ObjectId, ObjectId)],
    page_files: &mut BTreeMap<ObjectId, Vec<Object>>,
) -> Result<Option<Vec<String>>> {
    let mut lost = Vec::new();
    let mut copied = HashSet::new();
    let mut left = MAX_ENCODED_PDF_BYTES as u64;
    // Required form and navigation streams have already been read.
    for id in pdf.stream_keys() {
        if let Some(Object::Stream(s)) = source.objects.get(&id) {
            if !s.content.is_empty() {
                copied.insert(id);
                left = left.saturating_sub(s.content.len() as u64);
            }
        }
    }
    let fits = |ids: HashSet<ObjectId>| {
        let sizes = ids
            .difference(&copied)
            .filter_map(|id| pdf.stream_range(*id));
        let Some(next) = sizes.map(|(_, _, n)| n).try_fold(left, u64::checked_sub) else {
            return false;
        };
        left = next;
        copied.extend(ids);
        true
    };
    let (entries, files, whole) = attached_files(source, pages, |name| lost.push(name), fits)?;
    if !entries.is_empty() {
        let owned = entries.into_iter().map(|(k, f)| (k.clone(), f.clone()));
        set_files(catalog, owned.collect());
    }
    let mut associated = Vec::new();
    for (page, file) in files {
        match page {
            Some(id) => page_files.entry(id).or_default().push(file.clone()),
            None => associated.push(file.clone()),
        }
    }
    if !associated.is_empty() {
        catalog.set("AF", associated);
    }
    lost.sort();
    lost.dedup();
    Ok((!whole).then_some(lost))
}

/// All references from a complete file specification.
fn file_objects(source: &Document, file: &Object, work: &mut usize) -> Option<HashSet<ObjectId>> {
    *work = work.checked_sub(1)?;
    let specification = deref_local(source, file)?.as_dict().ok()?;
    if let Ok(embedded) = specification.get(b"EF") {
        let streams = deref_local(source, embedded).and_then(|embedded| embedded.as_dict().ok());
        let streams = streams.filter(|streams| !streams.is_empty())?;
        *work = work.checked_sub(streams.len())?;
        if !streams.iter().all(|(_, stream)| {
            deref_local(source, stream).is_some_and(|stream| stream.as_stream().is_ok())
        }) {
            return None;
        }
    }
    let mut seen = HashSet::new();
    let mut open = vec![file];
    while let Some(object) = open.pop() {
        *work = work.checked_sub(match object {
            Object::Array(items) => items.len(),
            Object::Dictionary(d) if !is_page_tree_node(d) => d.len(),
            Object::Stream(s) => s.dict.len(),
            Object::Reference(_) => 1,
            _ => 0,
        })?;
        match object {
            Object::Reference(id) => {
                if seen.insert(*id) {
                    open.push(source.objects.get(id)?);
                }
            }
            Object::Array(items) => open.extend(items),
            Object::Dictionary(dictionary) if !is_page_tree_node(dictionary) => {
                open.extend(dictionary.iter().map(|(_, value)| value));
            }
            Object::Stream(stream) => open.extend(stream.dict.iter().map(|(_, value)| value)),
            _ => {}
        }
    }
    Some(seen)
}

/// The name a reader shows for a file.
fn shown_name(document: &Document, specification: &Dictionary) -> Option<String> {
    [b"UF".as_slice(), b"F"].into_iter().find_map(|entry| {
        deref_local(document, specification.get(entry).ok()?)
            .filter(|name| name.as_str().is_ok())
            .map(text)
    })
}

fn text(name: &Object) -> String {
    lopdf::decode_text_string(name)
        .unwrap_or_else(|_| String::from_utf8_lossy(name.as_str().unwrap_or_default()).into_owned())
}

/// Takes `name`, or the first free `name (2).ext`, which is returned. `taken` keeps the next number
/// to try for each name: names are only added, so every number below it stays taken.
fn unique_file_name(taken: &mut HashMap<String, u32>, name: &str) -> Option<String> {
    let Some(&next) = taken.get(name) else {
        taken.insert(name.to_owned(), 2);
        return None;
    };
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    };
    let (number, unique) = (next..)
        .map(|number| (number, format!("{stem} ({number}){extension}")))
        .find(|(_, candidate)| !taken.contains_key(candidate))?;
    taken.insert(name.to_owned(), number + 1);
    taken.insert(unique.clone(), 2);
    Some(unique)
}
