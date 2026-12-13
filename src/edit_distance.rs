use strsim::damerau_levenshtein;

fn common_bytes(a: impl Iterator<Item = char>, b: impl Iterator<Item = char>) -> usize {
    a.zip(b)
        .take_while(|(x, y)| x == y)
        .map(|(c, _)| c.len_utf8())
        .sum()
}

pub fn distance(a: &str, b: &str, max_distance: i64) -> i64 {
    // Drop matching ends before computing the distance on the differing middle.
    let prefix = common_bytes(a.chars(), b.chars());
    let (a, b) = (&a[prefix..], &b[prefix..]);
    let suffix = common_bytes(a.chars().rev(), b.chars().rev());
    let (a, b) = (&a[..a.len() - suffix], &b[..b.len() - suffix]);

    // Each edit introduces at most one distinct character on each side.
    // For ASCII we can test this lower bound with one bit per character.
    if a.is_ascii() && b.is_ascii() {
        let letters = |s: &str| s.bytes().fold(0u128, |mask, byte| mask | (1 << byte));
        let (left, right) = (letters(a), letters(b));
        if i64::from((left & !right).count_ones()) > max_distance
            || i64::from((right & !left).count_ones()) > max_distance
        {
            return -1;
        }
    }

    let distance = if a.is_empty() || b.is_empty() {
        a.chars().count() + b.chars().count()
    } else {
        damerau_levenshtein(a, b)
    } as i64;
    if distance <= max_distance {
        distance
    } else {
        -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_distance_matches_unrestricted_damerau_levenshtein() {
        let words = [
            "",
            "a",
            "ca",
            "abc",
            "aaabb",
            "abcdef",
            "abcedf",
            "axyzwf",
            "café",
            "cafe",
            "日本語",
            "日本の語",
        ];
        for a in words {
            for b in words {
                let expected = damerau_levenshtein(a, b) as i64;
                for limit in 0..=3 {
                    assert_eq!(
                        distance(a, b, limit),
                        if expected > limit { -1 } else { expected },
                        "{a} vs {b} at {limit}"
                    );
                }
            }
        }
    }
}
