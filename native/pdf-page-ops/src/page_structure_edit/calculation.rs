//! The field names in calculation scripts of imported fields that were renamed.
use std::{collections::HashMap, ops::Range};

/// Functions a calculation may call that read no field by name.
const PLAIN_CALLS: [&str; 18] = [
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "return",
    "typeof",
    "Number",
    "String",
    "Boolean",
    "Array",
    "Object",
    "Date",
    "RegExp",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
];

#[derive(Clone, Debug, PartialEq)]
enum Token<'a> {
    Word(&'a str),
    /// The inside of a string literal.
    Text(Range<usize>),
    Mark(char),
    Pattern,
}

/// `script` with the names of renamed fields replaced. `renames` gives the new name of each
/// top-level field. `None` when the script may read a field in a way that cannot be followed: run
/// under the new names, it would take another document's values.
pub(super) fn follow_renames(
    script: &str,
    renames: &HashMap<String, String>,
    dropped_scripts: bool,
) -> Option<String> {
    let tokens = tokens(script)?;
    if dropped_scripts && !self_contained(&tokens) {
        return None;
    }
    let declared: Vec<&str> = tokens
        .windows(2)
        .filter_map(|pair| match pair {
            [Token::Word("function"), Token::Word(name)] => Some(*name),
            _ => None,
        })
        .collect();
    let mark = |at: usize, mark: char| tokens.get(at) == Some(&Token::Mark(mark));
    let word = |at: usize, word: &str| tokens.get(at) == Some(&Token::Word(word));
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut rename = |literal: &Range<usize>, list: bool| {
        let name = &script[literal.clone()];
        if name.contains('\\') {
            return None;
        }
        let field = |name: &str| {
            renamed_field(name, renames).or_else(|| (!dropped_scripts).then(|| name.to_owned()))
        };
        let renamed = if list && name.contains(',') {
            name.split(',')
                .map(|name| field(name.trim()))
                .collect::<Option<Vec<_>>>()?
                .join(",")
        } else {
            field(name)?
        };
        edits.push((literal.clone(), renamed));
        Some(())
    };
    for (at, token) in tokens.iter().enumerate() {
        let Token::Word(name) = token else {
            continue;
        };
        let of_document = at >= 2 && mark(at - 1, '.') && word(at - 2, "this");
        let method = at >= 1 && mark(at - 1, '.') && !of_document;
        let called = mark(at + 1, '(');
        match *name {
            "getField" => {
                let Some(Token::Text(literal)) = tokens.get(at + 2).filter(|_| called) else {
                    return None;
                };
                if !mark(at + 3, ')') {
                    return None;
                }
                rename(literal, false)?;
            }
            "AFSimple_Calculate" if called && !method => {
                let mut open = 1;
                let mut second = false;
                for token in &tokens[at + 2..] {
                    match token {
                        Token::Mark('(' | '[') => open += 1,
                        Token::Mark(')' | ']') => open -= 1,
                        Token::Mark(',') => second = true,
                        Token::Text(literal) if second => rename(literal, open == 1)?,
                        Token::Text(_) | Token::Word("new" | "Array") => {}
                        _ => return None,
                    }
                    if open == 0 {
                        break;
                    }
                }
            }
            "eval" | "Function" | "getNthFieldName" | "resetForm" => return None,
            "this" if mark(at + 1, '[') => return None,
            name if called
                && !method
                && !name.starts_with("AF")
                && !PLAIN_CALLS.contains(&name)
                && !declared.contains(&name)
                && name != "function" =>
            {
                return None
            }
            _ => {}
        }
    }
    let mut followed = script.to_owned();
    for (literal, name) in edits.into_iter().rev() {
        followed.replace_range(literal, &name);
    }
    Some(followed)
}

/// Without its document initializer, even a plain variable can refer to another
/// invoice's field. Admit only arithmetic on literals, the event value, literal
/// field reads and standard form helpers. The caller checks each field name.
fn self_contained(mut tokens: &[Token<'_>]) -> bool {
    use Token::{Mark, Text, Word};
    while !tokens.is_empty() {
        tokens = match tokens {
            [Word("event"), Mark('.'), Word("value"), rest @ ..] => rest,
            [Word("this"), Mark('.'), Word("getField" | "AFSimple_Calculate"), ..] => &tokens[2..],
            [Word("getField"), Mark('('), Text(_), Mark(')'), Mark('.'), Word("value" | "valueAsString"), rest @ ..] => {
                rest
            }
            [Word(
                "Number" | "parseFloat" | "parseInt" | "AFMakeNumber" | "AFSimple_Calculate"
                | "Array",
            ), Mark('('), rest @ ..] => rest,
            [Word("new"), Word("Array"), ..] => &tokens[1..],
            [Word(n), rest @ ..] if n.bytes().all(|b| b.is_ascii_digit()) => rest,
            [Mark(','), Mark('['), rest @ ..] => rest,
            [Text(_) | Mark('(' | ')' | ']' | ',' | ';' | '=' | '+' | '-' | '*' | '/' | '%'), rest @ ..] => {
                rest
            }
            _ => return false,
        };
    }
    true
}

/// The new name of the field `name`, which may be a child (`form.total`) or one widget (`total#1`).
fn renamed_field(name: &str, renames: &HashMap<String, String>) -> Option<String> {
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
            at = start + rest.find(['\n', '\r']).unwrap_or(rest.len());
        } else if let Some(comment) = rest.strip_prefix("/*") {
            at = start + 2 + comment.find("*/")? + 2;
        } else if matches!(next, '"' | '\'') {
            let end = literal_end(rest, next)?;
            tokens.push(Token::Text(start + 1..start + end));
            at = start + end + 1;
        } else if next == '/' && starts_pattern(tokens.last()) {
            at = start + literal_end(rest, '/')? + 1;
            tokens.push(Token::Pattern);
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

/// Where the literal that opens `text` closes. A slash inside a class does not close a pattern.
fn literal_end(text: &str, close: char) -> Option<usize> {
    let mut class = false;
    let mut letters = text.char_indices().skip(1);
    while let Some((at, letter)) = letters.next() {
        match letter {
            '\\' => {
                letters.next()?;
            }
            '\n' | '\r' => return None,
            '[' if close == '/' => class = true,
            ']' => class = false,
            letter if letter == close && !class => return Some(at),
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
        follow_renames(script, &HashMap::from(renames), false)
    }

    #[test]
    fn a_script_reads_the_renamed_fields() {
        for (script, expected) in [
            (
                r#"AFSimple_Calculate("SUM", new Array ("A", "B", "form.x"));"#,
                r#"AFSimple_Calculate("SUM", new Array ("A+1", "B", "form+2.x"));"#,
            ),
            (
                r#"AFSimple_Calculate("PRD", ["A", "other"]);"#,
                r#"AFSimple_Calculate("PRD", ["A+1", "other"]);"#,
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
                r#"var s = this.getField('A#0').value.replace(/[/"]/g, "A"); // it's "A"
                   event.value = Math.round(Number(s));"#,
                r#"var s = this.getField('A+1#0').value.replace(/[/"]/g, "A"); // it's "A"
                   event.value = Math.round(Number(s));"#,
            ),
            (
                r#"function twice(x) { return (x * 2); } event.value = twice(getField("A").value);"#,
                r#"function twice(x) { return (x * 2); } event.value = twice(getField("A+1").value);"#,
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
