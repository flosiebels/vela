//! Fuzzy subsequence scoring. Allocation-free: two stack rows of a small DP.

/// Only the first `MAX_KEY` bytes of a key take part in matching.
pub const MAX_KEY: usize = 64;

const NEG: i32 = i32::MIN / 2;
const MATCH: i32 = 16; // every matched byte
const CONSEC: i32 = 16; // matched right after the previous match
const BOUND: i32 = 24; // matched at the start of a word
const FIRST: i32 = 8; // ...and that word is the first one
const GAP: i32 = 1; // per byte skipped between matches
const LEAD_CAP: i32 = 6; // max penalty for bytes skipped before the first match

/// Which of `[a-z0-9]` occur in `s`. One AND against this rejects most
/// non-matching entries before any scoring happens.
pub fn mask(s: &[u8]) -> u64 {
    s.iter().fold(0, |m, &b| {
        m | match b {
            b'a'..=b'z' => 1 << (b - b'a'),
            b'0'..=b'9' => 1 << (26 + b - b'0'),
            _ => 0,
        }
    })
}

#[inline]
fn bonus(bounds: u64, j: usize) -> i32 {
    if bounds >> j & 1 == 0 {
        0
    } else if j == 0 {
        BOUND + FIRST
    } else {
        BOUND
    }
}

/// Scores lowercase `needle` as a subsequence of lowercase `hay`; higher is
/// better, `None` means no match. Bit `j` of `bounds` marks `hay[j]` as the
/// start of a word.
pub fn score(needle: &[u8], hay: &[u8], bounds: u64) -> Option<i32> {
    let (m, n) = (needle.len(), hay.len().min(MAX_KEY));
    if m == 0 || m > n {
        return None;
    }
    // prev[j]: best score with needle[..i] matched and needle[i-1] sitting on hay[j].
    let (mut prev, mut cur) = ([NEG; MAX_KEY], [NEG; MAX_KEY]);
    for j in 0..n {
        if hay[j] == needle[0] {
            prev[j] = MATCH + bonus(bounds, j) - (j as i32).min(LEAD_CAP);
        }
    }
    for &c in &needle[1..] {
        let mut run = NEG; // best prev[k] for k <= j-2, less the gap to j
        cur[0] = NEG;
        for j in 1..n {
            if j >= 2 {
                run = run.max(prev[j - 2]) - GAP;
            }
            let best = (prev[j - 1] + CONSEC).max(run);
            cur[j] = if hay[j] == c && best > NEG / 2 { best + MATCH + bonus(bounds, j) } else { NEG };
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    let best = *prev[..n].iter().max()?;
    (best > NEG / 2).then(|| best - n as i32) // shorter names win ties
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(needle: &str, hay: &str) -> Option<i32> {
        let (key, bounds) = crate::index::key(hay);
        score(needle.as_bytes(), &key, bounds)
    }

    #[test]
    fn matches_and_rejects() {
        assert!(s("saf", "Safari").is_some());
        assert!(s("vsc", "Visual Studio Code").is_some());
        assert!(s("xyz", "Safari").is_none());
        assert!(s("safarii", "Safari").is_none());
        assert!(s("ras", "Safari").is_none()); // order matters
    }

    #[test]
    fn ranking() {
        assert!(s("saf", "Safari") > s("saf", "Disk Safety"));
        assert!(s("saf", "Safari") > s("saf", "Safari Technology Preview"));
        assert!(s("term", "Terminal") > s("term", "Font Determiner"));
        assert!(s("vsc", "Visual Studio Code") > s("vsc", "Vivascope"));
        assert!(s("gc", "Google Chrome") > s("gc", "Logic"));
        assert!(s("ps", "PhotoShop") > s("ps", "Maps")); // camelCase boundary
    }

    #[test]
    fn mask_prefilter() {
        let hay = mask(b"safari 2");
        assert_eq!(mask(b"sf2") & !hay, 0);
        assert_ne!(mask(b"sx") & !hay, 0);
    }
}
