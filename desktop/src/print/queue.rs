//! Query the CUPS destination for the settings it accepts. Keep job options local to one submission.
#[derive(Clone, Debug, Default)]
pub(crate) struct Queue {
    pub name: String,
    pub paper: Vec<String>,
    pub sides: Vec<&'static str>,
    pub copies: Option<(i32, i32, i32)>,
    #[cfg(target_os = "linux")]
    pub ipp_uri: Option<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub(crate) struct Destination {
    pub name: String,
    pub paper: Option<String>,
    pub sides: Option<String>,
    pub copies: Option<u32>,
    #[cfg(target_os = "linux")]
    #[serde(skip)]
    pub ipp_uri: Option<String>,
}

#[cfg(any(target_os = "linux", test))]
impl Queue {
    pub(crate) fn from_listing(name: String, listing: &str) -> Self {
        let mut queue = Queue {
            name,
            ..Queue::default()
        };
        for line in listing.lines() {
            let Some((key, values)) = line.split_once(':') else {
                continue;
            };
            let key = key.split('/').next().unwrap_or_default().trim();
            // Leave the printer default implicit, including on queues without
            // a starred value. Send only an explicit user choice.
            for word in values.split_whitespace() {
                let value = word.strip_prefix('*').unwrap_or(word);
                queue.add_choice(key, value);
            }
        }
        queue
    }

    fn add_choice(&mut self, key: &str, value: &str) {
        match key {
            "PageSize" | "media" | "media-supported"
                if !value.is_empty()
                    && value.len() <= 255
                    && !value.starts_with("Custom.")
                    && value
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                    && !self.paper.iter().any(|v| v == value) =>
            {
                self.paper.push(value.to_owned());
            }
            "Duplex" | "sides" | "sides-supported" => {
                let side = match value {
                    "None" | "one-sided" => "one-sided",
                    "DuplexNoTumble" | "two-sided-long-edge" => "two-sided-long-edge",
                    "DuplexTumble" | "two-sided-short-edge" => "two-sided-short-edge",
                    _ => return,
                };
                if !self.sides.contains(&side) {
                    self.sides.push(side);
                }
            }
            _ => {}
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) const ATTRIBUTES: &str = r#"{
    OPERATION Get-Printer-Attributes
    GROUP operation
    ATTR charset attributes-charset utf-8
    ATTR language attributes-natural-language en
    ATTR uri printer-uri $uri
    ATTR keyword requested-attributes copies-supported,copies-default,media-supported,sides-supported
    STATUS successful-ok
}"#;

/// lpoptions names the scheduler destination. Do not ask a device-uri,
/// which can be a different printer, or infer a server from a queue name.
#[cfg(any(target_os = "linux", test))]
pub(super) fn printer_uri(description: &str) -> Option<String> {
    let uri = description
        .split_whitespace()
        .find_map(|value| value.strip_prefix("printer-uri-supported="))?;
    let url = url::Url::parse(uri).ok()?;
    (matches!(url.scheme(), "ipp" | "ipps")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| uri.to_owned())
}

#[cfg(any(target_os = "linux", test))]
impl Queue {
    /// ipptool -tv prints one attribute per line. A single fixed copy
    /// count, a malformed range or no range means no editable control.
    pub(crate) fn from_ipp(name: String, _uri: String, listing: &str) -> Self {
        let value = |key: &str| {
            listing.lines().find_map(|line| {
                let (label, value) = line.trim().split_once(" = ")?;
                (label.split_whitespace().next()? == key).then(|| value.trim())
            })
        };
        let mut queue = Queue {
            name,
            #[cfg(target_os = "linux")]
            ipp_uri: Some(_uri),
            ..Self::default()
        };
        for key in ["media-supported", "sides-supported"] {
            let Some(values) = value(key) else { continue };
            for choice in values.split(',').map(str::trim) {
                queue.add_choice(key, choice);
            }
        }
        queue.copies = value("copies-supported").and_then(|range| {
            let (min, max) = range.split_once('-')?;
            let (min, max) = (min.parse::<i32>().ok()?, max.parse::<i32>().ok()?);
            if min < 1 || min >= max {
                return None;
            }
            let initial = value("copies-default")
                .and_then(|n| n.parse().ok())
                .filter(|n| (min..=max).contains(n))
                .unwrap_or(min);
            Some((min, max, initial))
        });
        queue
    }
}

#[cfg(any(target_os = "linux", test))]
impl Destination {
    /// Validate the ticket without transmitting PDF bytes or starting a job.
    /// Only known sides and single media keywords from add_choice can enter it.
    pub(super) fn validation(&self) -> Option<String> {
        use std::fmt::Write as _;
        let mut attrs = String::new();
        if let Some(copies) = self.copies {
            let _ = writeln!(attrs, "ATTR integer copies {copies}");
        }
        if let Some(paper) = &self.paper {
            let _ = writeln!(attrs, "ATTR keyword media {paper}");
        }
        if let Some(sides) = &self.sides {
            let _ = writeln!(attrs, "ATTR keyword sides {sides}");
        }
        (!attrs.is_empty()).then(|| {
            format!(
                r#"{{
    OPERATION Validate-Job
    GROUP operation
    ATTR charset attributes-charset utf-8
    ATTR language attributes-natural-language en
    ATTR uri printer-uri $uri
    ATTR name requesting-user-name $user
    ATTR boolean ipp-attribute-fidelity true
    ATTR mimeMediaType document-format application/pdf
    GROUP job
    {attrs}
    STATUS successful-ok
}}"#
            )
        })
    }
}

#[cfg(target_os = "linux")]
impl Destination {
    pub(super) fn apply(&self, lp: &mut std::process::Command) {
        lp.args(["-d", &self.name]);
        if let Some(copies) = self.copies {
            lp.arg("-n").arg(copies.to_string());
        }
        if let Some(paper) = &self.paper {
            lp.arg("-o").arg(format!("media={paper}"));
        }
        if let Some(sides) = &self.sides {
            lp.arg("-o").arg(format!("sides={sides}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_controls_require_a_real_range_and_use_the_scheduler_default() {
        let uri = printer_uri(
            "device-uri=usb://example printer-uri-supported=ipp://localhost/printers/test",
        )
        .unwrap();
        assert!(printer_uri("device-uri=ipp://example").is_none());
        let attrs = "copies-supported (rangeOfInteger) = 1-3\ncopies-default (integer) = 2\nmedia-supported (1setOf keyword) = iso_a4_210x297mm,na_letter_8.5x11in\nsides-supported (1setOf keyword) = one-sided,two-sided-long-edge";
        let queue = Queue::from_ipp("test".into(), uri.clone(), attrs);
        assert_eq!(queue.copies, Some((1, 3, 2)));
        assert_eq!(queue.paper, ["iso_a4_210x297mm", "na_letter_8.5x11in"]);
        assert_eq!(queue.sides, ["one-sided", "two-sided-long-edge"]);
        for range in ["1-1", "0-3", "4-2", "1-10000000000", "1-3,6-9", ""] {
            let listing = format!("copies-supported (rangeOfInteger) = {range}");
            assert!(
                Queue::from_ipp("test".into(), uri.clone(), &listing)
                    .copies
                    .is_none()
            );
        }
        assert!(Destination::default().validation().is_none());
    }

    #[test]
    fn queues_only_offer_their_own_paper_and_binding_choices() {
        let queue = Queue::from_listing(
            "A".into(),
            "PageSize/Media Size: *A4 Letter Custom.WIDTHxHEIGHT bad,other=x\nDuplex/2-Sided Printing: None *DuplexNoTumble\nColorModel/Color: *Gray RGB",
        );
        assert_eq!(queue.paper, ["A4", "Letter"]);
        assert_eq!(queue.sides, ["one-sided", "two-sided-long-edge"]);
        let queue = Queue::from_listing(
            "B".into(),
            "media: *iso_a3_297x420mm\nsides: *one-sided two-sided-short-edge",
        );
        assert_eq!(queue.paper, ["iso_a3_297x420mm"]);
        assert_eq!(queue.sides, ["one-sided", "two-sided-short-edge"]);
        let unknown = Queue::from_listing(
            "C".into(),
            "Duplex: *Off VendorSpecific\nPageSize: Custom.WIDTHxHEIGHT",
        );
        assert!(unknown.paper.is_empty() && unknown.sides.is_empty());
    }
}
