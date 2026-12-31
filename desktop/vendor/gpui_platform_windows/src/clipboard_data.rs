//! The parts of the Windows clipboard that need no Windows (EVB Viewer).

pub(crate) fn paste_formats(
    count: i32,
    mut next: impl FnMut(u32) -> u32,
    text: u32,
) -> impl Iterator<Item = u32> {
    // GetClipboardData can make the owner render a large image synchronously.
    let text_only = evb_pointer::clipboard::wanted() == evb_pointer::clipboard::Wanted::Text;
    let mut format = 0;
    (0..count)
        .map(move |_| {
            format = next(format);
            format
        })
        .filter(move |&format| !text_only || format == text)
}

/// Calls `attempt` until it succeeds, at most `tries` times, with a `pause` between two calls.
pub(crate) fn retried<T, E>(
    tries: u32,
    mut attempt: impl FnMut() -> Result<T, E>,
    mut pause: impl FnMut(),
) -> Result<T, E> {
    let mut left = tries;
    loop {
        left = left.saturating_sub(1);
        match attempt() {
            Err(_) if left > 0 => pause(),
            result => return result,
        }
    }
}

/// The "HTML Format" of a fragment: a header whose offsets count bytes, then the document.
pub(crate) fn html_format(fragment: &str) -> String {
    const START: &str = "<html><body><!--StartFragment-->";
    const END: &str = "<!--EndFragment--></body></html>";
    let header = |html: usize, end_html: usize, start: usize, end: usize| {
        format!(
            "Version:0.9\r\nStartHTML:{html:010}\r\nEndHTML:{end_html:010}\r\n\
             StartFragment:{start:010}\r\nEndFragment:{end:010}\r\n"
        )
    };
    let html = header(0, 0, 0, 0).len();
    let start = html + START.len();
    let end = start + fragment.len();
    header(html, end + END.len(), start, end) + START + fragment + END + "\0"
}

/// DIB is BMP without the 14-byte BITMAPFILEHEADER. Prepend one.
pub(crate) fn convert_dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    const INFO_HEADER: u32 = 40;
    const BITFIELDS: u32 = 3;

    if dib.len() < INFO_HEADER as usize {
        return None;
    }

    let header_size = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);

    let color_table_size = if bit_count <= 8 {
        let colors_used = u32::from_le_bytes(dib[32..36].try_into().ok()?);
        if colors_used == 0 {
            1u32 << bit_count
        } else {
            colors_used
        }
        .checked_mul(4)?
    } else if compression == BITFIELDS && header_size == INFO_HEADER {
        12
    } else {
        // A longer header holds the colour masks itself.
        0
    };

    let pixel_offset = header_size.checked_add(color_table_size)?.checked_add(14)?;
    let file_size = u32::try_from(dib.len()).ok()?.checked_add(14)?;
    if pixel_offset > file_size {
        return None;
    }

    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&[0u8; 4]); // reserved
    bmp.extend_from_slice(&pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_text_paste_never_requests_picture_bytes() {
        use evb_pointer::clipboard::Wanted;
        const TEXT: u32 = 13;
        const DIB: u32 = 8;
        const FILES: u32 = 15;
        for formats in [[TEXT, DIB, FILES], [DIB, FILES, TEXT]] {
            let read = || {
                let mut available = formats.into_iter();
                paste_formats(3_i32, |_| available.next().unwrap(), TEXT).collect::<Vec<_>>()
            };
            assert_eq!(Wanted::Text.read(read), [TEXT]);
            assert!(Wanted::Picture.read(read).contains(&DIB));
            assert_eq!(read(), formats);
        }
        assert_eq!(
            Wanted::Text.read(|| paste_formats(1, |_| DIB, TEXT).next()),
            None
        );
    }

    #[test]
    fn html_offsets_count_bytes_in_any_script() {
        let fragment = "<p>Сад, שלום, 庭 🦀</p>";
        let data = html_format(fragment);
        let at = |name: &str| -> usize {
            let digits = data.split_once(name).unwrap().1;
            digits[..10].parse().unwrap()
        };
        let part = |from, to| std::str::from_utf8(&data.as_bytes()[from..to]).unwrap();
        assert_eq!(part(at("StartFragment:"), at("EndFragment:")), fragment);
        let html = part(at("StartHTML:"), at("EndHTML:"));
        assert!(html.starts_with("<html>") && html.ends_with("</html>"));
    }

    /// A 1 x 1 picture with 32 bits and colour masks behind a header of `header_size` bytes.
    fn dib(header_size: u32, masks_after_header: bool) -> Vec<u8> {
        let mut dib = vec![0; header_size as usize];
        dib[0..4].copy_from_slice(&header_size.to_le_bytes());
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[8..12].copy_from_slice(&1i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[16..20].copy_from_slice(&3u32.to_le_bytes());
        if masks_after_header {
            dib.extend([0; 12]);
        }
        dib.extend([1, 2, 3, 4]);
        dib
    }

    fn pixels(bmp: &[u8]) -> &[u8] {
        let offset = u32::from_le_bytes(bmp[10..14].try_into().unwrap());
        &bmp[offset as usize..]
    }

    #[test]
    fn pixels_start_after_the_masks_wherever_they_are() {
        for (header_size, masks_after_header) in [(40, true), (108, false), (124, false)] {
            let bmp = convert_dib_to_bmp(&dib(header_size, masks_after_header)).unwrap();
            assert_eq!(pixels(&bmp), [1, 2, 3, 4], "header of {header_size}");
        }
    }

    #[test]
    fn a_header_that_points_past_the_data_is_refused() {
        let mut damaged = dib(40, true);
        damaged[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(convert_dib_to_bmp(&damaged), None);
    }

    #[test]
    fn a_clipboard_held_for_a_moment_is_opened_later() {
        let open_after = |busy: u32| {
            let (mut calls, mut pauses) = (0, 0);
            let opened = retried(
                3,
                || {
                    calls += 1;
                    if calls > busy { Ok(()) } else { Err(()) }
                },
                || pauses += 1,
            );
            (opened, calls, pauses)
        };
        assert_eq!(open_after(0), (Ok(()), 1, 0));
        assert_eq!(open_after(2), (Ok(()), 3, 2));
        assert_eq!(open_after(9), (Err(()), 3, 2));
    }
}
