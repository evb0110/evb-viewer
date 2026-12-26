//! The reader of stored JSON files. It takes what `JSON.parse` of the old app takes and serde refuses,
//! and it bounds the depth of the two owners that can contain PDF outlines: catalog reports and
//! durable drafts.
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;
use std::{borrow::Cow, fmt::Display, thread};

// The pinned catalog reader admits 256 bookmark levels, two JSON containers
// apiece; a retained action can add three containers per level for 16 levels,
// plus the report/draft envelope.
const MAX_CONTAINERS: usize = 2 * 256 + 3 * 16 + 8;
const DEEP_STACK: usize = 8 * 1024 * 1024;

fn invalid(message: impl Display) -> serde_json::Error {
    <serde_json::Error as serde::de::Error>::custom(message)
}

fn depth(bytes: &[u8], limit: usize) -> Result<usize, serde_json::Error> {
    let (mut nesting, mut peak) = (0_usize, 0_usize);
    let (mut quoted, mut escaped) = (false, false);
    for &byte in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    nesting += 1;
                    if nesting > limit {
                        return Err(invalid("JSON exceeds the outline container limit"));
                    }
                    peak = peak.max(nesting);
                }
                b'}' | b']' => nesting = nesting.saturating_sub(1),
                _ => {}
            }
        }
    }
    Ok(peak)
}

/// The fields that name a file or folder. An item of a list counts as the field that holds the list.
const PLACES: &[&str] = &[
    "after",
    "binaryPath",
    "destination",
    "from",
    "homePath",
    "lookupPath",
    "originalPath",
    "outputPdfPath",
    "rawPath",
    "realPath",
    "shadowHomePath",
    "sourceRef",
    "temp",
    "workingCopyRef",
];

/// What stands for something that is no character: its digits between two of these. No system takes this
/// character in a path, so a marked path reaches no file, and two different ones stay different.
const MARK: char = '\0';

/// Whether `path` names a file. One with a mark does not: its real name cannot be told.
pub(crate) fn is_place(path: &str) -> bool {
    !path.contains(MARK)
}

/// `text` for the reader, with U+FFFD for each mark.
pub(crate) fn shown(text: &str) -> Cow<'_, str> {
    if is_place(text) {
        return Cow::Borrowed(text);
    }
    let (mut out, mut rest) = (String::new(), text);
    while let Some((before, after)) = rest.split_once(MARK) {
        out.push_str(before);
        rest = match after.split_once(MARK) {
            Some((digits, rest))
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                out.push('\u{fffd}');
                rest
            }
            _ => {
                out.push(MARK);
                after
            }
        };
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// `bytes` with a mark for each run of stray bytes and each escaped half of a surrogate pair, or `None`
/// without any. The old app cuts texts between the halves, and Windows allows a lone half in a file name.
fn mended(bytes: &[u8]) -> Option<String> {
    let unit = |text: &str, at: usize| {
        let hex = text.as_bytes().get(at..at + 6)?.strip_prefix(br"\u")?;
        let hex = std::str::from_utf8(hex).ok()?;
        hex.bytes()
            .all(|digit| digit.is_ascii_hexdigit())
            .then(|| u16::from_str_radix(hex, 16).ok())?
    };
    let mark = |out: &mut String, lost: &[u8]| {
        out.push_str(r"\u0000");
        out.extend(lost.iter().map(|byte| format!("{byte:02x}")));
        out.push_str(r"\u0000");
    };
    let (mut out, mut marked) = (String::new(), false);
    for chunk in bytes.utf8_chunks() {
        let text = chunk.valid();
        let (mut copied, mut at) = (0, 0);
        while let Some(found) = text.as_bytes().get(at..).and_then(|rest| {
            let next = rest.iter().position(|&byte| byte == b'\\')?;
            Some(at + next)
        }) {
            at = found;
            match unit(text, at) {
                Some(0xD800..=0xDBFF) if matches!(unit(text, at + 6), Some(0xDC00..=0xDFFF)) => {
                    at += 12;
                }
                Some(half @ 0xD800..=0xDFFF) => {
                    out.push_str(&text[copied..at]);
                    mark(&mut out, &half.to_be_bytes());
                    marked = true;
                    at += 6;
                    copied = at;
                }
                Some(_) => at += 6,
                None => at += 2,
            }
        }
        out.push_str(&text[copied..]);
        if !chunk.invalid().is_empty() {
            if at > text.len() {
                // A stray byte is no escape.
                return None;
            }
            mark(&mut out, chunk.invalid());
            marked = true;
        }
    }
    marked.then_some(out)
}

/// Leaves marks only in the names of fields, which identify something, and in `PLACES`.
fn show_texts(value: &mut Value, place: bool) {
    match value {
        Value::String(text) if !place && !is_place(text) => *text = shown(text).into_owned(),
        Value::Array(items) => items.iter_mut().for_each(|item| show_texts(item, place)),
        Value::Object(fields) => {
            for (name, value) in fields {
                show_texts(value, PLACES.contains(&name.as_str()));
            }
        }
        _ => {}
    }
}

/// Reads `bytes`. A text that is not whole Unicode has U+FFFD where it is not, and a path there has a mark:
/// it counts as unknown (`is_place`), as U+FFFD could make it the name of another file.
pub(crate) fn from_slice<T: DeserializeOwned + Send>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    read(bytes, false, MAX_CONTAINERS)
}

/// `from_slice` for a file that holds whole files of this kind, each in a field of its own.
pub(crate) fn files_from_slice(
    bytes: &[u8],
) -> Result<serde_json::Map<String, Value>, serde_json::Error> {
    read(bytes, false, MAX_CONTAINERS + 1)
}

/// `from_slice` for a file in which every text is a path.
pub(crate) fn places_from_slice<T: DeserializeOwned + Send>(
    bytes: &[u8],
) -> Result<T, serde_json::Error> {
    read(bytes, true, MAX_CONTAINERS)
}

fn read<T: DeserializeOwned + Send>(
    bytes: &[u8],
    only_places: bool,
    limit: usize,
) -> Result<T, serde_json::Error> {
    with_stack(bytes, limit, || {
        decode(bytes).or_else(|error| {
            let mut value: Value = decode(mended(bytes).ok_or(error)?.as_bytes())?;
            if !only_places {
                show_texts(&mut value, false);
            }
            decode(&serde_json::to_vec(&value)?)
        })
    })
}

/// An optional field whose value is of no use counts as absent and does not cost its record.
pub(crate) fn usable<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}

/// Only for JSON whose depth `with_stack` has checked.
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    decoder.disable_recursion_limit();
    let value = T::deserialize(&mut decoder)?;
    decoder.end()?;
    Ok(value)
}

/// Runs `work` where the stack is large enough for `bytes`.
fn with_stack<T: Send>(
    bytes: &[u8],
    limit: usize,
    work: impl FnOnce() -> Result<T, serde_json::Error> + Send,
) -> Result<T, serde_json::Error> {
    // Counts JSON containers, including unknown fields, without recursive
    // traversal or allocations. Serde still validates all syntax.
    if depth(bytes, limit)? <= 120 {
        return work();
    }
    thread::scope(|scope| {
        thread::Builder::new()
            .name("evb-outline-json".into())
            .stack_size(DEEP_STACK)
            .spawn_scoped(scope, work)
            .map_err(invalid)?
            .join()
            .map_err(|_| invalid("outline JSON decoder panicked"))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cr2_bounded_outline_json_honors_the_container_ceiling_and_string_escapes() {
        let quoted = serde_json::to_vec(&"\\\"[[[[{{}}]]\\\"".repeat(MAX_CONTAINERS)).unwrap();
        assert_eq!(depth(&quoted, MAX_CONTAINERS).unwrap(), 0);
        assert!(from_slice::<Value>(&quoted).unwrap().is_string());
        let at_limit = format!(
            "{}0{}",
            "[".repeat(MAX_CONTAINERS),
            "]".repeat(MAX_CONTAINERS)
        );
        // Verify that the returned Value can be consumed and dropped on the
        // caller's smaller stack as well as decoded on its larger stack.
        thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || {
                let v: Value = from_slice(at_limit.as_bytes()).unwrap();
                let mut current = &v;
                for _ in 0..MAX_CONTAINERS {
                    current = &current.as_array().unwrap()[0];
                }
                assert_eq!(current, &serde_json::json!(0));
                drop(v);
            })
            .unwrap()
            .join()
            .unwrap();
        let over = format!(
            "{}0{}",
            "[".repeat(MAX_CONTAINERS + 1),
            "]".repeat(MAX_CONTAINERS + 1)
        );
        assert!(from_slice::<Value>(over.as_bytes()).is_err());
        assert!(from_slice::<Value>(br#"{"x":"bad\q"}"#).is_err());
    }

    /// `JSON.stringify` writes half of a surrogate pair as `\ud83d`, and `JSON.parse` takes it and stray bytes.
    #[test]
    fn half_a_character_costs_only_itself() {
        for (stored, read) in [
            (&br#"["cut \ud83d","next"]"#[..], "cut \u{fffd}"),
            (br#"["\udcd6 cut","next"]"#, "\u{fffd} cut"),
            (br#"["\ud83d\ud83d\udcd6","next"]"#, "\u{fffd}\u{1f4d6}"),
            (br#"["\\ud83d \ud83d\n","next"]"#, "\\ud83d \u{fffd}\n"),
            (b"[\"stray \xff\",\"next\"]", "stray \u{fffd}"),
            (br#"["whole \ud83d\udcd6","next"]"#, "whole \u{1f4d6}"),
        ] {
            let text = String::from_utf8_lossy(stored).into_owned();
            let parsed = from_slice::<Value>(stored).ok();
            assert_eq!(parsed, Some(serde_json::json!([read, "next"])), "{text}");
        }
        for broken in [&br#"["\ud83d"#[..], br#"["\ud8zz"]"#, b"[\"\xff\""] {
            assert!(from_slice::<Value>(broken).is_err());
        }
    }

    /// Only the raw text tells half a character from a real U+FFFD.
    #[test]
    fn a_path_with_half_a_character_is_no_file() {
        let stored = br#"{"fileName":"a \ud83d","sourceRef":"/a \ud83d","list":[
            {"originalPath":"/a \ud83e"},{"originalPath":"/a \ufffd"}]}"#;
        let read: Value = from_slice(stored).unwrap();
        assert_eq!(read["fileName"], "a \u{fffd}");
        let paths = [
            &read["sourceRef"],
            &read["list"][0]["originalPath"],
            &read["list"][1]["originalPath"],
        ]
        .map(|path| path.as_str().unwrap());
        assert_eq!(paths[2], "/a \u{fffd}");
        assert_ne!(paths[0], paths[1]);
        for half in &paths[..2] {
            let error = std::fs::metadata(half).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{half:?}");
        }
    }
}
