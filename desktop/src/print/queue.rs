//! CUPS job options. Paper and binding come from this destination's lpoptions
//! listing. Copies are a scheduler option (lp -n), independent of the PPD.
#[derive(Clone, Debug, Default)]
pub(crate) struct Queue {
    pub name: String,
    pub paper: Vec<String>,
    pub sides: Vec<&'static str>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub(crate) struct Destination {
    pub name: String,
    pub paper: Option<String>,
    pub sides: Option<String>,
    pub copies: Option<u32>,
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
                match key {
                    "PageSize" | "media"
                        if !value.is_empty()
                            && value.len() <= 255
                            && !value.starts_with("Custom.")
                            && value
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                            && !queue.paper.iter().any(|v| v == value) =>
                    {
                        queue.paper.push(value.to_owned());
                    }
                    "Duplex" | "sides" => {
                        let side = match value {
                            "None" | "one-sided" => "one-sided",
                            "DuplexNoTumble" | "two-sided-long-edge" => "two-sided-long-edge",
                            "DuplexTumble" | "two-sided-short-edge" => "two-sided-short-edge",
                            _ => continue,
                        };
                        if !queue.sides.contains(&side) {
                            queue.sides.push(side);
                        }
                    }
                    _ => {}
                }
            }
        }
        queue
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
