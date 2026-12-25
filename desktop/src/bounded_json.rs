//! Bounded decoding of the two JSON owners that can contain PDF outlines:
//! catalog reports and durable drafts. Keep the usual serde limit elsewhere.
use serde::de::DeserializeOwned;
use std::{fmt::Display, thread};

// The pinned catalog reader admits 256 bookmark levels, two JSON containers
// apiece; a retained action can add three containers per level for 16 levels,
// plus the report/draft envelope.
const MAX_CONTAINERS: usize = 2 * 256 + 3 * 16 + 8;
const DEEP_STACK: usize = 8 * 1024 * 1024;

fn invalid(message: impl Display) -> serde_json::Error {
    <serde_json::Error as serde::de::Error>::custom(message)
}

fn depth(bytes: &[u8]) -> Result<usize, serde_json::Error> {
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
                    if nesting > MAX_CONTAINERS {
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

pub(crate) fn from_slice<T: DeserializeOwned + Send>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    // Counts JSON containers, including unknown fields, without recursive
    // traversal or allocations. Serde still validates all syntax.
    if depth(bytes)? <= 120 {
        return serde_json::from_slice(bytes);
    }
    thread::scope(|scope| {
        let decoder = thread::Builder::new()
            .name("evb-outline-json".into())
            .stack_size(DEEP_STACK)
            .spawn_scoped(scope, || {
                let mut decoder = serde_json::Deserializer::from_slice(bytes);
                decoder.disable_recursion_limit();
                let value = T::deserialize(&mut decoder)?;
                decoder.end()?;
                Ok(value)
            })
            .map_err(invalid)?;
        decoder
            .join()
            .map_err(|_| invalid("outline JSON decoder panicked"))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn cr2_bounded_outline_json_honors_the_container_ceiling_and_string_escapes() {
        let quoted = serde_json::to_vec(&"\\\"[[[[{{}}]]\\\"".repeat(MAX_CONTAINERS)).unwrap();
        assert_eq!(depth(&quoted).unwrap(), 0);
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
}
