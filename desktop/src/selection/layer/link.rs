//! Resolve the catalog name and indirect page reference before a link
//! becomes actionable. Keep the PDF coordinates until the user follows it.
use super::PageData;
use crate::layout::{PageBox, page_transform};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LinkTarget {
    Page(usize, Destination),
    FirstPage,
    LastPage,
    NextPage,
    PrevPage,
    External(url::Url),
}

impl LinkTarget {
    pub(super) fn label(&self) -> String {
        match self {
            Self::Page(page, _) => format!("Page {page}"),
            Self::FirstPage => "First page".into(),
            Self::LastPage => "Last page".into(),
            Self::NextPage => "Next page".into(),
            Self::PrevPage => "Previous page".into(),
            Self::External(url) => url.to_string(),
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Destination {
    left: Option<f64>,
    top: Option<f64>,
    /// FitR's opposite corner: right, bottom.
    far: Option<[f64; 2]>,
}

impl Destination {
    fn parse(dest: &Value) -> Self {
        match dest[1]["name"].as_str() {
            Some("XYZ") => Self {
                left: dest[2].as_f64(),
                top: dest[3].as_f64(),
                far: None,
            },
            Some("FitH" | "FitBH") => Self {
                top: dest[2].as_f64(),
                ..Self::default()
            },
            // [left, bottom, right, top]
            Some("FitR") => match (dest[4].as_f64(), dest[3].as_f64()) {
                (Some(right), Some(bottom)) => Self {
                    left: dest[2].as_f64(),
                    top: dest[5].as_f64(),
                    far: Some([right, bottom]),
                },
                _ => Self::default(),
            },
            _ => Self::default(),
        }
    }

    /// Only one PDF axis contributes to the displayed height. A null
    /// coordinate on the other axis is valid (e.g. XYZ with no left).
    pub fn fraction(self, page: PageBox, rotation: u16) -> Option<f64> {
        let ([_, b, _, d, _, y], _, height) = page_transform(
            page.view_box,
            page.user_unit,
            1.,
            (page.rotation + rotation) % 360,
        );
        let mut offset = if b != 0. {
            b * self.left?
        } else {
            d * self.top?
        };
        if let Some([right, bottom]) = self.far {
            offset = offset.min(if b != 0. { b * right } else { d * bottom });
        }
        Some(((offset + y) / height).clamp(0., 1.))
    }
}

#[derive(Clone, Debug)]
pub(super) enum Target {
    Named(String),
    Reference(Value, Destination),
    Ready(LinkTarget),
    None,
}

impl Target {
    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Named(name) => name.capacity(),
                Self::Reference(value, _) => value.to_string().len(),
                Self::Ready(LinkTarget::External(url)) => url.as_str().len(),
                Self::Ready(_) | Self::None => 0,
            }
    }

    pub(super) fn annotation(
        dest: Option<Value>,
        url: Option<String>,
        action: Option<String>,
    ) -> Self {
        if let Some(url) = url {
            return crate::selection::external_url(&url)
                .map_or(Self::None, |url| Self::Ready(LinkTarget::External(url)));
        }
        if let Some(dest) = dest {
            return match dest {
                Value::String(name) if !name.trim().is_empty() => Self::Named(name),
                _ => Self::destination(dest),
            };
        }
        Self::Ready(match action.as_deref() {
            Some("FirstPage") => LinkTarget::FirstPage,
            Some("LastPage") => LinkTarget::LastPage,
            Some("NextPage") => LinkTarget::NextPage,
            Some("PrevPage") => LinkTarget::PrevPage,
            _ => return Self::None,
        })
    }

    fn destination(dest: Value) -> Self {
        let at = Destination::parse(&dest);
        let first = &dest[0];
        if let Some(index) = first.as_u64() {
            Self::Ready(LinkTarget::Page(index as usize + 1, at))
        } else if first.get("num").is_some() {
            Self::Reference(first.clone(), at)
        } else {
            Self::None
        }
    }

    pub(super) fn query(&self) -> Option<Value> {
        match self {
            Self::Named(name) => Some(json!({"kind":"destination","name":name})),
            Self::Reference(reference, _) => Some(json!({"kind":"pageIndex","ref":reference})),
            _ => None,
        }
    }

    pub(super) fn resolve(&mut self, data: Option<PageData>) {
        *self = match (&*self, data) {
            (Self::Named(_), Some(PageData::Destination(dest))) => Self::destination(dest),
            (Self::Reference(_, at), Some(PageData::PageIndex(Some(index)))) => {
                Self::Ready(LinkTarget::Page(index + 1, *at))
            }
            _ => Self::None,
        }
    }
}
