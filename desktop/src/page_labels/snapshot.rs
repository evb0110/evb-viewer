//! The read-only snapshot exposed by createDocumentAgentPageLabels.ts.
//! Keep the reader's compact ranges. Only small, unshortened documents also
//! expose the compatibility array. Never expand an unbounded numbering run.
use super::{PageLabels, Segment, Style};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

const MAX_LABELS: usize = 200;
const MAX_SAMPLES: usize = 40;

impl Segment {
    fn range(&self) -> Value {
        let style = self.style.map(|s| match s {
            Style::Decimal => "D",
            Style::UpperRoman => "R",
            Style::LowerRoman => "r",
            Style::UpperLetters => "A",
            Style::LowerLetters => "a",
        });
        json!({"startPage": self.start_page, "style": style, "prefix": self.prefix,
               "startNumber": self.start_number})
    }

    fn snapshot(&self) -> Value {
        let mut segment = self.range();
        segment["endPage"] = self.end_page.into();
        segment["pageCount"] = (self.end_page - self.start_page + 1).into();
        segment["startLabel"] = self.display(self.start_page).into();
        segment["endLabel"] = self.display(self.end_page).into();
        segment
    }
}

impl PageLabels {
    /// Called on the request thread with a checked PDF tab and a positive page count.
    pub fn agent_snapshot(&self, total: usize) -> Value {
        let implicit = Segment {
            start_page: 1,
            end_page: total,
            style: Some(Style::Decimal),
            prefix: String::new(),
            start_number: 1,
        };
        let segments = if self.present() {
            &self.segments[..]
        } else {
            std::slice::from_ref(&implicit)
        };
        let display = |page| self.segment(page).unwrap_or(&implicit).display(page);
        let labels = (total <= MAX_LABELS
            && segments.iter().all(|s| {
                [s.start_page, s.end_page]
                    .into_iter()
                    .all(|p| s.matches(p, &s.display(p), false))
            }))
        .then(|| (1..=total).map(display).collect::<Vec<_>>());
        let (issues, duplicate_count) = issues(segments, labels.as_deref());
        let mut pages = BTreeSet::new();
        for (start, end) in
            std::iter::once((1, total)).chain(segments.iter().map(|s| (s.start_page, s.end_page)))
        {
            pages.extend(
                [start, start + 1, end - 1, end]
                    .into_iter()
                    .filter(|p| (1..=total).contains(p)),
            );
            if pages.len() >= MAX_SAMPLES {
                break;
            }
        }
        let samples = pages
            .into_iter()
            .take(MAX_SAMPLES)
            .map(|p| json!({"page": p, "label": display(p)}))
            .collect::<Vec<_>>();
        let mode = if self.present() {
            "pdf-labels"
        } else {
            "physical-pages"
        };
        // The labels the views show. Dirty annotations alone do not make the
        // page labels dirty; an unsaved label edit does (M18).
        json!({
            "totalPages": total, "dirty": self.dirty, "isDefault": !self.present(),
            "summary": {"rangeCount": segments.len(), "firstLabel": display(1),
                "lastLabel": display(total), "duplicateLabelCount": duplicate_count,
                "duplicateLabelAnalysisComplete": duplicate_count.is_some()},
            "issues": issues, "samples": samples, "labels": labels,
            "ranges": segments.iter().map(Segment::range).collect::<Vec<_>>(),
            "segments": segments.iter().map(Segment::snapshot).collect::<Vec<_>>(),
            "viewerState": {"displayMode": mode, "expectedDisplayMode": mode, "labelsMaterialized": false,
                "lookup": if self.present() { "range-model" } else { "none" },
                "matchesMetadata": true, "resolved": true}
        })
    }
}

fn issues(segments: &[Segment], labels: Option<&[String]>) -> (Vec<Value>, Option<usize>) {
    let mut counts = HashMap::new();
    let mut order = Vec::new();
    let mut count = |label, n| {
        let entry = counts.entry(label).or_insert_with(|| {
            order.push(label);
            0usize
        });
        *entry += n;
    };
    let mut complete = true;
    if let Some(labels) = labels {
        for label in labels.iter().filter(|s| !s.is_empty()) {
            count(label.as_str(), 1);
        }
    } else {
        for segment in segments {
            if segment.style.is_some() {
                complete = false;
            } else if !segment.prefix.is_empty() {
                count(
                    segment.prefix.as_str(),
                    segment.end_page - segment.start_page + 1,
                );
            }
        }
    }
    let mut result = Vec::new();
    let mut duplicates = 0;
    for label in order {
        let n = counts[label];
        if n < 2 {
            continue;
        }
        duplicates += 1;
        if result.len() < 10 {
            let message = if complete {
                format!("Page label \"{label}\" appears on {n} pages.")
            } else {
                format!(
                    "Page label \"{label}\" appears on at least {n} pages; numbered ranges were not analyzed."
                )
            };
            result.push(
                json!({"severity": "info", "code": "duplicate_page_label", "message": message}),
            );
        }
    }
    if !complete {
        result.push(json!({"severity": "info", "code": "duplicate_page_label_analysis_incomplete",
            "message": "Duplicate page-label analysis is incomplete because numbered ranges were not expanded. A null count does not mean labels are unique."}));
    }
    for s in segments {
        if result.len() == 50 {
            break;
        }
        if s.style.is_none() && s.end_page > s.start_page {
            result.push(json!({"severity": "warning", "code": "repeated_literal_label_range",
                "page": s.start_page, "message": format!("Literal label \"{}\" repeats from page {} to {}.", s.prefix, s.start_page, s.end_page)}));
        }
    }
    (result, complete.then_some(duplicates))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_reads_printed_labels_and_distinguishes_duplicate_literals() {
        let model = PageLabels::from_report(
            json!([
                {"pageIndex": 0, "style": "r"},
                {"pageIndex": 2, "prefix": "plate"},
                {"pageIndex": 4, "prefix": "A-", "style": "D", "start": 90}
            ]),
            6,
        );
        let result = model.agent_snapshot(6);
        assert_eq!(
            result["labels"],
            json!(["i", "ii", "plate", "plate", "A-90", "A-91"])
        );
        assert_eq!(
            result["ranges"][2],
            json!({
                "startPage":5,"style":"D","prefix":"A-","startNumber":90
            })
        );
        assert_eq!(result["summary"]["duplicateLabelCount"], 1);
        assert_eq!(result["issues"][0]["code"], "duplicate_page_label");
        assert_eq!(result["issues"][1]["page"], 3);
        assert_eq!(result["segments"][1]["pageCount"], 2);
        assert_eq!(result["samples"][5]["label"], "A-91");
    }

    #[test]
    fn large_books_and_shortened_labels_stay_compact() {
        let large = PageLabels::default().agent_snapshot(50_000);
        assert!(large["labels"].is_null());
        assert_eq!(large["summary"]["lastLabel"], "50000");
        assert_eq!(large["samples"].as_array().unwrap().len(), 4);
        assert!(large["summary"]["duplicateLabelCount"].is_null());
        assert_eq!(large["summary"]["duplicateLabelAnalysisComplete"], false);
        let model = PageLabels::from_report(
            json!([
                {"pageIndex": 0, "style":"A", "start": 900_000_001}
            ]),
            3,
        );
        let shortened = model.agent_snapshot(3);
        assert!(shortened["labels"].is_null());
        assert!(
            shortened["summary"]["firstLabel"]
                .as_str()
                .unwrap()
                .ends_with('…')
        );
        assert_eq!(shortened["ranges"][0]["startNumber"], 900_000_001);
    }
}
