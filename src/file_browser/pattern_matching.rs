//! File name patterns for "select by pattern": `*` stands for any number of
//! characters, `?` for exactly one. Case is ignored, also for accented letters.

/// A parsed file name pattern.
pub(crate) struct NamePattern {
    lowercase: String,
    has_wildcard: bool,
}

impl NamePattern {
    /// Returns `None` for a blank pattern, which selects nothing.
    pub(crate) fn new(pattern: &str) -> Option<Self> {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return None;
        }
        let lowercase = pattern.to_lowercase();
        Some(Self {
            has_wildcard: lowercase.contains(['*', '?']),
            lowercase,
        })
    }

    /// Matches an entry's lowercase `name_key`, so names are not lowercased
    /// again for every pattern. A pattern with wildcards has to cover the whole
    /// name. Without them it matches any part of the name, like the directory
    /// filter.
    pub(crate) fn matches_key(&self, name_key: &str) -> bool {
        if self.has_wildcard {
            wildcard_match(&self.lowercase, name_key)
        } else {
            name_key.contains(&self.lowercase)
        }
    }
}

/// Matches greedily and, on a mismatch, lets the last `*` take one more
/// character. Only the last one has to be revisited, so this stays quadratic
/// at worst. Positions are byte offsets, so neither string is copied.
fn wildcard_match(pattern: &str, name: &str) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut last_star: Option<(usize, usize)> = None;
    while let Some(actual) = name[n..].chars().next() {
        match pattern[p..].chars().next() {
            Some('*') => {
                last_star = Some((p, n));
                p += 1;
            }
            Some(expected) if expected == '?' || expected == actual => {
                p += expected.len_utf8();
                n += actual.len_utf8();
            }
            _ => {
                let Some((star, taken_to)) = last_star else {
                    return false;
                };
                let taken = name[taken_to..].chars().next().map_or(0, char::len_utf8);
                last_star = Some((star, taken_to + taken));
                p = star + 1;
                n = taken_to + taken;
            }
        }
    }
    pattern[p..].chars().all(|rest| rest == '*')
}
