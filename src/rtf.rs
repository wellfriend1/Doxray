//! Bounded RTF visible-text reader. Embedded objects and destinations are inert.

use crate::{RunError, store::Result};

#[derive(Clone, Copy)]
struct State {
    skipped: bool,
    fallback: usize,
    encoding: &'static encoding_rs::Encoding,
}

pub(crate) fn text(bytes: &[u8]) -> Result<String> {
    if !bytes.starts_with(b"{\\rtf") || bytes.len() > 4 << 20 {
        return Err(invalid("not a bounded RTF document"));
    }
    let mut offset = 0;
    let mut output = Vec::<u16>::new();
    let mut stack = Vec::new();
    let mut state = State {
        skipped: false,
        fallback: 1,
        encoding: encoding_rs::WINDOWS_1252,
    };
    let mut fallback_left = 0;
    while let Some(&byte) = bytes.get(offset) {
        offset += 1;
        if output.len() > 1 << 20 {
            return Err(invalid("RTF text exceeds its observation limit"));
        }
        match byte {
            b'{' => {
                if stack.len() == 128 {
                    return Err(invalid("RTF group depth exceeded"));
                }
                stack.push(state);
            }
            b'}' => {
                state = stack
                    .pop()
                    .ok_or_else(|| invalid("extra RTF group close"))?;
                fallback_left = 0;
                if stack.is_empty() {
                    if bytes[offset..]
                        .iter()
                        .any(|byte| !byte.is_ascii_whitespace())
                    {
                        return Err(invalid("unexpected data after the RTF root group"));
                    }
                    return Ok(String::from_utf16_lossy(&output));
                }
            }
            b'\r' | b'\n' => {}
            b'\\' => {
                let next = *bytes
                    .get(offset)
                    .ok_or_else(|| invalid("truncated RTF control"))?;
                if !next.is_ascii_alphabetic() {
                    offset += 1;
                    let character = match next {
                        b'*' => {
                            state.skipped = true;
                            None
                        }
                        b'\\' | b'{' | b'}' => Some(u16::from(next)),
                        b'~' => Some(0x00a0),
                        b'_' => Some(0x2011),
                        b'\'' => {
                            let hex = bytes
                                .get(offset..offset + 2)
                                .ok_or_else(|| invalid("truncated RTF hex escape"))?;
                            offset += 2;
                            let hex = std::str::from_utf8(hex)
                                .map_err(|_| invalid("invalid RTF hex escape"))?;
                            let byte = u8::from_str_radix(hex, 16)
                                .map_err(|_| invalid("invalid RTF hex escape"))?;
                            if fallback_left != 0 {
                                fallback_left -= 1;
                            } else if !state.skipped {
                                let single = [byte];
                                let (decoded, had_errors) =
                                    state.encoding.decode_without_bom_handling(&single);
                                if had_errors {
                                    return Err(invalid(
                                        "RTF escaped byte is not valid in its ANSI encoding",
                                    ));
                                }
                                output.extend(decoded.encode_utf16());
                            }
                            None
                        }
                        _ => None,
                    };
                    if let Some(character) = character {
                        emit(character, &mut fallback_left, state, &mut output);
                    }
                    continue;
                }
                let start = offset;
                while bytes.get(offset).is_some_and(u8::is_ascii_alphabetic) {
                    offset += 1;
                }
                let control = &bytes[start..offset];
                let start = offset;
                if bytes.get(offset) == Some(&b'-') {
                    offset += 1;
                }
                while bytes.get(offset).is_some_and(u8::is_ascii_digit) {
                    offset += 1;
                }
                let parameter = std::str::from_utf8(&bytes[start..offset])
                    .ok()
                    .and_then(|value| value.parse::<i32>().ok());
                if bytes.get(offset) == Some(&b' ') {
                    offset += 1;
                }
                match control {
                    b"fonttbl"
                    | b"colortbl"
                    | b"stylesheet"
                    | b"info"
                    | b"pict"
                    | b"object"
                    | b"objdata"
                    | b"filetbl"
                    | b"datastore"
                    | b"listtable"
                    | b"listoverridetable"
                    | b"fldinst"
                    | b"themedata"
                    | b"colorschememapping" => state.skipped = true,
                    b"bin" => {
                        let size = parameter
                            .and_then(|value| usize::try_from(value).ok())
                            .ok_or_else(|| invalid("invalid RTF binary length"))?;
                        offset = offset
                            .checked_add(size)
                            .filter(|end| *end <= bytes.len())
                            .ok_or_else(|| invalid("truncated RTF binary destination"))?;
                    }
                    b"ansicpg" if !state.skipped => {
                        state.encoding = match parameter {
                            Some(1250) => encoding_rs::WINDOWS_1250,
                            Some(1251) => encoding_rs::WINDOWS_1251,
                            Some(1252) => encoding_rs::WINDOWS_1252,
                            Some(1253) => encoding_rs::WINDOWS_1253,
                            Some(1254) => encoding_rs::WINDOWS_1254,
                            Some(1255) => encoding_rs::WINDOWS_1255,
                            Some(1256) => encoding_rs::WINDOWS_1256,
                            Some(1257) => encoding_rs::WINDOWS_1257,
                            Some(1258) => encoding_rs::WINDOWS_1258,
                            _ => {
                                return Err(invalid(
                                    "RTF ANSI code page is outside the supported single-byte profile",
                                ));
                            }
                        };
                    }
                    b"uc" => {
                        state.fallback = parameter
                            .filter(|value| (0..=16).contains(value))
                            .ok_or_else(|| invalid("invalid RTF Unicode fallback length"))?
                            as usize
                    }
                    b"u" if !state.skipped => {
                        let unit = parameter
                            .filter(|value| (-32768..=65535).contains(value))
                            .ok_or_else(|| invalid("invalid RTF Unicode code unit"))?;
                        output.push(unit as u16);
                        fallback_left = state.fallback;
                    }
                    b"par" | b"line" | b"row" | b"page" => {
                        emit(u16::from(b'\n'), &mut fallback_left, state, &mut output)
                    }
                    b"tab" | b"cell" => {
                        emit(u16::from(b'\t'), &mut fallback_left, state, &mut output)
                    }
                    _ => {}
                }
            }
            character => {
                if fallback_left != 0 {
                    fallback_left -= 1;
                } else if !state.skipped {
                    let single = [character];
                    let (decoded, had_errors) = state.encoding.decode_without_bom_handling(&single);
                    if had_errors {
                        return Err(invalid("invalid byte in RTF text encoding"));
                    }
                    output.extend(decoded.encode_utf16());
                }
            }
        }
    }
    Err(invalid("RTF root group is incomplete"))
}

fn emit(character: u16, fallback: &mut usize, state: State, output: &mut Vec<u16>) {
    if *fallback != 0 {
        *fallback -= 1;
    } else if !state.skipped {
        output.push(character);
    }
}

fn invalid(message: &str) -> RunError {
    RunError::Invalid(message.into())
}
