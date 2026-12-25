use super::*;
use unicode_normalization::UnicodeNormalization;

const GROUPS: &[&str] = &[
    "AАΑа",
    "aа",
    "BВΒвЬь",
    "bЬь",
    "CСϹcсϲ",
    "EЕΕе",
    "eе",
    "ëё",
    "HНΗни",
    "IІΙlӀӏ",
    "iі",
    "JЈ",
    "jј",
    "KКΚк",
    "kкκ",
    "MМΜм",
    "NΝ",
    "nп",
    "OОΟoоο",
    "PРΡр",
    "pрρ",
    "rг",
    "SЅsѕ",
    "TТΤт",
    "uи",
    "vνυ",
    "XХΧxхχ",
    "YУΥу",
    "yу",
    "ZΖ",
];
fn alike(a: char, b: char) -> bool {
    a == b || GROUPS.iter().any(|g| g.contains(a) && g.contains(b))
}

/// Shapes too different to confuse inside a word, though not on their own.
const SINGLE: &[&str] = &["aα", "iι", "nη", "tτ", "uμυ", "wω", "yγ"];

/// The only letter of a reading, without its accents.
fn single(s: &[char]) -> Option<char> {
    let mut letters = s.iter().copied().filter(|&c| letter(c));
    let first = letters.next()?;
    letters.next().is_none().then(|| first.nfd().next())?
}

/// The pairs that differ enough to tell apart in a label such as "a1".
const LABEL: &[&str] = &["aα", "nη", "wω"];

/// A single Greek letter that a Latin model read as its own. The reverse is not
/// a mistake: Latin text is full of Greek symbols. Every other character must
/// be the same in the same place. With a digit it is a label, which can be
/// Latin in Greek text too, so there the letter must be plain and distinct.
fn latinized(latin: &[char], greek: &[char]) -> bool {
    let (Some(a), Some(b)) = (single(latin), single(greek)) else {
        return false;
    };
    let joined = |groups: &[&str]| groups.iter().any(|g| g.contains(a) && g.contains(b));
    let shape = if latin.iter().any(|&c| number(c)) {
        joined(LABEL) && greek.contains(&b) && !greek.iter().any(|&c| mark(c))
    } else {
        alike(a, b) || joined(SINGLE)
    };
    let plain = |s: &[char]| -> Vec<char> { s.iter().copied().filter(|&c| !mark(c)).collect() };
    let (latin, greek) = (plain(latin), plain(greek));
    shape
        && Script::of(a) == Some(Script::Latin)
        && Script::of(b) == Some(Script::Greek)
        && latin.len() == greek.len()
        && latin
            .iter()
            .zip(&greek)
            .all(|(&x, &y)| x == y || letter(x) && letter(y))
}

fn pair(c: char, s: &[char]) -> bool {
    let [a, b, ..] = *s else { return false };
    match c {
        'л' | 'Л' => alike('J', a) && alike('I', b),
        'ы' | 'Ы' => (alike('b', a) || c == 'Ы' && alike('B', a)) && alike('I', b),
        'ю' | 'Ю' => alike('I', a) && alike('O', b),
        _ => false,
    }
}

fn similar(a: &[char], b: &[char]) -> bool {
    // Follow only reachable positions. A glyph can match one or two letters.
    let mut todo = vec![(0, 0)];
    let mut seen = HashSet::new();
    while let Some((i, j)) = todo.pop() {
        if i == a.len() && j == b.len() {
            return true;
        }
        if i == a.len() || j == b.len() || !seen.insert((i, j)) {
            continue;
        }
        if alike(a[i], b[j]) {
            todo.push((i + 1, j + 1))
        }
        if pair(a[i], &b[j..]) {
            todo.push((i + 1, j + 2))
        }
        if pair(b[j], &a[i..]) {
            todo.push((i + 2, j + 1))
        }
    }
    false
}

fn pieces(s: &Span, id: usize) -> Vec<&Piece> {
    let mut ps: Vec<_> = s.pieces.iter().filter(|p| p.pass == id).collect();
    ps.sort_by_key(|p| p.order);
    ps
}

fn reading(s: &Span, id: usize) -> Option<Vec<char>> {
    let mut t = String::new();
    for p in pieces(s, id) {
        if !p.owned() && p.word.text.chars().any(letter) {
            return None;
        }
        t.push_str(&p.word.text)
    }
    t.chars()
        .any(letter)
        .then(|| t.nfc().filter(|c| !c.is_whitespace()).collect())
}

pub(super) fn candidates(s: &Span) -> Vec<usize> {
    let Some(id) = s.winner else { return vec![] };
    if s.scores.len() < 2 {
        return vec![];
    }
    let Some(a) = reading(s, id) else {
        return vec![];
    };
    let mut ids = vec![id];
    for (&j, &score) in &s.scores {
        if j != id
            && reading(s, j).is_some_and(|b| similar(&a, &b) || score >= 75. && latinized(&a, &b))
        {
            ids.push(j)
        }
    }
    if ids.len() == 1 {
        ids.clear()
    }
    ids
}

/// Whether the readings are alike only as single letters.
fn weak(s: &Span) -> bool {
    let [id, others @ ..] = s.alike.as_slice() else {
        return false;
    };
    let Some(a) = reading(s, *id) else {
        return false;
    };
    others
        .iter()
        .all(|&j| reading(s, j).is_some_and(|b| !similar(&a, &b)))
}

fn roman(s: &str) -> bool {
    if s.len() < 2 {
        return false;
    }
    let tail = s.trim_start_matches('X');
    s.len() - tail.len() <= 3
        && matches!(
            tail,
            "" | "I" | "II" | "III" | "IV" | "V" | "VI" | "VII" | "VIII" | "IX"
        )
}

fn known(d: &HashSet<String>, word: &str) -> bool {
    let lower = word.to_lowercase();
    let mut chars = lower.chars();
    d.contains(word)
        || d.contains(&lower)
        || chars
            .next()
            .is_some_and(|first| d.contains(&(first.to_uppercase().to_string() + chars.as_str())))
}

fn dictionary(s: &Span, passes: &[Reading]) -> Option<usize> {
    let mut found = None;
    let mut ambiguous = false;
    for &id in &s.alike {
        let words: Vec<_> = pieces(s, id)
            .into_iter()
            .map(|p| {
                p.word
                    .text
                    .nfc()
                    .collect::<String>()
                    .trim_matches(|c| !letter(c))
                    .to_owned()
            })
            .filter(|w| !w.is_empty())
            .collect();
        let joined = words.concat();
        if passes[id].script == Script::Latin && roman(&joined) {
            return Some(id);
        }
        if let Some(d) = &passes[id].lexicon {
            if letters(&joined) >= 4 && (known(d, &joined) || words.iter().all(|w| known(d, w))) {
                ambiguous |= found.is_some();
                found = Some(id)
            }
        } else {
            ambiguous = true
        }
    }
    if ambiguous {
        None
    } else {
        found
    }
}

pub(super) fn resolve(spans: &mut [Span], dominant: Option<usize>, passes: &[Reading]) {
    let mut before = None;
    let mut next = vec![None; spans.len()];
    let mut after = None;
    for (i, s) in spans.iter().enumerate().rev() {
        next[i] = after;
        if s.winner.is_some() && s.alike.is_empty() {
            after = s.winner
        }
    }
    for (i, s) in spans.iter_mut().enumerate() {
        if s.alike.is_empty() {
            before = s.winner.or(before);
            continue;
        }
        if let Some(id) = dictionary(s, passes) {
            s.winner = Some(id);
            continue;
        }
        if before.is_some() && next[i].is_some() && before != next[i] {
            continue;
        }
        // An English line may open with "a" before a Greek word.
        let near = before.or(next[i]);
        if near.is_some() && dominant.is_some() && near != dominant && weak(s) {
            continue;
        }
        if let Some(id) = [near, dominant]
            .into_iter()
            .flatten()
            .find(|id| s.alike.contains(id))
        {
            s.winner = Some(id)
        }
    }
}
