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

#[cfg(test)]
mod tests {
    use super::step;

    #[test]
    fn a_step_goes_round_the_ends_and_comes_in_at_the_near_one() {
        assert_eq!(
            [0, 1, 2].map(|at| step(Some(at), 3, 1)),
            [1, 2, 0].map(Some)
        );
        assert_eq!(
            [0, 1, 2].map(|at| step(Some(at), 3, -1)),
            [2, 0, 1].map(Some)
        );
        assert_eq!([1, -1].map(|by| step(None, 3, by)), [0, 2].map(Some));
        assert_eq!([1, -1].map(|by| step(Some(0), 1, by)), [Some(0); 2]);
        assert_eq!(step(None, 0, 1), None);
    }
}
