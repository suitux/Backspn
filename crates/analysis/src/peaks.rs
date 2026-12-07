//! Peaks in a short series: local maxima kept apart by a minimum distance
//! and standing out from their surroundings by a minimum prominence, and the
//! moving average used to smooth the series first.

/// Moving average over `size` values, centred like an even window
/// (`size / 2` values before, the rest after) and mirrored at both ends.
pub fn smooth(x: &[f32], size: usize) -> Vec<f32> {
    if x.is_empty() || size <= 1 {
        return x.to_vec();
    }
    let before = size / 2;
    (0..x.len())
        .map(|i| {
            let sum: f32 = (0..size)
                .map(|k| x[mirror(i as isize + k as isize - before as isize, x.len())])
                .sum();
            sum / size as f32
        })
        .collect()
}

/// An index outside `0..len` reflected back inside: `-1` reads `0`, `len`
/// reads `len - 1`.
fn mirror(i: isize, len: usize) -> usize {
    let len = len as isize;
    let period = 2 * len;
    let i = i.rem_euclid(period);
    let i = if i < len { i } else { period - 1 - i };
    i as usize
}

/// A peak: where it is and how far it stands out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Peak {
    pub index: usize,
    pub prominence: f32,
}

/// The peaks of `x` at least `distance` apart (the higher one wins) with at
/// least `min_prominence`, in index order.
pub fn find(x: &[f32], distance: usize, min_prominence: f32) -> Vec<Peak> {
    let maxima = local_maxima(x);
    apart(x, &maxima, distance)
        .into_iter()
        .map(|index| Peak {
            index,
            prominence: prominence(x, index),
        })
        .filter(|p| p.prominence >= min_prominence)
        .collect()
}

/// Every value higher than both neighbours; a flat top counts once, at its
/// middle.
fn local_maxima(x: &[f32]) -> Vec<usize> {
    let mut out = Vec::new();
    if x.len() < 3 {
        return out;
    }
    let last = x.len() - 1;
    let mut i = 1;
    while i < last {
        if x[i - 1] < x[i] {
            let mut ahead = i + 1;
            while ahead < last && x[ahead].total_cmp(&x[i]).is_eq() {
                ahead += 1;
            }
            if x[ahead] < x[i] {
                out.push(usize::midpoint(i, ahead - 1));
                i = ahead;
            }
        }
        i += 1;
    }
    out
}

/// Drops the lower of any two peaks closer than `distance`.
fn apart(x: &[f32], peaks: &[usize], distance: usize) -> Vec<usize> {
    let mut keep = vec![true; peaks.len()];
    let mut order: Vec<usize> = (0..peaks.len()).collect();
    order.sort_by(|&a, &b| x[peaks[b]].total_cmp(&x[peaks[a]]).then(a.cmp(&b)));
    for &j in &order {
        if !keep[j] {
            continue;
        }
        for (k, other) in peaks.iter().enumerate() {
            if k != j && peaks[j].abs_diff(*other) < distance {
                keep[k] = false;
            }
        }
    }
    peaks
        .iter()
        .zip(keep)
        .filter_map(|(&p, kept)| kept.then_some(p))
        .collect()
}

/// How far a peak rises above the higher of the two lowest points between
/// it and the nearest higher ground on each side (or the ends).
fn prominence(x: &[f32], peak: usize) -> f32 {
    let top = x[peak];
    let left = x[..=peak]
        .iter()
        .rev()
        .take_while(|&&v| v <= top)
        .fold(top, |m, &v| m.min(v));
    let right = x[peak..]
        .iter()
        .take_while(|&&v| v <= top)
        .fold(top, |m, &v| m.min(v));
    top - left.max(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothing_averages_two_before_and_one_after_mirrored_at_the_ends() {
        let s = smooth(&[0.0, 4.0, 8.0, 0.0, 0.0], 4);
        // i = 0 reads [x1, x0, x0, x1] = 4, 0, 0, 4.
        assert!((s[0] - 2.0).abs() < 1e-6);
        // i = 2 reads x0..=x3.
        assert!((s[2] - 3.0).abs() < 1e-6);
        // i = 4 reads [x2, x3, x4, x4].
        assert!((s[4] - 2.0).abs() < 1e-6);
        assert_eq!(smooth(&[1.0, 2.0], 1), vec![1.0, 2.0]);
    }

    #[test]
    fn a_flat_top_is_one_peak_at_its_middle() {
        assert_eq!(local_maxima(&[0.0, 1.0, 1.0, 1.0, 0.0]), vec![2]);
        assert_eq!(local_maxima(&[0.0, 1.0, 1.0, 2.0, 0.0]), vec![3]);
        assert!(
            local_maxima(&[0.0, 1.0, 2.0]).is_empty(),
            "no peak at an end"
        );
    }

    #[test]
    fn of_two_close_peaks_the_higher_stays() {
        let x = [0.0, 1.0, 0.0, 3.0, 0.0, 0.0, 0.0, 2.0, 0.0];
        let found: Vec<usize> = find(&x, 3, 0.0).iter().map(|p| p.index).collect();
        assert_eq!(found, vec![3, 7]);
    }

    #[test]
    fn prominence_is_measured_from_the_higher_saddle() {
        let x = [0.0, 2.0, 0.5, 1.0, 0.2, 3.0, 0.0];
        assert!((prominence(&x, 3) - 0.5).abs() < 1e-6);
        assert!((prominence(&x, 5) - 3.0).abs() < 1e-6);
        assert!(
            (prominence(&x, 1) - 1.8).abs() < 1e-6,
            "its saddle towards 3.0 is 0.2"
        );
        let kept: Vec<usize> = find(&x, 1, 1.0).iter().map(|p| p.index).collect();
        assert_eq!(kept, vec![1, 5]);
    }

    #[test]
    fn mirroring_reflects_both_ends() {
        assert_eq!(mirror(-1, 4), 0);
        assert_eq!(mirror(-2, 4), 1);
        assert_eq!(mirror(4, 4), 3);
        assert_eq!(mirror(5, 4), 2);
    }
}
