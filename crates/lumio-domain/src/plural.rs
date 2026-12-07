//! Singular / plural choice for counted UI text (English-style: exactly 1 is singular).
//! Port of `plural.ts`. Locales with richer plural rules go through gettext `ngettext` instead.

pub fn plural<T>(count: f64, one: impl FnOnce() -> T, other: impl FnOnce() -> T) -> T {
    if count == 1.0 {
        one()
    } else {
        other()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_for_exactly_one() {
        assert_eq!(plural(1.0, || "a", || "b"), "a");
        assert_eq!(plural(0.0, || "a", || "b"), "b");
        assert_eq!(plural(2.0, || "a", || "b"), "b");
    }
}
