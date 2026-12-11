//! Tesseract language codes used by plans and the extraction catalog.

use std::path::PathBuf;

use crate::RunError;
use crate::store::Result;

pub(crate) const DEFAULT: &str = "eng";
const MAX_SELECTED: usize = 8;

fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    include_str!("ocr_languages.tsv").lines().filter_map(|line| line.split_once('\t'))
}

pub(crate) fn validate(selection: &[String]) -> Result<()> {
    if selection.len() > MAX_SELECTED {
        return Err(RunError::Invalid(format!("select at most {MAX_SELECTED} OCR languages")));
    }
    for (index, code) in selection.iter().enumerate() {
        if !languages().any(|(known, _)| known == code) {
            return Err(RunError::Invalid("unknown OCR language code; use the extraction catalog".into()));
        }
        if selection[..index].contains(code) {
            return Err(RunError::Invalid(format!("OCR language is listed twice: {code}")));
        }
    }
    Ok(())
}

pub(crate) fn binary() -> PathBuf {
    std::env::var_os("DOXRAY_TESSERACT").map_or_else(|| PathBuf::from("/usr/bin/tesseract"), PathBuf::from)
}

pub(crate) fn data_directory() -> PathBuf {
    std::env::var_os("DOXRAY_TESSDATA").map_or_else(
        || PathBuf::from("/usr/share/tesseract-ocr/5/tessdata"),
        PathBuf::from,
    )
}

pub(crate) fn catalog() -> serde_json::Value {
    let data = data_directory();
    let available = cfg!(feature = "providers") && binary().is_file();
    let languages: Vec<_> = languages().map(|(code, name)| serde_json::json!({
        "code":code, "name":name, "installed":available && data.join(format!("{code}.traineddata")).is_file(),
    })).collect();
    serde_json::json!({"default":DEFAULT, "max_selected":MAX_SELECTED, "languages":languages})
}
