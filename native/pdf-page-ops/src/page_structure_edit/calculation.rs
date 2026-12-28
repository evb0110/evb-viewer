//! Follow only field references that can be resolved in the imported form.
use std::{collections::HashMap, ops::Range};

#[derive(Clone, Debug, PartialEq)]
enum Token<'a> {
    Word(&'a str),
    Text(Range<usize>),
    Mark(char),
}

pub(super) fn reads(script: &str, mut omitted: impl FnMut(&str) -> bool) -> bool {
    use Token::{Mark, Text, Word};
    tokens(script).is_some_and(|items| items.windows(4).any(|call| {
        matches!(call, [Word("getField"), Mark('('), Text(name), Mark(')')] if omitted(&script[name.clone()]))
    }))
}

/// A bare variable can refer to a field cached by the first document. Accept
/// only self-contained expressions, literal field reads and standard helpers.
/// Returning None leaves the saved field value in place without the action.
pub(super) fn follow_renames(script: &str, renames: &HashMap<String, String>) -> Option<String> {
    follow_fields(script, |name| renamed_field(name, renames))
}

pub(super) fn follow_fields(
    script: &str,
    mut resolve: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    use Token::{Mark, Text, Word};
    let tokens = tokens(script)?;
    let mut rest = tokens.as_slice();
    let mut followed = String::new();
    let mut start = 0;
    let mut rename = |literal: &Range<usize>, list: bool| {
        let name = &script[literal.clone()];
        if name.contains('\\') {
            return None;
        }
        followed.push_str(&script[start..literal.start]);
        if list {
            for (i, field) in name.split(',').enumerate() {
                if i != 0 {
                    followed.push(',');
                }
                followed.push_str(&resolve(field.trim())?);
            }
        } else {
            followed.push_str(&resolve(name)?);
        }
        start = literal.end;
        Some(())
    };
    while !rest.is_empty() {
        rest = match rest {
            [Word("event"), Mark('.'), Word("value" | "rc"), tail @ ..] => tail,
            [Word("this"), Mark('.'), Word("getField" | "AFSimple_Calculate"), ..] => &rest[2..],
            [Word("getField"), Mark('('), Text(name), Mark(')'), Mark('.'), Word("value" | "valueAsString"), tail @ ..] =>
            {
                rename(name, false)?;
                tail
            }
            [Word("AFSimple_Calculate"), Mark('('), Text(_), Mark(','), args @ ..] => match args {
                [Text(list), Mark(')'), tail @ ..] => {
                    rename(list, true)?;
                    tail
                }
                [Word("new"), Word("Array"), Mark('('), fields @ ..]
                | [Word("Array"), Mark('('), fields @ ..]
                | [Mark('['), fields @ ..] => {
                    let mut fields = fields;
                    loop {
                        match fields {
                            [Text(name), Mark(','), more @ ..] => {
                                rename(name, false)?;
                                fields = more;
                            }
                            [Text(name), Mark(')' | ']'), Mark(')'), tail @ ..] => {
                                rename(name, false)?;
                                break tail;
                            }
                            _ => return None,
                        }
                    }
                }
                _ => return None,
            },
            [Word(
                "Number"
                | "parseFloat"
                | "parseInt"
                | "AFMakeNumber"
                | "AFNumber_Keystroke"
                | "AFPercent_Keystroke"
                | "AFDate_Keystroke"
                | "AFDate_KeystrokeEx"
                | "AFTime_Keystroke"
                | "AFTime_KeystrokeEx"
                | "AFSpecial_Keystroke"
                | "AFSpecial_KeystrokeEx"
                | "AFNumber_Format"
                | "AFPercent_Format"
                | "AFDate_Format"
                | "AFDate_FormatEx"
                | "AFTime_Format"
                | "AFTime_FormatEx"
                | "AFSpecial_Format"
                | "AFRange_Validate",
            ), Mark('('), tail @ ..] => tail,
            [Word("true" | "false" | "null"), tail @ ..] => tail,
            [Word(n), tail @ ..] if n.bytes().all(|b| b.is_ascii_digit()) => tail,
            [Text(_)
            | Mark(
                '(' | ')' | ',' | ';' | '=' | '+' | '-' | '*' | '/' | '%' | '>' | '<' | '!' | '?'
                | ':' | '&' | '|',
            ), tail @ ..] => tail,
            _ => return None,
        };
    }
    followed.push_str(&script[start..]);
    Some(followed)
}

/// The new name of the field `name`, which may be a child (`form.total`) or one widget (`total#1`).
pub(super) fn renamed_field(name: &str, renames: &HashMap<String, String>) -> Option<String> {
    let top = name.split('.').next()?;
    let top = if renames.contains_key(top) {
        top
    } else {
        top.split('#').next()?
    };
    Some(format!("{}{}", renames.get(top)?, &name[top.len()..]))
}

/// `None` when the script does not end where a token must, or uses a template string.
fn tokens(script: &str) -> Option<Vec<Token<'_>>> {
    let mut tokens = Vec::new();
    let mut at = 0;
    while let Some(next) = script[at..].chars().next() {
        let start = at;
        let rest = &script[at..];
        at += next.len_utf8();
        if next.is_whitespace() {
        } else if rest.starts_with("//") {
            at = start
                + rest
                    .find(['\n', '\r', '\u{2028}', '\u{2029}'])
                    .unwrap_or(rest.len());
        } else if let Some(comment) = rest.strip_prefix("/*") {
            at = start + 2 + comment.find("*/")? + 2;
        } else if matches!(next, '"' | '\'') {
            let end = literal_end(rest, next)?;
            tokens.push(Token::Text(start + 1..start + end));
            at = start + end + 1;
        } else if next == '/' && starts_pattern(tokens.last()) {
            return None;
        } else if is_word(next) {
            let end = rest.find(|next| !is_word(next)).unwrap_or(rest.len());
            tokens.push(Token::Word(&rest[..end]));
            at = start + end;
        } else if next == '`' || next == '\\' {
            return None;
        } else {
            tokens.push(Token::Mark(next));
        }
    }
    Some(tokens)
}

fn is_word(letter: char) -> bool {
    letter.is_alphanumeric() || matches!(letter, '_' | '$')
}

/// Whether a slash after `last` starts a regular expression rather than divides.
fn starts_pattern(last: Option<&Token>) -> bool {
    match last {
        None | Some(Token::Word("return" | "typeof")) => true,
        Some(Token::Mark(mark)) => !matches!(mark, ')' | ']' | '}'),
        Some(_) => false,
    }
}

/// Where the quoted string that opens `text` closes.
fn literal_end(text: &str, close: char) -> Option<usize> {
    let mut letters = text.char_indices().skip(1);
    while let Some((at, letter)) = letters.next() {
        match letter {
            '\\' => {
                letters.next()?;
            }
            '\n' | '\r' => return None,
            letter if letter == close => return Some(at),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follow(script: &str) -> Option<String> {
        let renames = [("A", "A+1"), ("form", "form+2"), ("B", "B")]
            .map(|(old, new)| (old.to_owned(), new.to_owned()));
        follow_renames(script, &HashMap::from(renames))
    }

    #[test]
    fn a_script_reads_the_renamed_fields() {
        for (script, expected) in [
            (
                r#"AFSimple_Calculate("SUM", new Array ("A", "B", "form.x"));"#,
                r#"AFSimple_Calculate("SUM", new Array ("A+1", "B", "form+2.x"));"#,
            ),
            (
                r#"AFSimple_Calculate("PRD", ["A", "B"]);"#,
                r#"AFSimple_Calculate("PRD", ["A+1", "B"]);"#,
            ),
            (
                r#"AFSimple_Calculate("SUM", "A, B, form.x");"#,
                r#"AFSimple_Calculate("SUM", "A+1,B,form+2.x");"#,
            ),
            (
                "/** BVCALC A*B EVCALC **/ event.value=AFMakeNumber(getField(\"A\").value) / 2 / 3;",
                "/** BVCALC A*B EVCALC **/ event.value=AFMakeNumber(getField(\"A+1\").value) / 2 / 3;",
            ),
            (
                r#"event.rc = Number(event.value) >= Number(this.getField("A").value);"#,
                r#"event.rc = Number(event.value) >= Number(this.getField("A+1").value);"#,
            ),
            (
                r#"AFSimple_Calculate("SUM", "form.x,form.y,A");"#,
                r#"AFSimple_Calculate("SUM", "form+2.x,form+2.y,A+1");"#,
            ),
            ("event.value = 1;", "event.value = 1;"),
        ] {
            assert_eq!(follow(script).as_deref(), Some(expected), "{script}");
        }
    }

    #[test]
    fn a_script_that_may_read_any_field_is_not_followed() {
        for script in [
            r#"event.value = getField("line" + 1).value;"#,
            "event.value = getField(name).value;",
            r#"var read = this.getField; event.value = read("A").value;"#,
            r#"event.value = getField("\x41").value;"#,
            r#"AFSimple_Calculate("SUM", names);"#,
            r#"event.value = getField("missing").value;"#,
            r#"var doc=this; event.value=doc["getField"]("A").value;"#,
            r#"event.value=event.target.name==="Total"?1:0;"#,
            r#"function twice(x) { return (x * 2); } event.value = twice(getField("A").value);"#,
            "calculateInvoice();",
            "this.calculateInvoice();",
            "event.value = this.getNthFieldName(0);",
            r#"eval("x");"#,
            r#"this["getField"]("A");"#,
            "event.value = `x`;",
            r#"event.value = "open"#,
        ] {
            assert_eq!(follow(script), None, "{script}");
        }
    }
}
