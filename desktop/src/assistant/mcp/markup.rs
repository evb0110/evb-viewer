//! The text a markup covers (`createTextMarkupFromText`): the n-th match of the asked text on a page's
//! text layer, as the PDF quads a selection of it has. Read off the UI thread from the tab's revision;
//! the markup itself is added on the UI thread, guarded by that revision.
use crate::selection::Inventory;
use serde_json::Value;

pub struct Found {
    pub quads: Vec<[f64; 8]>,
    pub text: String,
}

/// The `occurrence`-th (one-based) match of `query` in the engine's text-layer reply `data`.
pub fn find(
    data: Value,
    query: &str,
    occurrence: usize,
    case_sensitive: bool,
    whole_word: bool,
) -> Result<Option<Found>, String> {
    let page = Inventory::from_data(data)?;
    let text = page.text();
    let fold = |c: char| -> String {
        if case_sensitive {
            c.to_string()
        } else {
            c.to_lowercase().collect()
        }
    };
    let needle: Vec<String> = query.chars().map(fold).collect();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let word = |c: Option<&(usize, char)>| c.is_some_and(|(_, c)| c.is_alphanumeric());
    let mut seen = 0;
    for start in 0..chars.len() {
        let end = start + needle.len();
        if needle.is_empty() || end > chars.len() {
            break;
        }
        if !(0..needle.len()).all(|k| fold(chars[start + k].1) == needle[k]) {
            continue;
        }
        let before = start.checked_sub(1).and_then(|i| chars.get(i));
        if whole_word && (word(before) || word(chars.get(end))) {
            continue;
        }
        seen += 1;
        if seen < occurrence {
            continue;
        }
        let (from, to) = (chars[start].0, chars.get(end).map_or(text.len(), |c| c.0));
        let utf16 = |byte: usize| text[..byte].encode_utf16().count();
        let selected = page.select(utf16(from), utf16(to))?;
        return Ok(Some(Found {
            quads: selected.quads.clone(),
            text: selected.text.to_owned(),
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(name: &str) -> Value {
        let corpus: Value =
            serde_json::from_str(include_str!("../../selection/engine.json")).unwrap();
        corpus[name].clone()
    }

    #[test]
    fn the_nth_match_is_marked_by_its_own_quads() {
        let first = find(page("plain"), "F", 1, false, false).unwrap().unwrap();
        let second = find(page("plain"), "f", 2, false, false).unwrap().unwrap();
        assert_eq!(first.text, "f");
        assert!(!first.quads.is_empty());
        assert_ne!(first.quads, second.quads);
        assert!(find(page("plain"), "F", 1, true, false).unwrap().is_none());
        assert!(find(page("plain"), "f", 3, false, false).unwrap().is_none());
        assert!(
            find(page("plain"), "ice", 1, false, true)
                .unwrap()
                .is_none()
        );
        let word = find(page("mixed"), "abc", 1, false, true).unwrap().unwrap();
        assert_eq!(word.text, "abc");
    }
}
