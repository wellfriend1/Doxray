//! Safe `LIKE` / `ILIKE` patterns from user input (QF-4474). PostgreSQL treats
//! `%` and `_` in a pattern as wildcards and `\` as the escape character, so a
//! search for `john%` or `a_c` must escape them before it becomes a pattern.
//! Every caller pairs these patterns with an explicit `ESCAPE '\'` clause
//! ([`ESCAPE`]); equality checks never use `ILIKE` at all: they compare
//! `lower(column) = lower($1)`.

/// The clause every escaped pattern is compared with.
pub const ESCAPE: &str = r"ESCAPE '\'";

/// `value` with `\`, `%` and `_` escaped by a backslash.
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    for c in value.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `%value%` with the value escaped: a literal substring search.
pub fn contains(value: &str) -> String {
    format!("%{}%", escape(value))
}

/// `value%` with the value escaped: a literal prefix search.
pub fn prefix(value: &str) -> String {
    format!("{}%", escape(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_are_literal() {
        assert_eq!(escape("john%"), r"john\%");
        assert_eq!(escape("a_c"), r"a\_c");
        assert_eq!(escape(r"back\slash"), r"back\\slash");
        assert_eq!(contains("a_c"), r"%a\_c%");
        assert_eq!(prefix("john%"), r"john\%%");
        assert_eq!(contains("plain"), "%plain%");
    }
}
