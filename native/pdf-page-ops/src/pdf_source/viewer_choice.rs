//! Project choice fields into display strings and selected indices while the
//! original field hierarchy is available. Export values stay in the source.
use super::super::inherited_value;
use super::{
    read_inherited_choice_options, read_inherited_field_value, ChoiceOption, FieldValue, Step,
    WorkBudget, FIELD_FLAG_COMBO, FIELD_FLAG_MULTISELECT, MAX_CHOICE_OPTIONS,
};
use crate::annotations::text_object;
use crate::pdf_source::{ByteSource, TargetedLoader};
use crate::types::Result;
use lopdf::{Dictionary, Object};
use std::collections::{BTreeSet, HashMap};

pub(in super::super) fn project_choice<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    work: &mut WorkBudget,
    output: &mut Dictionary,
) -> Result<bool> {
    let flags = output.get(b"Ff").and_then(Object::as_i64).unwrap_or(0) as u32;
    let combo = flags & FIELD_FLAG_COMBO != 0;
    let single = combo || flags & FIELD_FLAG_MULTISELECT == 0;
    let Step::Ok(options) = read_inherited_choice_options(target, chain, work)? else {
        return Ok(false);
    };
    let mut options = options.unwrap_or_default();
    let mut selected = BTreeSet::new();
    if let Some(raw) = inherited_value(target, chain, b"I")? {
        let Object::Array(indices) = raw else {
            return Ok(false);
        };
        if indices.len() > MAX_CHOICE_OPTIONS || !work.take(indices.len()) {
            return Ok(false);
        }
        for index in indices {
            let Object::Integer(index) = target.ensure_resolved_object(index)? else {
                return Ok(false);
            };
            let Ok(index) = usize::try_from(index) else {
                return Ok(false);
            };
            if index >= options.len() {
                return Ok(false);
            }
            selected.insert(index);
        }
    }

    // /I disambiguates duplicate export values and overrides a stale /V.
    let mut custom = None;
    if selected.is_empty() {
        let Step::Ok(value) = read_inherited_field_value(target, chain, b"V", work)? else {
            return Ok(false);
        };
        let value = match value {
            Some(value) => Some(value),
            None => match read_inherited_field_value(target, chain, b"DV", work)? {
                Step::Ok(value) => value,
                Step::Unsupported => return Ok(false),
            },
        };
        let values = match value {
            Some(FieldValue::Multiple(values)) => values,
            Some(FieldValue::Single(value)) => vec![value],
            None => Vec::new(),
        };
        if single && values.len() > 1 {
            return Ok(false);
        }
        if !combo && options.is_empty() {
            for value in values {
                selected.insert(options.len());
                options.push(ChoiceOption {
                    export_value: String::new(),
                    display_value: value,
                });
            }
        } else {
            let mut by_export = HashMap::with_capacity(options.len());
            for (index, option) in options.iter().enumerate() {
                by_export
                    .entry(&option.export_value)
                    .and_modify(|idx| *idx = None)
                    .or_insert(Some(index));
            }
            for value in values {
                match by_export.get(&value) {
                    Some(Some(index)) => {
                        selected.insert(*index);
                    }
                    Some(None) => return Ok(false),
                    None if combo => custom = Some(value),
                    None => {}
                }
            }
        }
    }
    if single && selected.len() > 1 {
        return Ok(false);
    }

    // Keep only paintable text on the temporary annotation. No indirect field
    // values or option arrays can survive as orphan objects in the final slice.
    let label = |value: &str| {
        text_object(
            &value
                .replace("\r\n", " ")
                .replace(['\r', '\n', '\u{2028}', '\u{2029}'], " "),
        )
    };
    if combo {
        let value = selected
            .first()
            .map(|&i| options[i].display_value.as_str())
            .or(custom.as_deref());
        if value.is_none() && options.is_empty() {
            return Ok(false);
        }
        output.set("V", label(value.unwrap_or_default()));
    } else {
        if options.is_empty() {
            return Ok(false);
        }
        if let Some(Object::Integer(top)) = inherited_value(target, chain, b"TI")? {
            if top >= 0 && top < options.len() as i64 {
                output.set("TI", top);
            }
        }
        output.set(
            "Opt",
            options
                .into_iter()
                .map(|option| label(&option.display_value))
                .collect::<Vec<_>>(),
        );
        output.set(
            "I",
            selected
                .into_iter()
                .map(|i| Object::Integer(i as i64))
                .collect::<Vec<_>>(),
        );
    }
    Ok(true)
}
