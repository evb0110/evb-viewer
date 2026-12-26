//! How the settings file keeps "Do not ask again" of the question before a protected PDF is saved
//! without its protection.
//!
//! In EVB Viewer, as in 0.1.637, `SAVE` is the answer for every save. Earlier builds of EVB Viewer Next
//! wrote it for a copy too, and nothing in the file tells the two apart. So in Next it counts for
//! copies only, and `ORIGINAL` without `SAVE` is the answer for the original. An older Next puts `SAVE`
//! back with every change it makes; then the question comes once more.
use serde_json::Value;

const SAVE: &str = "suppressUnencryptedSaveNotice";
const COPY: &str = "suppressUnencryptedCopyNotice";
const ORIGINAL: &str = "suppressUnencryptedOriginalNotice";

/// What is saved without a question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Silenced {
    /// Writing over the protected file.
    pub original: bool,
    /// Writing another file, which leaves the protected one alone.
    pub copy: bool,
}

/// `next`: `settings` are those of EVB Viewer Next.
pub(crate) fn read(settings: &Value, next: bool) -> Silenced {
    let yes = |key: &str| settings[key] == true;
    if !next {
        return Silenced {
            original: yes(SAVE),
            copy: yes(COPY),
        };
    }
    match settings.get(SAVE) {
        Some(older) => Silenced {
            original: false,
            copy: *older == true,
        },
        None => Silenced {
            original: yes(ORIGINAL),
            copy: yes(COPY),
        },
    }
}

pub(crate) fn write(settings: &mut Value, silenced: Silenced, next: bool) {
    settings[COPY] = silenced.copy.into();
    if !next {
        settings[SAVE] = silenced.original.into();
        return;
    }
    settings[ORIGINAL] = silenced.original.into();
    if let Some(settings) = settings.as_object_mut() {
        settings.remove(SAVE);
    }
}

/// Takes the answer of the other product over, unless `settings` already hold one. True if they changed.
pub(crate) fn take_over(from: &Value, from_next: bool, settings: &mut Value) -> bool {
    let silenced = read(from, from_next);
    let decided = [SAVE, COPY, ORIGINAL]
        .iter()
        .any(|key| settings.get(key).is_some());
    if decided || silenced == Silenced::default() {
        return false;
    }
    write(settings, silenced, !from_next);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answer_that_a_native_next_may_have_given_for_a_copy_counts_for_copies_only() {
        let (nothing, copies) = (
            Silenced::default(),
            Silenced {
                original: false,
                copy: true,
            },
        );
        let both = Silenced {
            original: true,
            copy: true,
        };
        let older = json!({"suppressUnencryptedSaveNotice": true});
        assert_eq!(read(&older, true), copies);
        assert!(read(&older, false).original, "0.1.637 meant every save");

        // Next's own answers hold, until an older Next changes the switch.
        let mut next = older.clone();
        for silenced in [both, copies, nothing] {
            write(&mut next, silenced, true);
            assert_eq!(read(&next, true), silenced);
        }
        write(&mut next, both, true);
        for (switch, then) in [(true, copies), (false, nothing)] {
            next["suppressUnencryptedSaveNotice"] = switch.into();
            assert_eq!(read(&next, true), then);
        }
    }

    #[test]
    fn a_takeover_keeps_what_was_answered_for_the_original() {
        let older = json!({"suppressUnencryptedSaveNotice": true});
        let mut taken = json!({});
        assert!(take_over(&older, true, &mut taken));
        assert_eq!(
            (
                read(&taken, false).original,
                taken["suppressUnencryptedCopyNotice"] == true
            ),
            (false, true)
        );

        let mut taken = json!({});
        assert!(take_over(&older, false, &mut taken));
        assert!(read(&taken, true).original);

        let mut decided = json!({"suppressUnencryptedSaveNotice": false});
        assert!(!take_over(&older, false, &mut decided));
        assert_eq!(read(&decided, true), Silenced::default());
    }
}
