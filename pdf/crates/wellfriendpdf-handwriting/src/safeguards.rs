//! The one hard safeguard of the handwriting module: signatures and initials
//! are never synthesised. [`check_context`] refuses a request that sits in a
//! signature field, a signature annotation, or is labelled as a signature or
//! initials. Handwriting everywhere else is fully supported. (Monitoring is a
//! silent `handwriting.applied` event the host emits; see the UI module.)

/// What the host knows about the place the ink would go.
#[derive(Debug, Clone, Default)]
pub struct RegionContext {
    /// AcroForm field type of the widget under the region (`Sig`, `Tx`, ...).
    pub field_type: Option<String>,
    /// Annotation subtype (`Widget`, `Ink`, `Sig`, ...).
    pub annot_subtype: Option<String>,
    /// What the user says the text is for (`signature`, `initials`, `note`, ...).
    pub purpose: Option<String>,
    /// Field name, tooltip or the text label next to the region.
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    SignatureField,
    SignatureAnnotation,
    SignaturePurpose,
    SignatureLabel,
}

impl Refusal {
    /// A calm, plain-language message for the person using the tool.
    pub fn message(&self) -> &'static str {
        "Handwriting can't be created for signatures or initials. Sign this place yourself, or use the Sign tool, which records who signed."
    }
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::SignatureField => "signature_field",
            Refusal::SignatureAnnotation => "signature_annotation",
            Refusal::SignaturePurpose => "signature_purpose",
            Refusal::SignatureLabel => "signature_label",
        }
    }
}

fn norm(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { ' ' }).collect()
}

fn has_word(hay: &str, w: &str) -> bool {
    hay.split_whitespace().any(|t| t == w)
}

/// True when free text names a signature or initials. `purpose` is what the
/// person said the text is for, where a bare `initial` or `sign` is a clear
/// signal; in a field label those words are ordinary ("Initial diagnosis",
/// "Vital sign"), so only unambiguous phrases count there.
pub fn names_signature(text: &str, purpose: bool) -> bool {
    let raw: String = text.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
    let n = norm(text);
    // The squashed text catches `SignatureField`; `sig_1` is caught by the
    // whole-word check.
    let phrase = raw.contains("signature")
        || raw.contains("initials")
        || raw.contains("autograph")
        || raw.contains("countersign")
        || raw.contains("signhere")
        || raw.contains("signedby")
        || raw.contains("initialhere")
        || has_word(&n, "sig");
    phrase || (purpose && (has_word(&n, "initial") || has_word(&n, "sign") || has_word(&n, "signed")))
}

pub fn check_context(ctx: &RegionContext) -> Result<(), Refusal> {
    if let Some(t) = &ctx.field_type {
        let t = norm(t);
        if has_word(&t, "sig") || has_word(&t, "signature") {
            return Err(Refusal::SignatureField);
        }
    }
    if let Some(t) = &ctx.annot_subtype {
        let t = norm(t);
        if has_word(&t, "sig") || t.contains("signature") {
            return Err(Refusal::SignatureAnnotation);
        }
    }
    if let Some(p) = &ctx.purpose {
        if names_signature(p, true) {
            return Err(Refusal::SignaturePurpose);
        }
    }
    if let Some(l) = &ctx.label {
        if names_signature(l, false) {
            return Err(Refusal::SignatureLabel);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_contexts_are_refused() {
        let sig_field = RegionContext { field_type: Some("Sig".into()), ..Default::default() };
        assert_eq!(check_context(&sig_field), Err(Refusal::SignatureField));
        let sig_annot = RegionContext { annot_subtype: Some("Sig".into()), ..Default::default() };
        assert_eq!(check_context(&sig_annot), Err(Refusal::SignatureAnnotation));
        for p in ["signature", "Initials", "initial", "autograph", "my signature"] {
            let c = RegionContext { purpose: Some(p.into()), ..Default::default() };
            assert_eq!(check_context(&c), Err(Refusal::SignaturePurpose), "{p}");
        }
        for l in ["Signature", "Patient signature:", "SignatureField1", "Sign here", "Initials", "sig_2", "Signed by", "Countersignature"] {
            let c = RegionContext { label: Some(l.into()), ..Default::default() };
            assert_eq!(check_context(&c), Err(Refusal::SignatureLabel), "{l}");
        }
    }

    #[test]
    fn ordinary_contexts_are_allowed() {
        for l in ["Notes", "Remarks", "Address", "Diagnosis", "Date", "Design", "Assigned to", "Resignation date", "Initial diagnosis", "Vital sign", "Signed copy attached"] {
            let c = RegionContext { label: Some(l.into()), field_type: Some("Tx".into()), annot_subtype: Some("Widget".into()), purpose: Some("note".into()) };
            assert_eq!(check_context(&c), Ok(()), "{l}");
        }
        let ink = RegionContext { annot_subtype: Some("Ink".into()), ..Default::default() };
        assert_eq!(check_context(&ink), Ok(()));
        assert_eq!(check_context(&RegionContext::default()), Ok(()));
    }
}
