//! File name patterns for "select by pattern": `*` stands for any number of
//! characters, `?` for exactly one. Case is ignored, also for accented letters.

/// A parsed file name pattern.
pub(crate) struct NamePattern {
    lowercase: String,
    chars: Vec<char>,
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
            chars: lowercase.chars().collect(),
            has_wildcard: lowercase.contains(['*', '?']),
            lowercase,
        })
    }

    /// A pattern with wildcards has to cover the whole name. Without them it
    /// matches any part of the name, like the directory filter.
    pub(crate) fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        if !self.has_wildcard {
            return name.contains(&self.lowercase);
        }
        wildcard_match(&self.chars, &name.chars().collect::<Vec<_>>())
    }
}

/// Matches greedily and, on a mismatch, lets the last `*` take one more
/// character. Only the last one has to be revisited, so this stays quadratic
/// at worst.
fn wildcard_match(pattern: &[char], name: &[char]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut last_star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                last_star = Some((p, n));
                p += 1;
            }
            Some(&expected) if expected == '?' || expected == name[n] => {
                p += 1;
                n += 1;
            }
            _ => {
                let Some((star, taken_to)) = last_star else {
                    return false;
                };
                last_star = Some((star, taken_to + 1));
                p = star + 1;
                n = taken_to + 1;
            }
        }
    }
    pattern[p..].iter().all(|&rest| rest == '*')
}
