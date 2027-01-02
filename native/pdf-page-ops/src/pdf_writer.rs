//! EVB-specific `/ID` generation (with `getrandom` entropy) on top of
//! `evb_pdf_reader::pdf_writer`.
use super::*;
pub(crate) use evb_pdf_reader::pdf_writer::{
    write_direct_dictionary, write_document, write_indirect_object,
    write_indirect_object_with_spelling,
};

const FILE_IDENTIFIER_DOMAIN: &[u8] = b"evb-pdf-file-id-v1";

fn extract_permanent_file_id(document: &Document) -> Option<Vec<u8>> {
    let raw = document.trailer.get(b"ID").ok()?;
    let resolved = crate::internal_destinations::deref_local(document, raw)?;
    let first = match resolved {
        Object::Array(items) => {
            crate::internal_destinations::deref_local(document, items.first()?)?
        }
        Object::String(_, _) => resolved,
        _ => return None,
    };
    let Object::String(bytes, _) = first else {
        return None;
    };
    (!bytes.is_empty()).then(|| bytes.clone())
}

fn mint_file_identifier(change_material: &[u8]) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};

    let mut nonce = [0_u8; 16];
    getrandom::fill(&mut nonce).map_err(|error| {
        domain_error(
            NativeErrorCode::NativeFailure,
            format!("Failed to generate PDF file identifier entropy: {error}"),
        )
    })?;
    let mut hasher = Sha256::new();
    hasher.update(FILE_IDENTIFIER_DOMAIN);
    hasher.update(nonce);
    hasher.update((change_material.len() as u64).to_le_bytes());
    hasher.update(change_material);
    Ok(hasher.finalize()[..16].to_vec())
}

/// Builds a direct two-element PDF trailer `/ID` array per ISO 32000-1 §14.4.
/// `Some(primary)` preserves an existing usable permanent first identifier
/// (exact raw bytes, dereferencing indirect unencrypted entries) and mints a
/// fresh 16-byte changing identifier; `None` (or an unusable source `/ID`)
/// mints one fresh 16-byte identifier for both entries.
pub(crate) fn file_identifiers(
    previous: Option<&Document>,
    change_material: &[u8],
) -> Result<Object> {
    let fresh = mint_file_identifier(change_material)?;
    let permanent = previous
        .and_then(extract_permanent_file_id)
        .unwrap_or_else(|| fresh.clone());
    Ok(Object::Array(vec![
        Object::String(permanent, StringFormat::Hexadecimal),
        Object::String(fresh, StringFormat::Hexadecimal),
    ]))
}

pub(crate) fn assign_page_structure_file_id(
    target: &mut Document,
    edit: PageStructureEdit<'_>,
    primary: &Document,
    page_count: u32,
) -> Result<()> {
    let mut material = Vec::new();
    let mut push_deleted = |pages: &[u32]| {
        for &page in pages {
            material.extend_from_slice(&page.to_le_bytes());
        }
        (1u8, Some(primary))
    };
    let (tag, previous): (u8, Option<&Document>) = match edit {
        PageStructureEdit::Delete(pages) => push_deleted(pages),
        #[cfg(not(target_family = "wasm"))]
        PageStructureEdit::DeleteAndPruneBookmarks(pages) => push_deleted(pages),
        PageStructureEdit::Reorder(pages) => {
            for &page in pages {
                material.extend_from_slice(&page.to_le_bytes());
            }
            (2, Some(primary))
        }
        PageStructureEdit::Insert { after_page } => {
            material.extend_from_slice(&after_page.to_le_bytes());
            (3, Some(primary))
        }
        PageStructureEdit::Extract { pages, options } => {
            for &page in pages {
                material.extend_from_slice(&page.to_le_bytes());
            }
            if !options.include_attachments || !options.include_metadata {
                let flags = u8::from(options.include_attachments)
                    | (u8::from(options.include_metadata) << 1);
                material.push(flags);
            }
            (4, None)
        }
        PageStructureEdit::Merge => (5, None),
    };
    material.push(tag);
    material.extend_from_slice(&page_count.to_le_bytes());
    material.extend_from_slice(&target.max_id.to_le_bytes());
    if let Some(existing) = extract_permanent_file_id(primary) {
        material.extend_from_slice(&(existing.len() as u64).to_le_bytes());
        material.extend_from_slice(&existing);
    }
    target
        .trailer
        .set("ID", file_identifiers(previous, &material)?);
    Ok(())
}

#[cfg(test)]
pub(crate) fn mask_trailer_ids(bytes: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i + 3 < out.len() {
        if &out[i..i + 3] == b"/ID" {
            let mut cursor = i + 3;
            while out.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                cursor += 1;
            }
            if out.get(cursor) == Some(&b'[') {
                cursor += 1;
                let mut spans = Vec::new();
                for _ in 0..2 {
                    while out.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                        cursor += 1;
                    }
                    if out.get(cursor) != Some(&b'<') {
                        break;
                    }
                    let start = cursor + 1;
                    let Some(rel_end) = out[start..].iter().position(|&b| b == b'>') else {
                        break;
                    };
                    if !out[start..start + rel_end]
                        .iter()
                        .all(|b| b.is_ascii_hexdigit())
                    {
                        break;
                    }
                    spans.push((start, start + rel_end));
                    cursor = start + rel_end + 1;
                }
                while out.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                    cursor += 1;
                }
                if spans.len() == 2 && out.get(cursor) == Some(&b']') {
                    for (start, end) in spans {
                        out[start..end].fill(b'0');
                    }
                    i = cursor + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
pub(crate) fn assert_pdf_eq(left: &[u8], right: &[u8]) {
    assert_eq!(mask_trailer_ids(left), mask_trailer_ids(right));
}
