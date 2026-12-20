//! Allocation-free subsequence scoring with one row of dynamic programming.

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

// The first matching word start wins: its bonus exceeds the largest lead
// penalty. Otherwise keep the first match, even if it's inside a word.
#[inline]
pub fn single(letter: u8, hay: &[u8], bounds: u64) -> Option<(i32, bool)> {
    let n = hay.len().min(MAX_KEY);
    let mut first = None;
    for (j, &c) in hay[..n].iter().enumerate() {
        if c != letter {
            continue;
        }
        let score = MATCH - (j as i32).min(LEAD_CAP) - n as i32;
        if bounds >> j & 1 != 0 {
            return Some((score + bonus(bounds, j), true));
        }
        first.get_or_insert((score, false));
    }
    first
}

// Bit j of bounds marks a word starting at hay[j].
pub fn score(needle: &[u8], hay: &[u8], bounds: u64) -> Option<i32> {
    let (m, n) = (needle.len(), hay.len().min(MAX_KEY));
    if m == 0 || m > n {
        return None;
    }
    if m == 1 {
        return single(needle[0], hay, bounds).map(|(score, _)| score);
    }
    // At step i, slot k ends at hay[i + k]. Larger offsets wouldn't
    // leave enough bytes for the rest of the needle.
    let mut row = [NEG; MAX_KEY];
    let scores = &mut row[..=n - m];
    let mut best = NEG;
    for (j, score) in scores.iter_mut().enumerate() {
        if hay[j] == needle[0] {
            *score = MATCH + bonus(bounds, j) - (j as i32).min(LEAD_CAP);
            best = best.max(*score);
        }
    }
    for (i, &c) in needle.iter().enumerate().skip(1) {
        if best == NEG {
            return None;
        }
        best = NEG;
        let mut run = NEG;
        for (k, score) in scores.iter_mut().enumerate() {
            // Before overwriting this slot it holds the consecutive match.
            // Carry the best earlier match forward with one more gap.
            let previous = *score;
            let prior = (previous + CONSEC).max(run);
            run = run.max(previous) - GAP;
            *score = if hay[i + k] == c && prior > NEG / 2 { prior + MATCH + bonus(bounds, i + k) } else { NEG };
            best = best.max(*score);
        }
    }
    (best != NEG).then_some(best - n as i32) // shorter names win ties
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(needle: &str, hay: &str) -> Option<i32> {
        let (key, bounds, _) = crate::index::key(hay);
        score(needle.as_bytes(), &key, bounds)
    }

    // Enumerate every placement of a short subsequence independently of the
    // optimized recurrence, including gaps and competing word starts.
    fn exhaustive(needle: &[u8], hay: &[u8], bounds: u64) -> Option<i32> {
        let mut best = None;
        for positions in 1u64..1 << hay.len() {
            if positions.count_ones() as usize != needle.len() {
                continue;
            }
            let mut last = None;
            let mut total = -(hay.len() as i32);
            let mut remaining = positions;
            for &c in needle {
                let at = remaining.trailing_zeros() as usize;
                if hay[at] != c {
                    break;
                }
                total += MATCH + bonus(bounds, at) + match last {
                    None => -(at as i32).min(LEAD_CAP),
                    Some(j) if at == j + 1 => CONSEC,
                    Some(j) => -((at - j - 1) as i32) * GAP,
                };
                last = Some(at);
                remaining &= remaining - 1;
            }
            if remaining == 0 {
                best = best.max(Some(total));
            }
        }
        best
    }

    #[test]
    fn all_short_matches_have_the_best_possible_score() {
        let binary = |len, bits: usize| (0..len).map(|i| b'a' + ((bits >> i) & 1usize) as u8).collect::<Vec<_>>();
        for n in 1usize..=5 {
            for h in 0..1 << n {
                let hay = binary(n, h);
                for m in 1..=n {
                    for q in 0..1 << m {
                        let needle = binary(m, q);
                        for bounds in 0..1 << n {
                            assert_eq!(score(&needle, &hay, bounds), exhaustive(&needle, &hay, bounds));
                        }
                    }
                }
            }
        }
        let mut hay = [b'a'; MAX_KEY + 1];
        hay[MAX_KEY - 1] = b'b';
        hay[MAX_KEY] = b'c';
        assert_eq!(single(b'b', &hay, 1 << 63), Some((MATCH + BOUND - LEAD_CAP - MAX_KEY as i32, true)));
        assert!(score(b"ab", &hay, 1 << 63).is_some());
        assert!(score(b"bc", &hay, u64::MAX).is_none());
        assert!(score(&hay, &hay, u64::MAX).is_none());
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
