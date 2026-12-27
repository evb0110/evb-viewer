use super::*;
use crate::{
    add_implicit_default_page_label_range, map_page_object_references,
    materialize_inherited_page_properties, page_label_dictionary, read_page_label_ranges,
    PageLabelRange, PdfCombinePageLabelRange,
};
use lopdf::{dictionary, Dictionary};
use std::collections::HashMap;

// Ranges are one-based. Odd/even selects positions in the expanded sequence,
// including across commas, not the parity of the source page numbers.
fn range(spec: &str, count: usize) -> Result<Vec<usize>> {
    let endpoint = |token: &str| -> Result<usize> {
        let (reverse, digits) = match token {
            "z" => (true, "1"),
            _ => token
                .strip_prefix('r')
                .map_or((false, token), |s| (true, s)),
        };
        let number = digits.parse::<usize>()?;
        if !(1..=count).contains(&number) || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("Invalid page {token} for {count} pages").into());
        }
        Ok(if reverse { count - number } else { number - 1 })
    };
    let (spec, parity) = match spec.split_once(':') {
        None => (spec, None),
        Some((s, "odd")) => (s, Some(0)),
        Some((s, "even")) => (s, Some(1)),
        _ => return Err("Invalid page range suffix".into()),
    };
    let mut indices = Vec::new();
    for part in spec.split(',') {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b) = (endpoint(a)?, endpoint(b)?);
        if indices.len() + a.abs_diff(b) + 1 > MAX_PATH_INPUT_PDF_PAGES * 2 {
            return Err("Page range is too large".into());
        }
        if a <= b {
            indices.extend(a..=b);
        } else {
            indices.extend((b..=a).rev());
        }
    }
    if let Some(skip) = parity {
        indices = indices.into_iter().skip(skip).step_by(2).collect();
    }
    Ok(indices)
}

pub(super) fn rotate(doc: &mut Document, pages: &[ObjectId], rotations: &[Rotation]) -> Result<()> {
    if rotations.is_empty() {
        return Err("Expected a page rotation".into());
    }
    for rotation in rotations {
        if !matches!(rotation.degrees, 0 | 90 | 180 | 270) {
            return Err("Invalid absolute page rotation".into());
        }
        for index in range(&rotation.range, pages.len())? {
            doc.get_dictionary_mut(pages[index])?
                .set("Rotate", i64::from(rotation.degrees));
        }
    }
    Ok(())
}

pub(super) type StreamOrigins = HashMap<ObjectId, (usize, u64, u64)>;

pub(super) fn assemble<S: ByteSource>(
    inputs: &[AssembleInput<'_, S>],
    primary: Option<usize>,
    selections: &[Selection],
    coalesce: bool,
    reals: &mut Reals,
    stream_origins: &mut StreamOrigins,
) -> Result<(Document, Vec<ObjectId>)> {
    if selections.is_empty()
        || primary.is_some_and(|p| p >= inputs.len())
        || selections.iter().any(|s| s.input >= inputs.len())
    {
        return Err("Invalid page selection or primary input".into());
    }
    let mut target = Document::with_version("1.4");
    let root = target.new_object_id();
    if primary.is_none() {
        let catalog = target.add_object(dictionary! {"Type"=>"Catalog","Pages"=>root});
        target.trailer.set("Root", catalog);
    }
    let mut sources = Vec::new();
    let mut runs = vec![Vec::new(); selections.len()];
    let mut by_input = vec![Vec::new(); inputs.len()];
    for (i, selection) in selections.iter().enumerate() {
        by_input[selection.input].push(i);
    }
    let mut total = 0;
    let mut labelled = false;
    for (index, input) in inputs.iter().enumerate() {
        let doc = input.document();
        let pages = input.pages();
        assert_plaintext_base(doc, "Cannot assemble encrypted PDFs")?;
        if target.version < doc.version {
            target.version.clone_from(&doc.version);
        }
        let count = pages.len() as u32;
        let mut labels = match doc.catalog()?.get(b"PageLabels") {
            Ok(tree) => {
                labelled = true;
                read_page_label_ranges(doc, tree, count)?
            }
            Err(_) => Vec::new(),
        };
        add_implicit_default_page_label_range(&mut labels, count);
        let mut mapped = std::collections::BTreeMap::new();
        for &i in &by_input[index] {
            let selection = &selections[i];
            let run = &mut runs[i];
            let indices = match &selection.range {
                Some(spec) => range(spec, pages.len())?,
                None => (0..pages.len()).collect(),
            };
            total += indices.len();
            if total > MAX_PATH_INPUT_PDF_PAGES {
                return Err("Too many selected pages".into());
            }
            for i in indices {
                let id = *mapped
                    .entry(pages[i])
                    .or_insert_with(|| target.new_object_id());
                run.push((id, i as u32));
            }
        }
        import(
            &mut target,
            root,
            index,
            input,
            mapped,
            primary == Some(index),
            coalesce,
            reals,
            stream_origins,
        )?;
        sources.push(labels);
    }
    let mut output_pages = Vec::new();
    let mut nums = Vec::new();
    let mut previous = None;
    let mut seen = std::collections::HashSet::new();
    for (selection, run) in selections.iter().zip(runs) {
        let labels = &sources[selection.input];
        for (page, index) in run {
            if labelled {
                let label = &labels[labels.partition_point(|l| l.page_index <= index) - 1];
                if previous != Some((selection.input, index)) || index == label.page_index {
                    nums.push(Object::Integer(output_pages.len() as i64));
                    nums.push(label_at(label, index)?);
                }
                previous = Some((selection.input, index + 1));
            }
            output_pages.push(if seen.insert(page) {
                page
            } else {
                duplicate(&mut target, page, reals, stream_origins)?
            });
        }
    }
    if !nums.is_empty() {
        target
            .catalog_mut()?
            .set("PageLabels", dictionary! {"Nums"=>nums});
    }
    let kids = output_pages
        .iter()
        .copied()
        .map(Object::Reference)
        .collect::<Vec<_>>();
    target.set_object(
        root,
        dictionary! {"Type"=>"Pages","Count"=>kids.len() as i64,"Kids"=>kids},
    );
    Ok((target, output_pages))
}

fn label_at(label: &PdfCombinePageLabelRange, index: u32) -> Result<Object> {
    Ok(page_label_dictionary(&PageLabelRange {
        start_page: 1,
        style: label.style.clone(),
        prefix: label.prefix.clone().unwrap_or_default(),
        start_number: label
            .start
            .unwrap_or(1)
            .checked_add(index - label.page_index)
            .ok_or("Page label overflow")?,
    }))
}

// Reserve page identities before copying any links. Walk indirect references
// iteratively so a long outline or a cyclic resource graph is safe.
#[allow(clippy::too_many_arguments)]
fn import<S: ByteSource>(
    target: &mut Document,
    root: ObjectId,
    source_index: usize,
    input: &AssembleInput<'_, S>,
    pages: std::collections::BTreeMap<ObjectId, ObjectId>,
    primary: bool,
    coalesce: bool,
    reals: &mut Reals,
    stream_origins: &mut StreamOrigins,
) -> Result<()> {
    let doc = input.document();
    let source_reals = input.reals();
    let mut mapped = HashMap::with_capacity(doc.objects.len().min(65_536));
    let mut pending = Vec::with_capacity(256);
    let mut copy = |obj: Object, target: &mut Document, pending: &mut Vec<_>| {
        map_page_object_references(obj, (!primary).then_some(doc), &mut |id| {
            if let Some(&new) = pages.get(&id) {
                return Ok(Object::Reference(new));
            }
            let Some(object) = doc.objects.get(&id) else {
                return Ok(Object::Null);
            };
            if matches!(object.type_name(), Ok(b"Page" | b"Pages")) {
                return Ok(Object::Null);
            }
            let new = *mapped.entry(id).or_insert_with(|| {
                let new = target.new_object_id();
                pending.push((id, new));
                new
            });
            Ok(Object::Reference(new))
        })
    };
    if primary {
        let mut catalog = doc.catalog()?.clone();
        catalog.remove(b"Pages");
        catalog.remove(b"PageLabels");
        let mut catalog = copy(catalog.into(), target, &mut pending)?;
        catalog.as_dict_mut()?.set("Pages", root);
        let catalog = target.add_object(catalog);
        target.trailer.set("Root", catalog);
        if let Some(tokens) = doc
            .trailer
            .get(b"Root")
            .ok()
            .and_then(|value| value.as_reference().ok())
            .and_then(|id| source_reals.get(&id))
        {
            reals.insert(catalog, tokens.clone());
        }
        for key in [b"Info".as_slice(), b"ID"] {
            if let Ok(value) = doc.trailer.get(key) {
                let value = copy(value.clone(), target, &mut pending)?;
                target.trailer.set(key, value);
            }
        }
    }
    let inherited_pages = crate::page_geometry::PageTreeInheritedMap::build(doc).ok();
    let mut geometry_cache = crate::page_geometry::PageGeometryCache::default();
    for (&id, &new) in &pages {
        let mut page = doc.get_dictionary(id)?.clone();
        match &inherited_pages {
            Some(map) => {
                map.materialize_page_properties(doc, id, &mut page, &mut geometry_cache)?;
            }
            None => materialize_inherited_page_properties(doc, id, &mut page, None)?,
        }
        page.remove(b"Parent");
        let merge = coalesce
            && page
                .get_deref(b"Contents", doc)
                .is_ok_and(|c| c.as_array().is_ok());
        if merge {
            page.remove(b"Contents");
        }
        let mut page = copy(page.into(), target, &mut pending)?;
        let dict = page.as_dict_mut()?;
        dict.set("Parent", root);
        if merge {
            let content = input.read_page_content(id)?;
            let mut stream = Stream::new(Dictionary::new(), content);
            stream.compress()?;
            dict.set("Contents", target.add_object(stream));
        }
        if !source_reals.is_empty() {
            let mut values = source_reals.get(&id).cloned().unwrap_or_default();
            for key in crate::INHERITABLE_PAGE_KEYS {
                let owner = match &inherited_pages {
                    Some(map) => map.inherited_owner(doc, id, key)?,
                    None => crate::inherited_owner(doc, id, key, None)?,
                };
                if let Some(owner) = owner.filter(|owner| *owner != id) {
                    if let Some(tokens) = source_reals.get(&owner) {
                        for (path, value) in tokens {
                            if crate::path_first_key(path) == Some(key) {
                                values.insert(path.clone(), value.clone());
                            }
                        }
                    }
                }
            }
            if !values.is_empty() {
                reals.insert(new, values);
            }
        }
        target.set_object(new, page);
    }
    while let Some((id, new)) = pending.pop() {
        if let Some(tokens) = source_reals.get(&id) {
            reals.insert(new, tokens.clone());
        }
        let mut object = doc.objects[&id].clone();
        if !primary {
            if let Object::Dictionary(annotation) = &mut object {
                // An empty imported form normally needs viewer synthesis.
                // Legacy note markers use it to suppress FreeText painting.
                if annotation.has_type(b"Annot")
                    && !crate::is_free_text_note_marker_candidate(doc, annotation)
                    && annotation
                        .get_deref(b"AP", doc)
                        .and_then(Object::as_dict)
                        .is_ok_and(|ap| {
                            ap.len() == 1
                                && ap.get(b"N").and_then(|n| doc.dereference(n)).is_ok_and(
                                    |(n_id, n_obj)| {
                                        n_obj.as_stream().is_ok_and(|stream| {
                                            n_id.and_then(|id| input.stream_range(id))
                                                .map_or(stream.content.is_empty(), |(_, len)| {
                                                    len == 0
                                                })
                                        })
                                    },
                                )
                        })
                {
                    annotation.remove(b"AP");
                }
            }
        }
        if matches!(object, Object::Stream(ref stream) if stream.content.is_empty()) {
            if let Some((offset, len)) = input.stream_range(id) {
                if len > MAX_EAGER_BYTES {
                    return Err(too_large_stream(len));
                }
                stream_origins.insert(new, (source_index, offset, len));
            }
        }
        let obj = copy(object, target, &mut pending)?;
        target.set_object(new, obj);
        if target.objects.len() > MAX_PDF_OBJECTS {
            return Err("Too many assembled objects".into());
        }
    }
    Ok(())
}

// A repeated page can share content and resources, but not the annotation
// dictionaries, their page back-links or their popup/reply references.
fn duplicate(
    doc: &mut Document,
    page: ObjectId,
    reals: &mut Reals,
    stream_origins: &mut StreamOrigins,
) -> Result<ObjectId> {
    let new = doc.new_object_id();
    let mut dict = doc.get_dictionary(page)?.clone();
    let mut remap = HashMap::from([(page, new)]);
    let mut entries = crate::split_navigation::source_annotation_entries(doc, page)?;
    for entry in &entries {
        if let Object::Reference(id) = entry {
            remap.entry(*id).or_insert_with(|| doc.new_object_id());
        }
    }
    for (old, new) in &remap {
        if let Some(tokens) = reals.get(old) {
            reals.insert(*new, tokens.clone());
        }
        if let Some(&origin) = stream_origins.get(old) {
            stream_origins.insert(*new, origin);
        }
    }
    for entry in &mut entries {
        let obj = doc.dereference(entry)?.1.clone();
        let copied = map_page_object_references(obj, None, &mut |id| {
            Ok(Object::Reference(*remap.get(&id).unwrap_or(&id)))
        })?;
        *entry = if let Object::Reference(id) = entry {
            let id = remap[id];
            doc.set_object(id, copied);
            Object::Reference(id)
        } else {
            copied
        };
    }
    if !entries.is_empty() {
        dict.set("Annots", entries);
    }
    doc.set_object(new, dict);
    Ok(new)
}
