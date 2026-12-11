//! Checked, base-ten arithmetic for the explicitly supported v1 currency scales.

pub(crate) fn scale(currency: &str) -> Option<u32> {
    match currency {
        "USD" | "EUR" | "GBP" | "CAD" | "AUD" | "CHF" | "NZD" => Some(2),
        "JPY" | "KRW" => Some(0),
        "BHD" | "KWD" => Some(3),
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Decimal {
    coefficient: i128,
    scale: u32,
}

impl Decimal {
    #[cfg(feature = "providers")]
    pub(crate) fn from_minor_units(coefficient: i128, scale: u32) -> Self {
        Self { coefficient, scale }
    }

    pub fn parse(raw: &str, max_scale: u32) -> Option<Self> {
        let raw = raw.trim();
        let (body, negative) = if let Some(body) = raw.strip_prefix('-') {
            (body, true)
        } else if let Some(body) = raw
            .strip_prefix('(')
            .and_then(|body| body.strip_suffix(')'))
        {
            (body, true)
        } else {
            (raw.strip_prefix('+').unwrap_or(raw), false)
        };
        let (whole, fraction) = match body.split_once('.') {
            Some((_, "")) => return None,
            Some(parts) => parts,
            None => (body, ""),
        };
        if whole.is_empty()
            || whole.len() > 24
            || fraction.len() > max_scale as usize
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let scale = fraction.len() as u32;
        let coefficient = whole
            .parse::<i128>()
            .ok()?
            .checked_mul(power(scale)?)?
            .checked_add(if fraction.is_empty() {
                0
            } else {
                fraction.parse().ok()?
            })?;
        Some(Self {
            coefficient: if negative { -coefficient } else { coefficient },
            scale,
        })
    }

    pub fn minor_units(self, scale: u32) -> Option<i128> {
        if scale < self.scale {
            return None;
        }
        self.coefficient.checked_mul(power(scale - self.scale)?)
    }

    pub fn product_rounded(self, other: Self, scale: u32) -> Option<i128> {
        let combined = Self {
            coefficient: self.coefficient.checked_mul(other.coefficient)?,
            scale: self.scale.checked_add(other.scale)?,
        };
        if combined.scale <= scale {
            return combined.minor_units(scale);
        }
        let divisor = power(combined.scale - scale)?;
        let truncated = combined.coefficient / divisor;
        let remainder = (combined.coefficient % divisor).abs();
        if remainder >= divisor / 2 {
            truncated.checked_add(combined.coefficient.signum())
        } else {
            Some(truncated)
        }
    }
}

fn power(scale: u32) -> Option<i128> {
    10_i128.checked_pow(scale)
}

pub(crate) fn format(amount: i128, scale: u32) -> String {
    if scale == 0 {
        return amount.to_string();
    }
    let divisor = 10_u128.pow(scale);
    let magnitude = amount.unsigned_abs();
    let sign = if amount < 0 { "-" } else { "" };
    format!(
        "{sign}{}.{:0width$}",
        magnitude / divisor,
        magnitude % divisor,
        width = scale as usize
    )
}
