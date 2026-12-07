//! JavaScript regular expressions on the linear-time `regex` crate (QF-4472).
//!
//! The ports used the backtracking `regress` crate, so a pattern such as
//! `^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$` took seconds on about 32 KB of crafted
//! input. `regex` guarantees time linear in the input, and it refuses the two
//! features that need backtracking (backreferences and lookaround), so a
//! pattern that compiles here can never be catastrophic. No pattern of ours
//! needs them; user-supplied patterns that use them are refused.
//!
//! [`translate`] keeps JavaScript's meaning where the two syntaxes differ:
//! `\d`, `\w` and `\b` are ASCII (not Unicode), `\s` is ECMAScript white
//! space, and `.` does not match any line terminator unless the `s` flag is
//! set.

use regex::{Regex, RegexBuilder};

/// ECMAScript `WhiteSpace` and `LineTerminator` (`\s`), as class items.
const JS_SPACE: &str =
    r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
/// `\d` and `\w` are ASCII in JavaScript.
const JS_DIGIT: &str = "0-9";
const JS_WORD: &str = "0-9A-Za-z_";
/// What `.` matches without the `s` flag: anything but a line terminator.
const JS_DOT: &str = r"[^\n\r\x{2028}\x{2029}]";

/// Compiled size cap for user-supplied patterns (the default is 10 MiB; a
/// 500-character pattern never needs more than this).
const SIZE_LIMIT: usize = 2 * 1024 * 1024;

/// A JavaScript pattern source rewritten into `regex` syntax. Escapes `regex`
/// would read differently are rewritten; everything else passes through, and
/// constructs `regex` lacks (backreferences, lookaround) make
/// [`compile`] fail.
pub fn translate(source: &str, dot_all: bool) -> String {
    let mut out = String::with_capacity(source.len() + 16);
    let mut chars = source.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let Some(next) = chars.next() else {
                    out.push('\\');
                    break;
                };
                let class = |items: &str, negated: bool| {
                    if negated {
                        format!("[^{items}]")
                    } else {
                        format!("[{items}]")
                    }
                };
                match next {
                    'd' => out.push_str(&class(JS_DIGIT, false)),
                    'D' => out.push_str(&class(JS_DIGIT, true)),
                    'w' => out.push_str(&class(JS_WORD, false)),
                    'W' => out.push_str(&class(JS_WORD, true)),
                    's' => out.push_str(&class(JS_SPACE, false)),
                    'S' => out.push_str(&class(JS_SPACE, true)),
                    // `[\b]` is a backspace inside a class.
                    'b' if in_class => out.push_str(r"\x08"),
                    'b' => out.push_str(r"(?-u:\b)"),
                    // `\<` and `\>` are word boundaries in `regex`, literals in
                    // JavaScript; `\/` is a literal slash.
                    '/' | '<' | '>' => out.push(next),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                // A leading `^` and a leading `]` belong to the class.
                if chars.peek() == Some(&'^') {
                    out.push('^');
                    chars.next();
                }
                if chars.peek() == Some(&']') {
                    // `[]` matches nothing and `[^]` anything in JavaScript.
                    chars.next();
                    in_class = false;
                    let negated = out.ends_with("[^");
                    out.truncate(out.len() - if negated { 2 } else { 1 });
                    out.push_str(if negated { r"[\s\S]" } else { r"[^\s\S]" });
                }
            }
            // `regex` reads `[` inside a class as a nested class.
            '[' => out.push_str(r"\["),
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            '.' if !in_class && !dot_all => out.push_str(JS_DOT),
            other => out.push(other),
        }
    }
    out
}

/// `new RegExp(source, flags)` on the linear engine. Flags: `i`, `m`, `s`,
/// `u` (always on: the haystack is a Rust string), `g` and `y` (iteration is
/// the caller's business). `Err` for any construct `regex` refuses.
pub fn compile(source: &str, flags: &str) -> Result<Regex, String> {
    if let Some(flag) = flags.chars().find(|flag| !"gimsuyd".contains(*flag)) {
        return Err(format!("unsupported flag {flag}"));
    }
    let dot_all = flags.contains('s');
    RegexBuilder::new(&translate(source, dot_all))
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .size_limit(SIZE_LIMIT)
        .build()
        .map_err(|error| error.to_string())
}

/// [`compile`] for a static pattern of ours.
pub fn literal(source: &str, flags: &str) -> Regex {
    compile(source, flags).unwrap_or_else(|error| panic!("static regex {source}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn javascript_meanings_are_kept() {
        let digits = literal(r"^\d+$", "");
        assert!(digits.is_match("0123"));
        assert!(!digits.is_match("\u{0663}"), "\\d is ASCII in JavaScript");
        let word = literal(r"^\w+$", "");
        assert!(!word.is_match("é"));
        let space = literal(r"^\s+$", "");
        assert!(space.is_match("\u{FEFF}\u{A0}\t"));
        assert!(!space.is_match("\u{85}"), "NEL is not JavaScript white space");
        let dot = literal(r"^.$", "");
        assert!(!dot.is_match("\r"));
        assert!(literal(r"^.$", "s").is_match("\r"));
        assert!(literal(r"<a\b", "i").is_match("<A href"));
        assert!(literal(r"[^\s@<>]", "").is_match("x"));
        assert!(literal(r"<\/p>", "i").is_match("</P>"));
        assert!(literal(r"[\b]", "").is_match("\u{8}"));
        assert!(literal(r"[[]", "").is_match("["));
        assert!(literal(r"^\<b\>$", "").is_match("<b>"));
        assert!(!literal(r"^[]$", "").is_match(""));
        assert!(literal(r"^[^]$", "").is_match("\n"));
    }

    #[test]
    fn backtracking_features_are_refused() {
        assert!(compile(r"(a)\1", "").is_err());
        assert!(compile(r"a(?=b)", "").is_err());
        assert!(compile(r"a(?!b)", "").is_err());
        assert!(compile(r"(?<=a)b", "").is_err());
        assert!(compile("a", "x").is_err());
    }

    /// QF-4472: the audit's ReDoS inputs at 64 KB finish in under 50 ms.
    #[test]
    fn adversarial_input_is_linear() {
        let n = 64 * 1024;
        let cases = [
            (r"^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$", format!("a@{}<", ".".repeat(n))),
            (r"\s+\n", format!("x{}x", " ".repeat(n))),
            (r"\n\s+", "\n".repeat(n)),
            (r"<[a-zA-Z][^>]*>", format!("<{}", "a".repeat(n))),
            (r"(a+)+$", format!("{}!", "a".repeat(n))),
        ];
        for (pattern, input) in cases {
            let regex = literal(pattern, "i");
            let started = Instant::now();
            let _ = regex.find_iter(&input).count();
            let took = started.elapsed();
            assert!(
                took < Duration::from_millis(50),
                "{pattern} took {took:?} on {} bytes",
                input.len()
            );
        }
    }
}
