//! Keeps a DjVu page's own text in its PDF, as the invisible layer recognized text gets.
use evb_djvu::{DrawnFont, DrawnText, SourceText};
use evb_pdf_page_ops::drawn;

pub(super) fn draw(text: &SourceText, points: [f32; 2]) -> Option<DrawnText> {
    let lines = text
        .lines
        .iter()
        .map(|line| drawn::Line {
            words: line
                .words
                .iter()
                .map(|word| drawn::Word {
                    text: word.text.clone(),
                    rect: word.rect,
                    space_after: word.space_after,
                })
                .collect(),
            angle: line.angle,
        })
        .collect();
    let drawn = drawn::draw(text.size, points.map(f64::from), lines).ok()?;
    Some(DrawnText {
        content: drawn.content,
        fonts: drawn
            .fonts
            .into_iter()
            .map(|font| DrawnFont {
                name: font.name,
                key: font.key,
                objects: font.objects,
                root: font.root,
            })
            .collect(),
    })
}
