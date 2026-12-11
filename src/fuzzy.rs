//! Allocation-free subsequence scoring with two rows of dynamic programming.

pub const MAX_KEY: usize = 64;

const NEG: i32 = i32::MIN / 2;
const MATCH: i32 = 16;
const CONSEC: i32 = 16;
const BOUND: i32 = 24;
const FIRST: i32 = 8;
const GAP: i32 = 1;
const LEAD_CAP: i32 = 6;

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

// Bit j of bounds marks a word starting at hay[j].
pub fn score(needle: &[u8], hay: &[u8], bounds: u64) -> Option<i32> {
    let (m, n) = (needle.len(), hay.len().min(MAX_KEY));
    if m == 0 || m > n {
        return None;
    }
    // prev[j] is the best score for needle[..i] ending at hay[j].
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
        assert!(s("ras", "Safari").is_none());
    }

    #[test]
    fn ranking() {
        assert!(s("saf", "Safari") > s("saf", "Disk Safety"));
        assert!(s("saf", "Safari") > s("saf", "Safari Technology Preview"));
        assert!(s("term", "Terminal") > s("term", "Font Determiner"));
        assert!(s("vsc", "Visual Studio Code") > s("vsc", "Vivascope"));
        assert!(s("gc", "Google Chrome") > s("gc", "Logic"));
        assert!(s("ps", "PhotoShop") > s("ps", "Maps"));
    }

    #[test]
    fn mask_prefilter() {
        let hay = mask(b"safari 2");
        assert_eq!(mask(b"sf2") & !hay, 0);
        assert_ne!(mask(b"sx") & !hay, 0);
    }
}
