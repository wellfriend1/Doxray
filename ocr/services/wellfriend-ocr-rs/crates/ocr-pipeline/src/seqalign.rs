//! Sequence alignment shared by tiling (Smith–Waterman overlap
//! stitching, plan §6.5) and consensus (Needleman–Wunsch to a pivot,
//! plan §6.7). Tokens compare after a light normalization (case and
//! punctuation kept: they are what the reader decided).

/// One aligned column: indices into the two sequences (`None` = gap).
pub type Pair = (Option<usize>, Option<usize>);

const MATCH: i32 = 2;
const MISMATCH: i32 = -1;
const GAP: i32 = -1;

fn score(a: &str, b: &str) -> i32 {
    if a == b { MATCH } else { MISMATCH }
}

/// Global alignment (Needleman–Wunsch). Ties prefer diagonal, then a gap in
/// `b`, then a gap in `a`, so results are deterministic.
pub fn needleman_wunsch<S: AsRef<str>>(a: &[S], b: &[S]) -> Vec<Pair> {
    let (n, m) = (a.len(), b.len());
    let w = m + 1;
    let mut dp = vec![0i32; (n + 1) * w];
    for i in 0..=n {
        dp[i * w] = i as i32 * GAP;
    }
    for (j, cell) in dp.iter_mut().enumerate().take(m + 1) {
        *cell = j as i32 * GAP;
    }
    for i in 1..=n {
        for j in 1..=m {
            let diag = dp[(i - 1) * w + j - 1] + score(a[i - 1].as_ref(), b[j - 1].as_ref());
            let up = dp[(i - 1) * w + j] + GAP;
            let left = dp[i * w + j - 1] + GAP;
            dp[i * w + j] = diag.max(up).max(left);
        }
    }
    let (mut i, mut j) = (n, m);
    let mut out = Vec::with_capacity(n.max(m));
    while i > 0 || j > 0 {
        let here = dp[i * w + j];
        if i > 0
            && j > 0
            && here == dp[(i - 1) * w + j - 1] + score(a[i - 1].as_ref(), b[j - 1].as_ref())
        {
            out.push((Some(i - 1), Some(j - 1)));
            i -= 1;
            j -= 1;
        } else if i > 0 && here == dp[(i - 1) * w + j] + GAP {
            out.push((Some(i - 1), None));
            i -= 1;
        } else {
            out.push((None, Some(j - 1)));
            j -= 1;
        }
    }
    out.reverse();
    out
}

/// Similarity of two token sequences: `2 × matches / (|a| + |b|)` over a
/// Needleman–Wunsch alignment (1 for equal sequences, 0 for disjoint ones).
pub fn similarity<S: AsRef<str>>(a: &[S], b: &[S]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let m = needleman_wunsch(a, b)
        .iter()
        .filter(|p| matches!(p, (Some(i), Some(j)) if a[*i].as_ref() == b[*j].as_ref()))
        .count();
    2.0 * m as f64 / (a.len() + b.len()) as f64
}

/// Where two overlapping reads join (`a` above `b`), by a Smith–Waterman
/// alignment anchored at the seam: free to start anywhere in `a` but
/// required to run to `a`'s end, and required to start at `b`'s head but
/// free to stop anywhere in `b`. Items score by `sim` (1 = equal): +4 for
/// equal, +2 for similar (≥ 0.8), −4 otherwise, −2 per gap, so a shifted
/// overlap of look-alike items cannot outscore the true one.
///
/// The seam is the equal pair nearest the middle of the overlap: `a` is
/// kept up to it and `b` after it, so an item cut off at either tile edge is
/// never the one kept. Returns `(a_keep, b_skip, matched_items)`.
pub fn overlap_cut_by<T>(
    a: &[T],
    b: &[T],
    sim: impl Fn(&T, &T) -> f64,
) -> Option<(usize, usize, usize)> {
    const G: i32 = -2;
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 {
        return None;
    }
    let w = m + 1;
    let s: Vec<f64> = (0..n * m).map(|k| sim(&a[k / m], &b[k % m])).collect();
    let score = |i: usize, j: usize| -> i32 {
        let v = s[i * m + j];
        if v >= 0.999 {
            4
        } else if v >= 0.8 {
            2
        } else {
            -4
        }
    };
    let mut dp = vec![0i32; (n + 1) * w];
    for (j, cell) in dp.iter_mut().enumerate().take(m + 1).skip(1) {
        *cell = j as i32 * G;
    }
    for i in 1..=n {
        dp[i * w] = 0;
        for j in 1..=m {
            dp[i * w + j] = (dp[(i - 1) * w + j - 1] + score(i - 1, j - 1))
                .max(dp[(i - 1) * w + j] + G)
                .max(dp[i * w + j - 1] + G);
        }
    }
    let mut best = (0i32, 0usize);
    for j in 1..=m {
        if dp[n * w + j] > best.0 {
            best = (dp[n * w + j], j);
        }
    }
    if best.0 <= 0 {
        return None;
    }
    let (mut i, mut j) = (n, best.1);
    let mut matched: Vec<(usize, usize, bool)> = Vec::new();
    while i > 0 && j > 0 {
        let here = dp[i * w + j];
        let sc = score(i - 1, j - 1);
        if here == dp[(i - 1) * w + j - 1] + sc {
            if sc > 0 {
                matched.push((i - 1, j - 1, sc == 4));
            }
            i -= 1;
            j -= 1;
        } else if here == dp[(i - 1) * w + j] + G {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    matched.reverse();
    let mid = matched.len() / 2;
    let seam = matched
        .iter()
        .enumerate()
        .filter(|(_, p)| p.2)
        .min_by_key(|(k, _)| k.abs_diff(mid))
        .or_else(|| {
            matched
                .iter()
                .enumerate()
                .min_by_key(|(k, _)| k.abs_diff(mid))
        })
        .map(|(_, p)| *p)?;
    Some((seam.0 + 1, seam.1 + 1, matched.len()))
}

/// Stitches two overlapping token reads (`a` above `b`) with
/// [`overlap_cut_by`] on exact token equality. With no credible overlap
/// (fewer than `min_matches` matched tokens) the reads are concatenated and
/// `false` is returned.
pub fn stitch_overlap(a: &[String], b: &[String], min_matches: usize) -> (Vec<String>, bool) {
    match overlap_cut_by(a, b, |x, y| if x == y { 1.0 } else { 0.0 }) {
        Some((keep, skip, matches)) if matches >= min_matches => {
            let mut out = a[..keep].to_vec();
            out.extend_from_slice(&b[skip..]);
            (out, true)
        }
        _ => {
            let mut out = a.to_vec();
            out.extend_from_slice(b);
            (out, false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn global_alignment_marks_gaps() {
        let p = needleman_wunsch(&t("a b c d"), &t("a c d e"));
        assert_eq!(
            p,
            vec![
                (Some(0), Some(0)),
                (Some(1), None),
                (Some(2), Some(1)),
                (Some(3), Some(2)),
                (None, Some(3))
            ]
        );
    }

    #[test]
    fn overlap_stitch_keeps_every_word_once() {
        let a = t("one two three four five six seven");
        let b = t("five six seven eight nine");
        let (s, ok) = stitch_overlap(&a, &b, 2);
        assert!(ok);
        assert_eq!(s, t("one two three four five six seven eight nine"));
        // A word misread at the lower read's cut edge is not the one kept.
        let b2 = t("thrce four five six seven eight");
        assert_eq!(
            stitch_overlap(&a, &b2, 2).0,
            t("one two three four five six seven eight")
        );
        // Look-alike lines shifted against each other do not count as overlap.
        let r1 = t("Tea 1 x 2.50 | Bun 2 x 1.00 | Tea 3 x 4.10 | Bun 4 x 9.90");
        let r2 = t("Tea 3 x 4.10 | Bun 4 x 9.90 | Tea 1 x 7.70 | Bun 2 x 6.60");
        assert_eq!(
            stitch_overlap(&r1, &r2, 2).0,
            t(
                "Tea 1 x 2.50 | Bun 2 x 1.00 | Tea 3 x 4.10 | Bun 4 x 9.90 | Tea 1 x 7.70 | Bun 2 x 6.60"
            )
        );
        // No overlap: concatenated, reported.
        let (c, ok) = stitch_overlap(&t("a b"), &t("x y"), 2);
        assert!(!ok);
        assert_eq!(c, t("a b x y"));
    }
}
