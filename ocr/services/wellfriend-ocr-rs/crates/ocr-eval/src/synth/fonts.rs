//! Fonts for synthetic pages. Latin and Cyrillic (Russian, Ukrainian,
//! Serbian) always come from the repository's Liberation fonts
//! (`public/fonts/pdf-edit`), which cover both alphabets; any font listed
//! in `WELLFRIEND_OCR_SYNTH_EXTRA_FONTS` that covers a Cyrillic alphabet is
//! added to it, for more letter shapes. Devanagari and Arabic are
//! used when a font covering them is found: the repository has none, so the
//! library looks at `WELLFRIEND_OCR_SYNTH_EXTRA_FONTS` (paths separated by
//! `:`) and a few common system locations (Noto, FreeFont, DejaVu). Pages in
//! those scripts are skipped, with a note, where no such font exists.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SynthScript {
    Latin,
    Devanagari,
    Arabic,
    /// Cyrillic, Russian vocabulary.
    Russian,
    /// Cyrillic, Ukrainian vocabulary (і ї є ґ).
    Ukrainian,
    /// Cyrillic, Serbian vocabulary (ђ ј љ њ ћ џ).
    Serbian,
}

impl SynthScript {
    /// ISO 15924 code.
    pub fn code(self) -> &'static str {
        match self {
            SynthScript::Latin => "Latn",
            SynthScript::Devanagari => "Deva",
            SynthScript::Arabic => "Arab",
            SynthScript::Russian | SynthScript::Ukrainian | SynthScript::Serbian => "Cyrl",
        }
    }

    /// The Cyrillic alphabets.
    pub fn is_cyrillic(self) -> bool {
        matches!(
            self,
            SynthScript::Russian | SynthScript::Ukrainian | SynthScript::Serbian
        )
    }

    /// An alphabet with capital letters and Latin-style sentence
    /// punctuation (Latin and Cyrillic): sentences start with a capital,
    /// some words take a comma, and pages may carry any layout.
    pub fn is_cased(self) -> bool {
        self == SynthScript::Latin || self.is_cyrillic()
    }

    /// BCP-47 language of the vocabulary.
    pub fn language(self) -> &'static str {
        match self {
            SynthScript::Latin => "en",
            SynthScript::Devanagari => "hi",
            SynthScript::Arabic => "ar",
            SynthScript::Russian => "ru",
            SynthScript::Ukrainian => "uk",
            SynthScript::Serbian => "sr",
        }
    }

    fn probe(self) -> &'static str {
        match self {
            SynthScript::Latin => "Ag",
            SynthScript::Devanagari => "कखगमनसह्ि",
            SynthScript::Arabic => "ابتسمكلنهي",
            SynthScript::Russian => "АБЖЩЯабвдйрущфыэюяёЁ",
            SynthScript::Ukrainian => "ҐЄІЇґєії",
            SynthScript::Serbian => "ЂЈЉЊЋЏђјљњћџ",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontStyle {
    Regular,
    Bold,
}

/// One loaded font.
#[derive(Clone, Debug)]
pub struct SynthFont {
    pub name: String,
    pub script: SynthScript,
    pub style: FontStyle,
    pub data: Arc<Vec<u8>>,
}

/// The fonts a generator can draw with.
#[derive(Clone, Debug, Default)]
pub struct FontLibrary {
    pub fonts: Vec<SynthFont>,
}

/// The repository's Latin fonts.
pub fn repo_font_dir() -> PathBuf {
    std::env::var_os("WELLFRIEND_OCR_SYNTH_FONT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../public/fonts/pdf-edit")
        })
}

const SYSTEM_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/noto/NotoSansDevanagari-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSerif.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

const CYRILLIC: &[SynthScript] = &[
    SynthScript::Russian,
    SynthScript::Ukrainian,
    SynthScript::Serbian,
];

fn covers(data: &[u8], script: SynthScript) -> bool {
    let Some(face) = rustybuzz::Face::from_slice(data, 0) else {
        return false;
    };
    script.probe().chars().all(|c| face.glyph_index(c).is_some())
        // Shaping needs the script's OpenType layout, not just glyphs.
        && (script.is_cased() || face.tables().gsub.is_some())
}

impl FontLibrary {
    /// Latin from the repository plus any extra-script fonts found.
    pub fn load_default() -> FontLibrary {
        let mut lib = FontLibrary::default();
        let dir = repo_font_dir();
        for (file, style) in [
            ("LiberationSans-Regular.ttf", FontStyle::Regular),
            ("LiberationSerif-Regular.ttf", FontStyle::Regular),
            ("LiberationSans-Bold.ttf", FontStyle::Bold),
            ("LiberationSerif-Bold.ttf", FontStyle::Bold),
        ] {
            if let Ok(data) = std::fs::read(dir.join(file))
                && rustybuzz::Face::from_slice(&data, 0).is_some()
            {
                lib.fonts.push(SynthFont {
                    name: file.trim_end_matches(".ttf").into(),
                    script: SynthScript::Latin,
                    style,
                    data: Arc::new(data),
                });
            }
        }
        // The same files for the Cyrillic alphabets, appended after every
        // other font so the Latin, Devanagari and Arabic choices (and so
        // the standard set) stay as they were.
        let cyrillic: Vec<SynthFont> = lib
            .fonts
            .iter()
            .flat_map(|f| {
                CYRILLIC
                    .iter()
                    .filter(|&&s| covers(&f.data, s))
                    .map(|&script| SynthFont {
                        script,
                        ..f.clone()
                    })
            })
            .collect();
        let extra: Vec<PathBuf> = std::env::var("WELLFRIEND_OCR_SYNTH_EXTRA_FONTS")
            .map(|v| {
                v.split(':')
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        let mut extra_cyrillic = Vec::new();
        for (k, path) in extra
            .iter()
            .cloned()
            .chain(SYSTEM_CANDIDATES.iter().map(PathBuf::from))
            .enumerate()
        {
            let Ok(data) = std::fs::read(&path) else {
                continue;
            };
            if k < extra.len() {
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let shared = Arc::new(data.clone());
                for &script in CYRILLIC {
                    if covers(&data, script) {
                        extra_cyrillic.push(SynthFont {
                            name: name.clone(),
                            script,
                            style: FontStyle::Regular,
                            data: shared.clone(),
                        });
                    }
                }
            }
            for script in [SynthScript::Devanagari, SynthScript::Arabic] {
                if !lib.has_script(script) && covers(&data, script) {
                    let name = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    lib.fonts.push(SynthFont {
                        name,
                        script,
                        style: FontStyle::Regular,
                        data: Arc::new(data.clone()),
                    });
                }
            }
        }
        lib.fonts.extend(cyrillic);
        lib.fonts.extend(extra_cyrillic);
        lib
    }

    pub fn has_script(&self, script: SynthScript) -> bool {
        self.fonts.iter().any(|f| f.script == script)
    }

    /// Fonts for a script and style (bold falls back to regular).
    pub fn candidates(&self, script: SynthScript, style: FontStyle) -> Vec<&SynthFont> {
        let exact: Vec<&SynthFont> = self
            .fonts
            .iter()
            .filter(|f| f.script == script && f.style == style)
            .collect();
        if exact.is_empty() {
            self.fonts.iter().filter(|f| f.script == script).collect()
        } else {
            exact
        }
    }
}
