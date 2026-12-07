//! Model confirmation of an uncertain page orientation (plan §6.2,
//! architecture §6.3). The geometry votes first (`ocr_vision` orientation
//! cues); when its confidence is under
//! [`crate::PreprocessSettings::confirm_orientation_below`] the
//! `layout_hint` role looks at the upload and reports the clockwise turn
//! that makes it upright. A confident answer that differs from the
//! measured turn re-runs preprocess and layout with it; no answer (an
//! outage, a refusal, low confidence) keeps the measured orientation.

use ocr_models::{ModelError, Role};
use ocr_vision::Gray;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::calls::{self, Caller};
use crate::prepare::model_jpeg;
use crate::prompts;

/// The long edge of the image sent for the orientation question: enough to
/// see letter shapes, small enough to stay a cheap call.
pub const ORIENTATION_IMAGE_LONG_EDGE: u32 = 1024;

/// An answer below this confidence is not acted on.
pub const MIN_ANSWER_CONFIDENCE: f64 = 0.5;

/// The model's answer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct OrientationAnswer {
    /// Clockwise turn that makes the upload upright (0, 90, 180, 270).
    pub rotation: u16,
    pub confidence: f64,
}

/// The trusted request text (no page content).
pub fn question(page_no: u32, total: Option<u32>) -> String {
    let page = match total {
        Some(t) => format!("Page {page_no} of {t}."),
        None => format!("Page {page_no}."),
    };
    format!(
        "{page} Which way up is this page image? Report the clockwise rotation that makes its main text upright."
    )
}

/// Parses a reply; `None` unless it names a quarter turn.
pub fn parse_answer(v: &Value) -> Option<OrientationAnswer> {
    let rotation = v.get("rotation")?.as_u64()?;
    if !matches!(rotation, 0 | 90 | 180 | 270) {
        return None;
    }
    let confidence = v
        .get("confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    Some(OrientationAnswer {
        rotation: rotation as u16,
        confidence,
    })
}

/// Asks the `layout_hint` role which way up `gray` (the decoded upload) is.
pub async fn ask(
    caller: &mut Caller<'_>,
    gray: &Gray,
    page_no: u32,
    total: Option<u32>,
) -> Result<Option<OrientationAnswer>, ModelError> {
    let text = question(page_no, total);
    let out = caller
        .run(Role::LayoutHint, 0, |step, prompt| {
            let edge = step.image_long_edge.min(ORIENTATION_IMAGE_LONG_EDGE);
            let (img, _) =
                model_jpeg(gray, edge, 1.0).map_err(|e| ModelError::config(e.to_string()))?;
            Ok(calls::request(Role::LayoutHint, prompt)
                .text(text)
                .image(img)
                .with_schema("orientation", prompts::layout_hint_schema()))
        })
        .await?;
    Ok(out.json.as_ref().and_then(parse_answer))
}

/// The turn to apply from an answer: the answer's when it is confident.
pub fn decide(answer: Option<OrientationAnswer>) -> Option<u16> {
    answer
        .filter(|a| a.confidence >= MIN_ANSWER_CONFIDENCE)
        .map(|a| a.rotation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_turn_that_stands_clear_lines_on_end_is_refused() {
        // QF-9605: the owner's upright, tilted exam photo was turned 270 on the model's answer.
        use crate::prepare::turn_crosses_clear_axis;
        assert!(turn_crosses_clear_axis(0, 0.9, 270));
        assert!(turn_crosses_clear_axis(0, 0.9, 90));
        assert!(
            !turn_crosses_clear_axis(0, 0.9, 180),
            "upside down keeps the lines across"
        );
        assert!(
            !turn_crosses_clear_axis(90, 0.9, 270),
            "a page measured on its side may turn"
        );
        assert!(
            !turn_crosses_clear_axis(0, 0.2, 270),
            "an unclear axis leaves it to the answer"
        );
    }

    #[test]
    fn answers_parse_and_only_confident_quarter_turns_are_used() {
        let a = parse_answer(&json!({"rotation": 180, "confidence": 0.9})).unwrap();
        assert_eq!((a.rotation, decide(Some(a))), (180, Some(180)));
        assert_eq!(
            parse_answer(&json!({"rotation": 45, "confidence": 1.0})),
            None
        );
        assert_eq!(parse_answer(&json!({"confidence": 1.0})), None);
        let unsure = parse_answer(&json!({"rotation": 90, "confidence": 0.2}));
        assert_eq!(decide(unsure), None);
        assert_eq!(decide(None), None);
        assert!(question(2, Some(3)).starts_with("Page 2 of 3."));
    }
}
