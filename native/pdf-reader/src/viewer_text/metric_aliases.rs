//! Verified standard-font substitutes for viewer text without explicit widths.
//! Alias data adapted from Mozilla PDF.js 6.3.323 getStdFontMap
//! (Copyright 2015 Mozilla Foundation, Apache-2.0).
//! PDF editing and overlay measurement continue to require canonical names.

use super::{pdf_helpers::resolve_object, Decline, MAX_DIFFERENCES_LEN};
use crate::font_metrics::{parse_font_metrics, standard_font_advances, FontMetrics};
use lopdf::{Dictionary, Document, Object};

fn standard_name(raw: &[u8]) -> Option<&'static str> {
    // Name normalization preserves subset prefixes. A custom subset is not
    // evidence that its advances agree with those of the standard face.
    if raw.len() > 128 {
        return None;
    }
    let name = std::str::from_utf8(raw)
        .ok()?
        .replace([',', '_'], "-")
        .replace(char::is_whitespace, "");
    Some(match name.as_str() {
        "Courier" | "CourierNew" | "CourierNewPSMT" => "Courier",
        "Courier-Bold" | "CourierNew-Bold" | "CourierNewPS-BoldMT" => "Courier-Bold",
        "Courier-BoldOblique"
        | "Courier-BoldItalic"
        | "CourierNew-BoldItalic"
        | "CourierNewPS-BoldItalicMT" => "Courier-BoldOblique",
        "Courier-Oblique" | "Courier-Italic" | "CourierNew-Italic" | "CourierNewPS-ItalicMT" => {
            "Courier-Oblique"
        }
        "Helvetica" | "ArialNarrow" | "ArialBlack" | "Arial-Black" | "Arial" | "ArialMT"
        | "ArialUnicodeMS" => "Helvetica",
        "Helvetica-Bold"
        | "ArialNarrow-Bold"
        | "ArialBlack-Bold"
        | "Arial-Black-Bold"
        | "Arial-Bold"
        | "Arial-BoldMT"
        | "Arial-BoldMT-Bold"
        | "ArialUnicodeMS-Bold"
        | "HelveticaLTStd-Bold" => "Helvetica-Bold",
        "Helvetica-BoldOblique"
        | "ArialNarrow-BoldItalic"
        | "ArialBlack-BoldItalic"
        | "Arial-Black-BoldItalic"
        | "Arial-BoldItalic"
        | "Arial-BoldItalicMT"
        | "Arial-BoldItalicMT-BoldItalic"
        | "ArialUnicodeMS-BoldItalic"
        | "Helvetica-BoldItalic" => "Helvetica-BoldOblique",
        "Helvetica-Oblique"
        | "ArialNarrow-Italic"
        | "ArialBlack-Italic"
        | "Arial-Black-Italic"
        | "Arial-Italic"
        | "Arial-ItalicMT"
        | "Arial-ItalicMT-Italic"
        | "ArialUnicodeMS-Italic"
        | "Helvetica-Italic" => "Helvetica-Oblique",
        "Symbol" | "Symbol-Bold" | "Symbol-BoldItalic" | "Symbol-Italic" => "Symbol",
        "Times-Bold"
        | "TimesNewRoman-Bold"
        | "TimesNewRomanPS-Bold"
        | "TimesNewRomanPS-BoldMT"
        | "TimesNewRomanPSMT-Bold" => "Times-Bold",
        "Times-BoldItalic"
        | "TimesNewRoman-BoldItalic"
        | "TimesNewRomanPS-BoldItalic"
        | "TimesNewRomanPS-BoldItalicMT"
        | "TimesNewRomanPSMT-BoldItalic" => "Times-BoldItalic",
        "Times-Italic"
        | "TimesNewRoman-Italic"
        | "TimesNewRomanPS-Italic"
        | "TimesNewRomanPS-ItalicMT"
        | "TimesNewRomanPSMT-Italic" => "Times-Italic",
        "Times-Roman" | "TimesNewRoman" | "TimesNewRomanPS" | "TimesNewRomanPSMT" => "Times-Roman",
        "ZapfDingbats" => "ZapfDingbats",
        _ => return None,
    })
}

fn entry<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> Result<Option<&'a Object>, Decline> {
    let Ok(raw) = dict.get(key) else {
        return Ok(None);
    };
    let (_, value) = resolve_object(doc, raw).ok_or(Decline::UnsupportedFontMetrics)?;
    Ok((!matches!(value, Object::Null)).then_some(value))
}

pub(super) fn resolve_simple_font_metrics(
    document: &Document,
    font_obj: &Object,
    font: &Dictionary,
    subtype: &[u8],
    base_font: &[u8],
) -> Result<FontMetrics, Decline> {
    use Decline::UnsupportedFontMetrics as Invalid;
    // Keep the original metrics path authoritative, including explicit widths
    // that cannot be parsed and the split filter's existing standard faces.
    match entry(document, font, b"Widths")? {
        Some(Object::Array(arr)) if !arr.is_empty() && arr.len() <= 256 => {
            return parse_font_metrics(document, font_obj).map_err(|_| Invalid);
        }
        Some(_) => return Err(Invalid),
        None => {}
    }
    if let Ok(metrics) = parse_font_metrics(document, font_obj) {
        return Ok(metrics);
    }
    let name = standard_name(base_font).ok_or(Invalid)?;
    let symbol = name == "Symbol";
    let dingbats = name == "ZapfDingbats";
    let flags = match entry(document, font, b"FontDescriptor")? {
        None => {
            if symbol || dingbats {
                4
            } else {
                32
            }
        }
        Some(Object::Dictionary(desc)) => {
            // Unloaded indirect font programs also fail this check, without
            // pulling any stream from the range source.
            for key in [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"] {
                if entry(document, desc, key)?.is_some() {
                    return Err(Invalid);
                }
            }
            if let Some(raw) = entry(document, desc, b"FontName")? {
                let bytes = match raw {
                    Object::Name(bytes) | Object::String(bytes, _) => bytes,
                    _ => return Err(Invalid),
                };
                let actual = String::from_utf8_lossy(bytes).to_ascii_lowercase();
                if symbol != actual.contains("symbol")
                    || dingbats != (actual.contains("dingbat") || actual.contains("wingding"))
                {
                    return Err(Invalid);
                }
            }
            match entry(document, desc, b"Flags")? {
                None => 0,
                Some(raw) => raw.as_i64().map_err(|_| Invalid)?,
            }
        }
        Some(_) => return Err(Invalid),
    };
    let (base, differences) = match entry(document, font, b"Encoding")? {
        None => (None, None),
        Some(Object::Name(name)) => (Some(name.as_slice()), None),
        Some(Object::Dictionary(enc)) => {
            let base = entry(document, enc, b"BaseEncoding")?
                .map(Object::as_name)
                .transpose()
                .map_err(|_| Invalid)?;
            let diff = match entry(document, enc, b"Differences")? {
                None => None,
                Some(Object::Array(items)) if items.len() > MAX_DIFFERENCES_LEN => {
                    return Err(Decline::BudgetExceeded)
                }
                Some(Object::Array(items)) if items.is_empty() => None,
                Some(Object::Array(items)) => Some(items.as_slice()),
                _ => return Err(Invalid),
            };
            (base, diff)
        }
        _ => return Err(Invalid),
    };
    let true_type = subtype == b"TrueType";
    let nonsymbolic = flags & 32 != 0;
    let symbolic = flags & 4 != 0 && !(true_type && nonsymbolic && differences.is_some());
    let win_ansi_default = true_type && !nonsymbolic;
    let encoding = if symbol || dingbats {
        let styled_symbol = symbol && base_font != b"Symbol";
        if styled_symbol
            && (!symbolic || matches!(base, Some(b"WinAnsiEncoding" | b"MacRomanEncoding")))
        {
            return Err(Invalid);
        }
        match base {
            None | Some(b"StandardEncoding" | b"WinAnsiEncoding" | b"MacRomanEncoding") => {}
            Some(b"SymbolEncoding" | b"SymbolSetEncoding") if symbol => {}
            _ => return Err(Invalid),
        }
        None
    } else if name.starts_with("Courier") {
        None
    } else {
        Some(match base {
            Some(value @ (b"WinAnsiEncoding" | b"MacRomanEncoding")) => value,
            None if !symbolic && win_ansi_default => b"WinAnsiEncoding",
            None | Some(b"StandardEncoding") if !symbolic && !win_ansi_default => {
                b"StandardEncoding"
            }
            _ => return Err(Invalid),
        })
    };
    standard_font_advances(document, name.as_bytes(), encoding, differences)
        .map(FontMetrics::Simple)
        .map_err(|_| Invalid)
}
