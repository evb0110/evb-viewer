//! Case- and diacritic-insensitive name fold for UI filters.
use icu_normalizer::DecomposingNormalizerBorrowed;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// Lowercases `text`, decomposes it with NFD, and strips Unicode marks so
/// composed, decomposed, and unaccented queries match the same labels and names.
pub fn fold(text: &str) -> String {
    DecomposingNormalizerBorrowed::new_nfd()
        .normalize(&text.to_lowercase())
        .chars()
        .filter(|c| c.general_category_group() != GeneralCategoryGroup::Mark)
        .collect()
}
