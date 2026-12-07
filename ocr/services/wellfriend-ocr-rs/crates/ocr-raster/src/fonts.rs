//! Standard-font resolution for hayro. The vendored `hayro-interpret` is
//! built without its bundled Foxit fonts, so the 12 Latin standard fonts
//! (Helvetica, Times and Courier families) resolve to the repository's
//! metric-compatible Liberation fonts (`public/fonts/pdf-edit`, SIL OFL),
//! compiled into the binary. Symbol and ZapfDingbats have no substitute and
//! do not draw; non-embedded fonts fall back to the closest family.

use std::sync::{Arc, OnceLock};

use hayro::hayro_interpret::font::{FontData, FontQuery, StandardFont};
use hayro::hayro_interpret::{FontResolverFn, InterpreterSettings};

macro_rules! liberation {
    ($file:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../public/fonts/pdf-edit/",
            $file
        ))
    };
}

static SANS: [&[u8]; 4] = [
    liberation!("LiberationSans-Regular.ttf"),
    liberation!("LiberationSans-Bold.ttf"),
    liberation!("LiberationSans-Italic.ttf"),
    liberation!("LiberationSans-BoldItalic.ttf"),
];
static SERIF: [&[u8]; 4] = [
    liberation!("LiberationSerif-Regular.ttf"),
    liberation!("LiberationSerif-Bold.ttf"),
    liberation!("LiberationSerif-Italic.ttf"),
    liberation!("LiberationSerif-BoldItalic.ttf"),
];
static MONO: [&[u8]; 4] = [
    liberation!("LiberationMono-Regular.ttf"),
    liberation!("LiberationMono-Bold.ttf"),
    liberation!("LiberationMono-Italic.ttf"),
    liberation!("LiberationMono-BoldItalic.ttf"),
];

fn data(bytes: &'static [u8]) -> FontData {
    Arc::new(bytes)
}

/// The Liberation face standing in for a standard font.
pub fn standard_font_bytes(font: StandardFont) -> Option<&'static [u8]> {
    use StandardFont::*;
    Some(match font {
        Helvetica => SANS[0],
        HelveticaBold => SANS[1],
        HelveticaOblique => SANS[2],
        HelveticaBoldOblique => SANS[3],
        TimesRoman => SERIF[0],
        TimesBold => SERIF[1],
        TimesItalic => SERIF[2],
        TimesBoldItalic => SERIF[3],
        Courier => MONO[0],
        CourierBold => MONO[1],
        CourierOblique => MONO[2],
        CourierBoldOblique => MONO[3],
        _ => return None,
    })
}

fn resolver() -> FontResolverFn {
    Arc::new(|query: &FontQuery| {
        let font = match query {
            FontQuery::Standard(s) => *s,
            FontQuery::Fallback(f) => f.pick_standard_font(),
        };
        standard_font_bytes(font).map(|b| (data(b), 0))
    })
}

/// Interpreter settings with the standard-font resolver.
pub fn interpreter_settings() -> InterpreterSettings {
    static SETTINGS: OnceLock<InterpreterSettings> = OnceLock::new();
    SETTINGS
        .get_or_init(|| InterpreterSettings {
            font_resolver: resolver(),
            ..InterpreterSettings::default()
        })
        .clone()
}
