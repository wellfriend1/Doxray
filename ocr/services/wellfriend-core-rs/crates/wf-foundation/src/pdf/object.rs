//! pdf-lib's object serialisation (`core/objects/*`): `PDFName`,
//! `PDFNumber` (`numberToString`), `PDFHexString`, `PDFString`, `PDFRef`,
//! `PDFArray` (`[ a b ]`) and `PDFDict` (one `/Key value` per line, in
//! insertion order).

use crate::js;

/// `numberToString(num)` (pdf-lib `utils/numbers.ts`): `String(num)` with
/// the exponent forms of very small and very large numbers written out.
pub fn number_to_string(value: f64) -> String {
    let mut num = value;
    let mut text = js::number_to_string(num);
    if num.abs() < 1.0 {
        // `parseInt(num.toString().split('e-')[1])`
        let exponent = text
            .split("e-")
            .nth(1)
            .map(|tail| {
                tail.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .and_then(|digits| digits.parse::<i32>().ok())
            .unwrap_or(0);
        if exponent != 0 {
            let negative = num < 0.0;
            if negative {
                num *= -1.0;
            }
            num *= 10_f64.powf(f64::from(exponent - 1));
            let digits = js::number_to_string(num);
            text = format!(
                "0.{}{}",
                "0".repeat((exponent - 1).max(0) as usize),
                digits.get(2..).unwrap_or("")
            );
            if negative {
                text = format!("-{text}");
            }
        }
    } else {
        let exponent = text
            .split('+')
            .nth(1)
            .and_then(|tail| tail.parse::<i32>().ok())
            .unwrap_or(0);
        if exponent > 20 {
            let shift = exponent - 20;
            num /= 10_f64.powf(f64::from(shift));
            text = format!(
                "{}{}",
                js::number_to_string(num),
                "0".repeat(shift as usize)
            );
        }
    }
    text
}

/// `PDFHexString.fromText(value)`: UTF-16BE with a byte-order mark, as
/// upper-case hex digits inside `< >`.
pub fn hex_text(value: &str) -> String {
    let mut out = String::from("<FEFF");
    for unit in value.encode_utf16() {
        out.push_str(&format!("{unit:04X}"));
    }
    out.push('>');
    out
}

/// One direct PDF object.
#[derive(Debug, Clone)]
pub enum Obj {
    Name(String),
    Number(f64),
    /// Hex digits (without the angle brackets).
    Hex(String),
    /// A literal string's already-escaped content (without the parentheses).
    Str(String),
    Ref(u32),
    Array(Vec<Obj>),
    Dict(Dict),
}

/// `PDFDict`: entries in insertion order; `set` replaces an existing key in
/// place.
#[derive(Debug, Clone, Default)]
pub struct Dict(pub Vec<(String, Obj)>);

impl Dict {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, key: &str, value: Obj) {
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some(entry) => entry.1 = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }

    pub fn with(mut self, key: &str, value: Obj) -> Self {
        self.set(key, value);
        self
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"<<\n");
        for (key, value) in &self.0 {
            write_name(key, out);
            out.push(b' ');
            value.write(out);
            out.push(b'\n');
        }
        out.extend_from_slice(b">>");
    }
}

/// `CharCodes` whitespace and delimiters, and `#` (`IsIrregular`).
fn irregular(byte: u8) -> bool {
    matches!(
        byte,
        0 | b'\t'
            | b'\n'
            | 0x0c
            | b'\r'
            | b' '
            | b'('
            | b')'
            | b'<'
            | b'>'
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'/'
            | b'%'
            | b'#'
    )
}

/// `PDFName.of(name).toString()`.
fn write_name(name: &str, out: &mut Vec<u8>) {
    out.push(b'/');
    for unit in name.encode_utf16() {
        if (0x21..=0x7e).contains(&unit) && !irregular(unit as u8) {
            out.push(unit as u8);
        } else {
            out.extend_from_slice(format!("#{unit:02X}").as_bytes());
        }
    }
}

impl Obj {
    pub fn name(value: &str) -> Self {
        Self::Name(value.to_owned())
    }

    pub fn numbers(values: &[f64]) -> Self {
        Self::Array(values.iter().map(|value| Self::Number(*value)).collect())
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::Name(name) => write_name(name, out),
            Self::Number(value) => out.extend_from_slice(number_to_string(*value).as_bytes()),
            Self::Hex(digits) => {
                out.push(b'<');
                out.extend_from_slice(digits.as_bytes());
                out.push(b'>');
            }
            Self::Str(text) => {
                out.push(b'(');
                out.extend_from_slice(text.as_bytes());
                out.push(b')');
            }
            Self::Ref(number) => out.extend_from_slice(format!("{number} 0 R").as_bytes()),
            Self::Array(items) => {
                out.extend_from_slice(b"[ ");
                for item in items {
                    item.write(out);
                    out.push(b' ');
                }
                out.push(b']');
            }
            Self::Dict(dict) => dict.write(out),
        }
    }
}

/// `PDFStream.copyBytesInto`: the dictionary (with `/Length` set last unless
/// already present), `stream`, the contents and `endstream`.
pub fn write_stream(mut dict: Dict, contents: &[u8], out: &mut Vec<u8>) {
    dict.set("Length", Obj::Number(contents.len() as f64));
    dict.write(out);
    out.extend_from_slice(b"\nstream\n");
    out.extend_from_slice(contents);
    out.extend_from_slice(b"\nendstream");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_follow_pdf_lib() {
        assert_eq!(number_to_string(595.28), "595.28");
        assert_eq!(number_to_string(-0.0), "0");
        assert_eq!(number_to_string(0.30000000000000004), "0.30000000000000004");
        // pdf-lib's own result for 1e-7 (0.1 times 1e6 is not exact).
        assert_eq!(number_to_string(1e-7), "0.00000009999999999999999");
        assert_eq!(number_to_string(1e21), "1000000000000000000000");
        assert_eq!(number_to_string(12.0), "12");
    }

    #[test]
    fn serialisation_matches_pdf_lib() {
        let mut out = Vec::new();
        Dict::new()
            .with("Type", Obj::name("Page"))
            .with("MediaBox", Obj::numbers(&[0.0, 0.0, 595.28, 841.89]))
            .with("Empty", Obj::Dict(Dict::new()))
            .with("Kids", Obj::Array(vec![Obj::Ref(7)]))
            .with("Annots", Obj::Array(Vec::new()))
            .write(&mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "<<\n/Type /Page\n/MediaBox [ 0 0 595.28 841.89 ]\n/Empty <<\n>>\n/Kids [ 7 0 R ]\n/Annots [ ]\n>>"
        );
        assert_eq!(hex_text("W\u{e9}"), "<FEFF005700E9>");
        let mut name = Vec::new();
        write_name("A B#", &mut name);
        assert_eq!(name, b"/A#20B#23");
    }
}
