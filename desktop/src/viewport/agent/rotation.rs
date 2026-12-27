//! Resolve physical pages once, before a preview or any pending editor is committed.
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

pub(super) struct Rotation {
    /// Zero-based indices, as PageOp takes them.
    pub pages: Vec<u32>,
    /// Clockwise delta, never an absolute orientation.
    pub angle: u16,
}

impl Rotation {
    pub fn plan(
        input: &Map<String, Value>,
        clockwise: bool,
        total: u32,
        selected: impl FnOnce() -> Vec<u32>,
    ) -> Result<Self, String> {
        let degrees = match input.get("angle") {
            None => 90,
            Some(value) => match value.as_u64() {
                Some(n @ (90 | 180 | 270)) => n as u16,
                _ => return Err("Use a relative angle of 90, 180 or 270 degrees.".into()),
            },
        };
        let angle = if clockwise { degrees } else { 360 - degrees };
        let mut pages = BTreeSet::new();
        let mut add = |page: u32| {
            if !(1..=total).contains(&page) {
                return Err(format!("PDF page {page} is outside 1–{total}."));
            }
            if !pages.insert(page - 1) {
                return Err(format!("PDF page {page} was specified twice."));
            }
            Ok(())
        };
        match (input.get("pages"), input.get("range")) {
            (None, None) => pages.extend(selected()),
            (Some(Value::Array(list)), None) => {
                for item in list {
                    add(item
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or("Use whole PDF page numbers starting at 1.")?)?;
                }
            }
            (None, Some(Value::String(range))) => {
                for part in range.split(',') {
                    let (first, last) = crate::page_range::ends(part, total)
                        .filter(|(first, last)| first <= last)
                        .ok_or_else(|| {
                            format!(
                                "Use ascending PDF page ranges within 1–{total}, such as 2-4,7."
                            )
                        })?;
                    for page in first..=last {
                        add(page)?;
                    }
                }
            }
            _ => return Err("Supply either pages or range, not both.".into()),
        }
        if pages.is_empty() {
            return Err("Name the PDF pages to rotate or select thumbnails first.".into());
        }
        Ok(Self {
            pages: pages.into_iter().collect(),
            angle,
        })
    }

    pub fn reply(&self) -> Value {
        let pages = self.pages.iter().map(|p| p + 1).collect::<Vec<_>>();
        json!({"selectedPages":pages,"clockwiseDegrees":self.angle})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_rotation_never_falls_back_to_selected_thumbnails() {
        let plan = |v: Value| Rotation::plan(v.as_object().unwrap(), false, 8, || vec![1]);
        let turn = plan(json!({"range":"3,5–6"})).unwrap();
        assert_eq!(
            turn.reply(),
            json!({"selectedPages":[3,5,6],"clockwiseDegrees":270})
        );
        assert_eq!(
            plan(json!({"pages":[7,1],"angle":180})).unwrap().pages,
            [0, 6]
        );
        assert_eq!(plan(json!({})).unwrap().pages, [1]);
        for invalid in [
            json!({"pages":[]}),
            json!({"pages":[1,1]}),
            json!({"pages":[1,9]}),
            json!({"range":"1-2,2-3"}),
            json!({"range":"7-2"}),
            json!({"pages":[2.5]}),
            json!({"range":"0"}),
            json!({"range":"4","pages":[1]}),
            json!({"angle":45}),
        ] {
            assert!(plan(invalid.clone()).is_err(), "{invalid}");
        }
    }
}
