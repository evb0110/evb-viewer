use super::*;
use crate::internal_destinations::walk_name_tree;

/// A name tree entry: the name and its file specification.
type Entry<'a> = (&'a Object, &'a Object);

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
        let (entries, mut whole) = attached_files(source)?;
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
        if let Ok(files) = source.catalog()?.get(b"AF") {
            match deref_local(source, files) {
                Some(Object::Array(files)) => {
                    for file in files {
                        if let Some(copy) = file.as_reference().ok().and_then(|id| listed.get(&id))
                        {
                            associated.push(copy.clone());
                        } else if is_file(source, file) {
                            associated.push(
                                clone_context
                                    .clone_object_references(source_index, file.clone())?,
                            );
                        } else {
                            whole = false;
                        }
                    }
                }
                Some(Object::Null) => {}
                _ => whole = false,
            }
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
    let merged: Vec<Object> = merged
        .into_iter()
        .flat_map(|(key, file)| [key, file])
        .collect();
    let mut names = catalog
        .get(b"Names")
        .and_then(Object::as_dict)
        .cloned()
        .unwrap_or_default();
    names.set("EmbeddedFiles", dictionary! { "Names" => merged });
    catalog.set("Names", names);
    Ok(damaged)
}

/// The files attached to `source`, and whether its list could be read in full.
fn attached_files(source: &Document) -> Result<(Vec<Entry<'_>>, bool)> {
    let mut entries = Vec::new();
    let Some(tree) = source
        .catalog()?
        .get(b"Names")
        .ok()
        .and_then(|names| deref_local(source, names))
        .and_then(|names| names.as_dict().ok())
        .and_then(|names| names.get(b"EmbeddedFiles").ok())
        .filter(|tree| !matches!(tree, Object::Null))
    else {
        return Ok((entries, true));
    };
    let mut whole = true;
    // A list over the limits is a damaged one: it must not refuse the whole edit.
    let walked = walk_name_tree(source, tree, &mut |key, file| {
        if entries.len() >= MAX_COLLECTION_ITEMS {
            return Err("Too many attached files".into());
        }
        if is_file(source, file) {
            entries.push((key, file));
        } else {
            whole = false;
        }
        Ok(())
    });
    let walked = matches!(walked, Ok(true));
    Ok((entries, whole && walked))
}

/// Whether `file` is a file specification with everything it refers to.
fn is_file(source: &Document, file: &Object) -> bool {
    let Some(specification) = deref_local(source, file).and_then(|file| file.as_dict().ok()) else {
        return false;
    };
    if let Ok(embedded) = specification.get(b"EF") {
        let streams = deref_local(source, embedded).and_then(|embedded| embedded.as_dict().ok());
        let Some(streams) = streams.filter(|streams| !streams.is_empty()) else {
            return false;
        };
        if !streams.iter().all(|(_, stream)| {
            deref_local(source, stream).is_some_and(|stream| stream.as_stream().is_ok())
        }) {
            return false;
        }
    }
    let mut seen = HashSet::new();
    let mut open = vec![file];
    while let Some(object) = open.pop() {
        match object {
            Object::Reference(id) => {
                if seen.insert(*id) {
                    let Some(object) = source.objects.get(id) else {
                        return false;
                    };
                    open.push(object);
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
    true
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
