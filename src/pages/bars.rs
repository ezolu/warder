//! The bars of a chart, as templates draw them.

/// How wide the place of a bar is, and how high the highest.
const WIDTH: usize = 10;
const HIGHEST: i64 = 100;
/// So that a single Event can be seen beside many.
const LOWEST: i64 = 6;

/// The bar of each of `counts` that is not zero: where it starts from the left and from the top, and its height.
pub fn bars(counts: &[i64]) -> Vec<(usize, i64, i64)> {
    let most = most(counts);
    let counts = counts.iter().enumerate().filter(|(_, count)| **count > 0);
    counts
        .map(|(place, count)| {
            let height = (count * HIGHEST / most).max(LOWEST);
            (place * WIDTH, HIGHEST - height, height)
        })
        .collect()
}

pub fn most(counts: &[i64]) -> i64 {
    counts.iter().copied().max().unwrap_or_default()
}
