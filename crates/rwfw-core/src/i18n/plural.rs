//! The plural forms of the CLDR, written by hand for the languages rwfw knows: `en`, `pt` (and
//! `pt-PT`), `es`, `fr`, `de` and `it`. Any other language has `one` for 1 and `other` for the
//! rest, and the boot warns about it.
//!
//! The count is an integer, so only the rules for integers are here. `many` is the CLDR's form
//! for the millions in `es`, `fr`, `it` and `pt`; a catalog without it gets `other`.

/// A plural category of the CLDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Category {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl Category {
    pub(crate) const ALL: [Category; 6] = [
        Category::Zero,
        Category::One,
        Category::Two,
        Category::Few,
        Category::Many,
        Category::Other,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Category::Zero => "zero",
            Category::One => "one",
            Category::Two => "two",
            Category::Few => "few",
            Category::Many => "many",
            Category::Other => "other",
        }
    }

    pub(crate) fn parse(name: &str) -> Option<Category> {
        Category::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// The language of a tag: `pt` for `pt-BR`.
pub(crate) fn language(tag: &str) -> &str {
    tag.split('-').next().unwrap_or(tag)
}

/// Whether the rules of `tag`'s language are written here.
pub(crate) fn is_known(tag: &str) -> bool {
    matches!(language(tag), "en" | "pt" | "es" | "fr" | "de" | "it")
}

/// The forms every text in `tag`'s language needs.
pub(crate) fn required(_tag: &str) -> &'static [Category] {
    &[Category::One, Category::Other]
}

/// A multiple of a million, which is not zero: the CLDR's `many` in `es`, `fr`, `it` and `pt`.
fn millions(n: u64) -> bool {
    n != 0 && n % 1_000_000 == 0
}

/// The category of `n` (the absolute value of the count) in the language of `tag`.
pub(crate) fn category(tag: &str, n: u64) -> Category {
    if tag == "pt-PT" {
        return match n {
            1 => Category::One,
            n if millions(n) => Category::Many,
            _ => Category::Other,
        };
    }
    match language(tag) {
        "en" | "de" => {
            if n == 1 {
                Category::One
            } else {
                Category::Other
            }
        }
        "es" | "it" => match n {
            1 => Category::One,
            n if millions(n) => Category::Many,
            _ => Category::Other,
        },
        "pt" | "fr" => match n {
            0 | 1 => Category::One,
            n if millions(n) => Category::Many,
            _ => Category::Other,
        },
        _ => {
            if n == 1 {
                Category::One
            } else {
                Category::Other
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(tag: &str, counts: &[u64]) -> Vec<&'static str> {
        counts.iter().map(|n| category(tag, *n).name()).collect()
    }

    #[test]
    fn english_has_one_for_one_alone() {
        assert_eq!(
            names("en", &[0, 1, 2, 1000]),
            ["other", "one", "other", "other"]
        );
        assert_eq!(names("en-GB", &[1, 2]), ["one", "other"]);
        assert_eq!(names("de", &[1, 0]), ["one", "other"]);
    }

    #[test]
    fn portuguese_has_one_for_zero_and_one() {
        assert_eq!(
            names("pt", &[0, 1, 2, 1000]),
            ["one", "one", "other", "other"]
        );
        assert_eq!(names("pt-BR", &[0, 1, 2]), ["one", "one", "other"]);
        assert_eq!(names("fr", &[0, 1, 2]), ["one", "one", "other"]);
    }

    #[test]
    fn european_portuguese_has_one_for_one_alone() {
        assert_eq!(names("pt-PT", &[0, 1, 2]), ["other", "one", "other"]);
    }

    #[test]
    fn spanish_and_italian_have_one_for_one_alone() {
        assert_eq!(names("es", &[0, 1, 2]), ["other", "one", "other"]);
        assert_eq!(names("it", &[0, 1, 2]), ["other", "one", "other"]);
    }

    #[test]
    fn the_millions_are_many_in_the_romance_languages() {
        assert_eq!(category("es", 1_000_000), Category::Many);
        assert_eq!(category("pt", 2_000_000), Category::Many);
        assert_eq!(category("pt", 1_000_001), Category::Other);
        assert_eq!(category("en", 1_000_000), Category::Other);
    }

    #[test]
    fn another_language_has_one_and_other() {
        assert!(!is_known("ja"));
        assert_eq!(names("ja", &[0, 1, 2]), ["other", "one", "other"]);
    }

    #[test]
    fn a_category_has_a_name_and_back() {
        for category in Category::ALL {
            assert_eq!(Category::parse(category.name()), Some(category));
        }
        assert_eq!(Category::parse("several"), None);
    }
}
