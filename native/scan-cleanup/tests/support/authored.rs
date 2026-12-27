//! Check source ink through the renderer's own source-to-output mapping.
use scan_primitives::BinaryImage;

#[track_caller]
pub fn assert_authored_pixels(
    authored: &BinaryImage,
    mut present: impl FnMut(usize, usize) -> bool,
) {
    let (left, top, right, bottom) = authored.black_bounds().expect("empty authored mask");
    let mut missing = 0;
    let mut first = None;
    for y in top..=bottom {
        for x in left..=right {
            if authored.get(x, y) && !present(x, y) {
                first.get_or_insert((x, y));
                missing += 1;
            }
        }
    }
    assert_eq!(missing, 0, "first lost source pixel {first:?}");
}
