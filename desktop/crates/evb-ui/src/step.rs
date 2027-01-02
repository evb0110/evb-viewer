//! The step that keeps the keyboard inside an open layer.

/// The place `by` steps from `at` among `count` places, round the ends. With no place yet, a step
/// forward comes in at the first and a step back at the last.
pub fn step(at: Option<usize>, count: usize, by: isize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match at {
        Some(at) => (at as isize + by).rem_euclid(count as isize) as usize,
        None if by < 0 => last,
        None => 0,
    })
}
