//! One vote per spread. A PDF page label names the whole sheet, never its two
//! halves. Only positioned folios can establish which leaf comes first.
use evb_native_support::job::is_io_failure;
use evb_ocr_policy::{Direction, Script};
use evb_pdf_page_ops::ScanSource;
use serde_json::Value;

#[derive(Default)]
struct Evidence {
    script: Option<Script>,
    bodies: usize,
    numbers: usize,
    first: Option<(u32, u32, bool)>,
}

impl Evidence {
    fn observe(&mut self, page: u32, [x, y, w, h]: [f64; 4], content: &Value) -> Option<()> {
        if content["hasUnmappedText"] == true
            || content["hasUnsupportedActualText"] == true
            || w <= 0.
            || h <= 0.
        {
            return None;
        }
        let mut letters = [0; 2];
        let mut numbers = [None; 2];
        for item in content["items"].as_array()? {
            let text = item["str"].as_str()?.trim();
            if text.is_empty() {
                continue;
            }
            let transform = &item["transform"];
            if item["dir"] == "ttb"
                || transform[1].as_f64()?.abs() > transform[0].as_f64()?.abs() * 0.1
            {
                return None;
            }
            let u = (transform[4].as_f64()? - x) / w;
            let v = (transform[5].as_f64()? - y) / h;
            if !(0.0..=1.).contains(&u) || !(0.0..=1.).contains(&v) {
                continue;
            }
            let side = usize::from(u >= 0.5);
            if let (false, Ok(n)) = ((0.14..=0.86).contains(&v), text.parse::<u32>()) {
                if numbers[side].replace(n).is_some() {
                    return None;
                }
            }
            for c in text.chars().filter(|c| c.is_alphabetic()) {
                let script = Script::of(c)?;
                if *self.script.get_or_insert(script) != script {
                    return None;
                }
                letters[side] += 1;
            }
        }
        if let [Some(left), Some(right)] = numbers {
            if left.abs_diff(right) != 1 {
                return None;
            }
            let low = left.min(right);
            let rtl = right < left;
            let (start, base, reverse) = *self.first.get_or_insert((page, low, rtl));
            if reverse != rtl || low.checked_sub(base)? != (page - start).checked_mul(2)? {
                return None;
            }
            self.numbers += 1;
        }
        if letters.into_iter().all(|n| n >= 40) {
            self.bodies += 1;
        }
        Some(())
    }

    fn decision(&self) -> Option<&'static str> {
        let script = self.script.map(|s| s.direction() == Direction::Rtl);
        let rtl = if let Some((_, _, rtl)) = self.first {
            if script.is_some_and(|s| s != rtl) || (self.numbers < 2 && self.bodies < 2) {
                return None;
            }
            rtl
        } else {
            if self.bodies < 2 {
                return None;
            }
            script?
        };
        Some(if rtl { "rtl" } else { "ltr" })
    }
}

pub(super) fn detect(
    source: &mut ScanSource<'_>,
    spreads: &[(u32, [f64; 4])],
) -> crate::Result<Option<&'static str>> {
    if spreads.len() < 2 {
        return Ok(None);
    }
    let mut evidence = Evidence::default();
    let n = spreads.len().min(6);
    for i in 0..n {
        let (page, bounds) = spreads[i * (spreads.len() - 1) / (n - 1)];
        let content = match source.text_items(page) {
            Ok(content) => content,
            Err(error) if is_io_failure(error.as_ref()) => return Err(error),
            Err(_) => return Ok(None),
        };
        if evidence.observe(page, bounds, &content).is_none() {
            return Ok(None);
        }
    }
    Ok(evidence.decision())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn decide(pairs: &[(&str, &str)]) -> Option<&'static str> {
        let mut evidence = Evidence::default();
        for (i, (l, r)) in pairs.iter().enumerate() {
            let item = |x, text: &str| json!({"str":text,"transform":[1,0,0,1,x,5]});
            evidence.observe(
                i as u32,
                [0., 0., 100., 100.],
                &json!({"items":[item(25,l),item(75,r)]}),
            )?;
        }
        evidence.decision()
    }
    #[test]
    fn consecutive_pairs_must_agree() {
        assert_eq!(decide(&[("2", "1"), ("4", "3")]), Some("rtl"));
        assert_eq!(decide(&[("1", "2"), ("3", "4")]), Some("ltr"));
        assert_eq!(decide(&[("2", "1"), ("3", "4")]), None);
        assert_eq!(decide(&[("2", "1"), ("8", "7")]), None);
        assert_eq!(decide(&[("2", "1")]), None);
    }
    #[test]
    fn require_both_bodies_and_no_opposing_script() {
        let rtl = "ספר ".repeat(20);
        let ltr = "book ".repeat(20);
        assert_eq!(decide(&[("", ""), (&rtl, &rtl), (&rtl, &rtl)]), Some("rtl"));
        assert_eq!(decide(&[(&rtl, &rtl), (&rtl, &ltr)]), None);
        assert_eq!(decide(&[(&rtl, ""), (&rtl, "")]), None);
        assert_eq!(decide(&[("日本語", "日本語"); 2]), None);
    }
}
