use icu_collator::options::{AlternateHandling, CollatorOptions};
use icu_collator::preferences::CollationNumericOrdering;
use icu_collator::{Collator, CollatorBorrowed, CollatorPreferences};
use icu_locale_core::Locale;
use icu_normalizer::{ComposingNormalizer, ComposingNormalizerBorrowed};
use std::{cmp::Ordering, sync::OnceLock};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortMode {
    Name,
    Modified,
    Size,
}

impl SortMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Name => Self::Modified,
            Self::Modified => Self::Size,
            Self::Size => Self::Name,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Modified => "Modified",
            Self::Size => "Size",
        }
    }
}

static FILE_NAME_COLLATORS: OnceLock<FileNameCollators> = OnceLock::new();
static NFC_NORMALIZER: ComposingNormalizerBorrowed<'static> = ComposingNormalizer::new_nfc();

/// The two collators for one locale, both with numeric ordering.
struct FileNameCollators {
    /// Default options: punctuation and spaces are significant.
    strict: CollatorBorrowed<'static>,
    /// Punctuation and spaces are ignored unless the names are otherwise equal.
    shifted: CollatorBorrowed<'static>,
}

/// Compares filenames using the user's system locale and numeric collation.
///
/// The collator normalizes canonically equivalent Unicode forms and orders digit runs by numeric
/// value, so `file2` sorts before `file10`.
///
/// Names that start with punctuation (`.config`, `_build`) sort before the others. Inside a name,
/// punctuation and spaces only break ties, so `linux-cheat-sheet` sorts before `Linux_parancsok`
/// (`c` before `p`) instead of being decided by `-` versus `_`.
pub(crate) fn natural_cmp(left: &str, right: &str) -> Ordering {
    natural_cmp_with_collators(file_name_collators(), left, right)
}

fn natural_cmp_with_collators(collators: &FileNameCollators, left: &str, right: &str) -> Ordering {
    let (left_lead, left_rest) = split_leading_punctuation(left);
    let (right_lead, right_rest) = split_leading_punctuation(right);
    let order = match (left_lead.is_empty(), right_lead.is_empty()) {
        (false, true) => return Ordering::Less,
        (true, false) => return Ordering::Greater,
        _ => collators.strict.compare(left_lead, right_lead),
    };

    order
        .then_with(|| collators.shifted.compare(left_rest, right_rest))
        .then_with(|| collators.strict.compare(left, right))
        .then_with(|| {
            let left_normalized = NFC_NORMALIZER.normalize(left);
            let right_normalized = NFC_NORMALIZER.normalize(right);
            numeric_padding_cmp(left_normalized.as_ref(), right_normalized.as_ref())
        })
}

/// Splits `name` into its leading run of punctuation, spaces and symbols, and the rest.
fn split_leading_punctuation(name: &str) -> (&str, &str) {
    let split = name
        .char_indices()
        .find(|(_, ch)| ch.is_alphanumeric())
        .map_or(name.len(), |(index, _)| index);
    name.split_at(split)
}

fn numeric_padding_cmp(left: &str, right: &str) -> Ordering {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    let mut left_index = 0;
    let mut right_index = 0;

    while let (Some(&left_byte), Some(&right_byte)) =
        (left_bytes.get(left_index), right_bytes.get(right_index))
    {
        if left_byte.is_ascii_digit() && right_byte.is_ascii_digit() {
            let left_end = digit_run_end(left_bytes, left_index);
            let right_end = digit_run_end(right_bytes, right_index);
            let order =
                compare_numeric_runs(&left[left_index..left_end], &right[right_index..right_end]);
            if !order.is_eq() {
                return order;
            }
            left_index = left_end;
            right_index = right_end;
            continue;
        }
        if left_byte != right_byte {
            return Ordering::Equal;
        }
        left_index += 1;
        right_index += 1;
    }

    Ordering::Equal
}

fn digit_run_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    index
}

fn compare_numeric_runs(left: &str, right: &str) -> Ordering {
    let left_trimmed = left.trim_start_matches('0');
    let right_trimmed = right.trim_start_matches('0');
    let left_normalized = if left_trimmed.is_empty() {
        "0"
    } else {
        left_trimmed
    };
    let right_normalized = if right_trimmed.is_empty() {
        "0"
    } else {
        right_trimmed
    };

    match left_normalized.len().cmp(&right_normalized.len()) {
        Ordering::Equal => match left_normalized.cmp(right_normalized) {
            Ordering::Equal => left.len().cmp(&right.len()),
            order => order,
        },
        order => order,
    }
}

fn file_name_collators() -> &'static FileNameCollators {
    FILE_NAME_COLLATORS.get_or_init(|| {
        let locale = sys_locale::get_locale().unwrap_or_else(|| "und".to_string());
        collators_for_locale(&locale)
    })
}

fn collators_for_locale(locale: &str) -> FileNameCollators {
    let locale = locale
        .parse::<Locale>()
        .unwrap_or_else(|_| "und".parse().expect("und must be a valid locale"));
    let mut shifted_options = CollatorOptions::default();
    shifted_options.alternate_handling = Some(AlternateHandling::Shifted);
    FileNameCollators {
        strict: collator_for_locale(&locale, CollatorOptions::default()),
        shifted: collator_for_locale(&locale, shifted_options),
    }
}

fn collator_for_locale(locale: &Locale, options: CollatorOptions) -> CollatorBorrowed<'static> {
    let mut preferences = CollatorPreferences::from(locale.clone());
    preferences.numeric_ordering = Some(CollationNumericOrdering::True);
    Collator::try_new(preferences, options).unwrap_or_else(|_| {
        Collator::try_new(Default::default(), options)
            .expect("root collation data must be available")
    })
}

#[cfg(test)]
pub(super) fn natural_cmp_for_locale(locale: &str, left: &str, right: &str) -> Ordering {
    natural_cmp_with_collators(&collators_for_locale(locale), left, right)
}

#[cfg(test)]
#[path = "tests/sort.rs"]
mod tests;
