//! Native HEIF clean-aperture geometry. The installed original image loader
//! reduces fractional resolution before its asymmetric integer crop rounding.
//! Keep that arithmetic distinct from resize/filter rounding. Behavioral source:
//! libheif v1.23.2 box.cc and security_limits.h; no foreign engine is invoked.
use crate::{Failure, Result, codec};

#[derive(Clone, Copy)]
struct Fraction {
    numerator: i64,
    denominator: i64,
}
impl Fraction {
    fn seed(mut numerator: i64, mut denominator: i64) -> Result<Self> {
        if !(i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&numerator)
            || !(1..=i64::from(i32::MAX)).contains(&denominator)
        {
            return Err(Failure("INVALID_IMAGE"));
        }
        // The original container loader limits seed resolution to 0x10000.
        while denominator > 0x10000 {
            numerator /= 2;
            denominator /= 2;
        }
        while denominator > 1 && !(-0x10000..=0x10000).contains(&numerator) {
            numerator /= 2;
            denominator /= 2;
        }
        Ok(Self {
            numerator,
            denominator,
        })
    }
    fn arithmetic(mut numerator: i128, mut denominator: i128) -> Self {
        // Each operation returns the original signed 32-bit representation.
        // Wide native intermediates avoid overflow without changing reduction.
        while !(i128::from(i32::MIN)..=i128::from(i32::MAX)).contains(&numerator)
            || !(i128::from(i32::MIN)..=i128::from(i32::MAX)).contains(&denominator)
        {
            numerator = (numerator + if numerator >= 0 { 1 } else { -1 }) / 2;
            denominator = (denominator + if denominator >= 0 { 1 } else { -1 }) / 2;
        }
        Self {
            numerator: numerator as i64,
            denominator: denominator as i64,
        }
    }
    fn combine(self, other: Self, subtract: bool) -> Self {
        let sign = if subtract { -1 } else { 1 };
        let n = i128::from(self.numerator);
        let d = i128::from(self.denominator);
        let on = i128::from(other.numerator);
        let od = i128::from(other.denominator);
        if d == od {
            Self::arithmetic(n + sign * on, d)
        } else {
            Self::arithmetic(n * od + sign * on * d, d * od)
        }
    }
    fn integer(self, value: i64) -> Self {
        Self::arithmetic(
            i128::from(self.numerator) + i128::from(value) * i128::from(self.denominator),
            i128::from(self.denominator),
        )
    }
    fn half(self) -> Self {
        Self::arithmetic(i128::from(self.numerator), i128::from(self.denominator) * 2)
    }
    fn truncated(self) -> i64 {
        self.numerator / self.denominator
    }
    fn rounded(self) -> i64 {
        (self.numerator + self.denominator / 2) / self.denominator
    }
}

pub(crate) struct CleanAperture {
    width: Fraction,
    height: Fraction,
    horizontal: Fraction,
    vertical: Fraction,
}
impl CleanAperture {
    pub(crate) fn parse(data: &[u8]) -> Result<Self> {
        if data.len() != 32 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let mut values = [0i64; 8];
        for (index, bytes) in data.chunks_exact(4).enumerate() {
            let raw = u32::from_be_bytes(bytes.try_into().unwrap());
            values[index] = if matches!(index, 4 | 6) {
                i64::from(raw as i32)
            } else {
                if raw > i32::MAX as u32 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                i64::from(raw)
            };
        }
        Ok(Self {
            width: Fraction::seed(values[0], values[1])?,
            height: Fraction::seed(values[2], values[3])?,
            horizontal: Fraction::seed(values[4], values[5])?,
            vertical: Fraction::seed(values[6], values[7])?,
        })
    }
    pub(crate) fn bounds(self, width: u32, height: u32) -> Result<(u32, u32, u32, u32)> {
        codec::dimensions(width, height)?;
        let left = self
            .horizontal
            .combine(Fraction::seed(i64::from(width) - 1, 2)?, false)
            .combine(self.width.integer(-1).half(), true)
            .truncated();
        let top = self
            .vertical
            .combine(Fraction::seed(i64::from(height) - 1, 2)?, false)
            .combine(self.height.integer(-1).half(), true)
            .rounded();
        // Endpoints use the original rounded origins, before edge clipping.
        let mut right = self.width.integer(-1).integer(left).rounded();
        let mut bottom = self.height.integer(-1).integer(top).rounded();
        let (left, top) = (left.max(0), top.max(0));
        // The original unsigned endpoint comparison also clips negative ends.
        if right < 0 || right >= i64::from(width) {
            right = i64::from(width) - 1;
        }
        if bottom < 0 || bottom >= i64::from(height) {
            bottom = i64::from(height) - 1;
        }
        if left > right || top > bottom {
            return Err(Failure("INVALID_IMAGE"));
        }
        Ok((
            left as u32,
            top as u32,
            (right - left + 1) as u32,
            (bottom - top + 1) as u32,
        ))
    }
}
