//! Non-Gregorian dates to ISO (architecture §8.5 "Calendars"): Extract
//! converts Thai Buddhist and Japanese era dates exactly, Solar Hijri
//! (Persian) and Hebrew dates by their arithmetic rules, and Hijri dates
//! through the Umm al-Qura table. The caller keeps the printed text in the
//! field's `source` and multiplies its confidence by 0.9.
//!
//! A text converts only when it names its calendar beyond doubt and holds
//! exactly one date: an era name (`令和6年3月14日`, `R6.3.14`), a month name
//! (`14 มีนาคม 2567`, `۱۵ فروردین ۱۴۰۳`, `1 رمضان 1445`, `כ״ג באדר ב׳
//! תשפ״ד`, `23 Adar II 5784`), or a calendar mark next to a numeric date
//! (`14/03/2567 พ.ศ.`, `1403/01/15 ه‍.ش`, `01/09/1445 هـ`). Anything else
//! (a Gregorian date, two candidate years, a day past the month's end, a
//! plain `Adar` in a leap year) gives `None`, and the value stays as read.
//!
//! Digits in any script (Arabic-Indic, Persian, Thai, full-width) count;
//! Japanese kanji numerals and Hebrew letter numerals are read too.

use super::decimal::digit_value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Calendar {
    ThaiBuddhist,
    JapaneseEra,
    SolarHijri,
    Hebrew,
    Hijri,
}

impl Calendar {
    pub fn as_str(self) -> &'static str {
        match self {
            Calendar::ThaiBuddhist => "thai_buddhist",
            Calendar::JapaneseEra => "japanese_era",
            Calendar::SolarHijri => "solar_hijri",
            Calendar::Hebrew => "hebrew",
            Calendar::Hijri => "hijri",
        }
    }
}

/// A converted date: the Gregorian day and the calendar it was written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Converted {
    pub calendar: Calendar,
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Converted {
    pub fn iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// Converts a non-Gregorian date written in `text` to the Gregorian day.
pub fn to_iso(text: &str) -> Option<Converted> {
    let persian_digits = text.chars().any(|c| ('\u{06F0}'..='\u{06F9}').contains(&c));
    let text = normalize(text);
    if text.trim().is_empty() || text.chars().count() > 120 {
        return None;
    }
    japanese(&text)
        .or_else(|| hebrew(&text))
        .or_else(|| solar_hijri(&text, persian_digits))
        .or_else(|| hijri(&text))
        .or_else(|| thai(&text))
}

// ---------------------------------------------------------------------------
// Days

/// Days since 1970-01-01 of a proleptic Gregorian date.
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The proleptic Gregorian date of a day count since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as i32, m, d)
}

fn gregorian_days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

fn converted(calendar: Calendar, days: i64) -> Converted {
    let (year, month, day) = civil_from_days(days);
    Converted {
        calendar,
        year,
        month,
        day,
    }
}

// ---------------------------------------------------------------------------
// Text

/// ASCII digits for digits in any script, full-width ASCII folded, odd
/// spaces made plain and joiners dropped.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let c = match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' | '\u{00A0}' | '\u{202F}' => ' ',
            // Joiners and direction marks carry no date.
            '\u{200C}' | '\u{200D}' | '\u{200E}' | '\u{200F}' => continue,
            _ => c,
        };
        match digit_value(c) {
            Some(d) if !c.is_ascii_digit() => out.push(char::from(b'0' + d as u8)),
            _ => out.push(c),
        }
    }
    out
}

/// The runs of ASCII digits in `text`.
fn numbers(text: &str) -> Vec<(u32, usize)> {
    let mut out = Vec::new();
    let mut run = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            run.push(c);
        } else if !run.is_empty() {
            if run.len() <= 6
                && let Ok(n) = run.parse()
            {
                out.push((n, run.len()));
            }
            run.clear();
        }
    }
    out
}

/// Day, month and year from three numbers written Y-M-D or D-M-Y (the
/// year has three or more digits).
fn numeric_ymd(nums: &[(u32, usize)]) -> Option<(i32, u32, u32)> {
    match nums {
        [(y, yl), (m, _), (d, dl)] if *yl >= 3 && *dl <= 2 => Some((*y as i32, *m, *d)),
        [(d, dl), (m, _), (y, yl)] if *yl >= 3 && *dl <= 2 => Some((*y as i32, *m, *d)),
        _ => None,
    }
}

/// With the month named: the one day (1–2 digits) and the one year (3+
/// digits) among the numbers.
fn day_and_year(nums: &[(u32, usize)]) -> Option<(u32, i32)> {
    if nums.len() != 2 {
        return None;
    }
    let day = nums.iter().find(|(_, l)| *l <= 2)?.0;
    let year = nums.iter().find(|(_, l)| *l >= 3)?.0 as i32;
    Some((day, year))
}

/// Finds the longest of `names` in `text` (case-insensitive, on word
/// boundaries except in Thai); returns its value and `text` without it.
fn find_name<T: Copy>(text: &str, names: &[(&str, T)]) -> Option<(T, String)> {
    let lower = text.to_lowercase();
    let mut best: Option<(usize, usize, T)> = None;
    for &(name, value) in names {
        let needle = name.to_lowercase();
        let mut from = 0;
        while let Some(pos) = lower[from..].find(&needle) {
            let start = from + pos;
            let end = start + needle.len();
            let before = lower[..start].chars().next_back();
            let after = lower[end..].chars().next();
            // Thai writes no spaces between words; every other script here does.
            let thai = needle
                .chars()
                .any(|c| ('\u{0E00}'..='\u{0E7F}').contains(&c));
            let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
            if (thai || (boundary(before) && boundary(after)))
                && best.is_none_or(|(_, len, _)| needle.len() > len)
            {
                best = Some((start, needle.len(), value));
            }
            from = end;
        }
    }
    let (start, len, value) = best?;
    // `lower` and `text` have the same byte offsets for the scripts named here.
    if lower.len() != text.len() {
        return None;
    }
    let mut rest = String::with_capacity(text.len());
    rest.push_str(&text[..start]);
    rest.push(' ');
    rest.push_str(&text[start + len..]);
    Some((value, rest))
}

fn has_any(text: &str, marks: &[&str]) -> bool {
    marks.iter().any(|m| text.contains(m))
}

fn has_latin_word(text: &str, words: &[&str]) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .any(|w| words.contains(&w.trim_end_matches('.')))
}

// ---------------------------------------------------------------------------
// Thai Buddhist era (exact)

const THAI_MONTHS: [(&str, u32); 24] = [
    ("มกราคม", 1),
    ("กุมภาพันธ์", 2),
    ("มีนาคม", 3),
    ("เมษายน", 4),
    ("พฤษภาคม", 5),
    ("มิถุนายน", 6),
    ("กรกฎาคม", 7),
    ("สิงหาคม", 8),
    ("กันยายน", 9),
    ("ตุลาคม", 10),
    ("พฤศจิกายน", 11),
    ("ธันวาคม", 12),
    ("ม.ค.", 1),
    ("ก.พ.", 2),
    ("มี.ค.", 3),
    ("เม.ย.", 4),
    ("พ.ค.", 5),
    ("มิ.ย.", 6),
    ("ก.ค.", 7),
    ("ส.ค.", 8),
    ("ก.ย.", 9),
    ("ต.ค.", 10),
    ("พ.ย.", 11),
    ("ธ.ค.", 12),
];

/// A Buddhist-era year: 543 years ahead of the Gregorian one. Before 1941
/// the Thai year began on 1 April, so January–March of B.E. 2483 and
/// earlier fall 542 years back.
fn thai(text: &str) -> Option<Converted> {
    let cleaned = text.replace("พ.ศ.", " ").replace("พ.ศ", " ");
    let (y, m, d) = match find_name(&cleaned, &THAI_MONTHS) {
        Some((m, rest)) => {
            let (d, y) = day_and_year(&numbers(&rest))?;
            (y, m, d)
        }
        // A numeric date is Buddhist era by its year alone (2400–2700).
        None => numeric_ymd(&numbers(&cleaned))?,
    };
    if !(2400..=2700).contains(&y) {
        return None;
    }
    let gy = if y <= 2483 && m <= 3 {
        y - 542
    } else {
        y - 543
    };
    (1..=gregorian_days_in_month(gy, m))
        .contains(&d)
        .then(|| converted(Calendar::ThaiBuddhist, days_from_civil(gy, m, d)))
}

// ---------------------------------------------------------------------------
// Japanese era (exact)

/// (names, first day of the era): the first year of each era is its
/// Gregorian start year. Meiji counts from the Gregorian reform (Meiji 6).
/// An era's names and its first day.
type Era = (&'static [&'static str], (i32, u32, u32));

const ERAS: [Era; 5] = [
    (&["令和", "\u{32FF}", "reiwa", "R"], (2019, 5, 1)),
    (&["平成", "\u{337B}", "heisei", "H"], (1989, 1, 8)),
    (&["昭和", "\u{337C}", "showa", "shōwa", "S"], (1926, 12, 25)),
    (
        &["大正", "\u{337D}", "taisho", "taishō", "T"],
        (1912, 7, 30),
    ),
    (&["明治", "\u{337E}", "meiji", "M"], (1868, 1, 1)),
];

/// A kanji number up to 99 (`十四`, `二十`, `三十一`, `〇`), or `元` (1).
fn kanji_number(s: &str) -> Option<u32> {
    if s == "元" {
        return Some(1);
    }
    let digit = |c: char| "〇一二三四五六七八九".chars().position(|k| k == c);
    let chars: Vec<char> = s.chars().collect();
    match chars.iter().position(|&c| c == '十') {
        Some(at) => {
            let tens = match &chars[..at] {
                [] => 1,
                [c] => digit(*c)? as u32,
                _ => return None,
            };
            let ones = match &chars[at + 1..] {
                [] => 0,
                [c] => digit(*c)? as u32,
                _ => return None,
            };
            Some(tens * 10 + ones)
        }
        None if !chars.is_empty() && chars.len() <= 2 => chars
            .iter()
            .try_fold(0u32, |acc, &c| Some(acc * 10 + digit(c)? as u32)),
        None => None,
    }
}

/// `令和6年3月14日`, `令和元年5月1日`, `平成三十一年四月三十日`, `R6.3.14`,
/// `H31/4/30`, `Reiwa 6.3.14`.
fn japanese(text: &str) -> Option<Converted> {
    let t = text.trim();
    let lower = t.to_lowercase();
    if lower.len() != t.len() {
        return None;
    }
    for (i, (names, start)) in ERAS.iter().enumerate() {
        for name in names.iter() {
            let letter = name.len() == 1 && name.is_ascii();
            let found = if letter {
                t.find(name)
            } else {
                lower.find(name)
            };
            let Some(at) = found else { continue };
            let rest = &t[at + name.len()..];
            let before = t[..at].chars().next_back();
            if before.is_some_and(char::is_alphanumeric)
                // A single letter only directly before the year digits.
                || (letter && !rest.starts_with(|c: char| c.is_ascii_digit()))
            {
                continue;
            }
            let rest = rest.trim();
            let (y, m, d) = if rest.contains('年') {
                let (y, rest) = rest.split_once('年')?;
                let (m, rest) = rest.split_once('月')?;
                let d = rest.split('日').next()?;
                let n = |s: &str| {
                    let s = s.trim();
                    s.parse::<u32>().ok().or_else(|| kanji_number(s))
                };
                (n(y)?, n(m)?, n(d)?)
            } else {
                let nums: Vec<u32> = numbers(rest).into_iter().map(|n| n.0).collect();
                match nums.as_slice() {
                    [y, m, d] => (*y, *m, *d),
                    _ => return None,
                }
            };
            if y == 0 {
                return None;
            }
            let gy = start.0 + y as i32 - 1;
            if !(1..=12).contains(&m) || !(1..=gregorian_days_in_month(gy, m)).contains(&d) {
                return None;
            }
            let day = days_from_civil(gy, m, d);
            let begins = if i == 4 {
                days_from_civil(1873, 1, 1)
            } else {
                days_from_civil(start.0, start.1, start.2)
            };
            let ends = (i > 0).then(|| {
                let next = ERAS[i - 1].1;
                days_from_civil(next.0, next.1, next.2)
            });
            if day < begins || ends.is_some_and(|e| day >= e) {
                return None;
            }
            return Some(converted(Calendar::JapaneseEra, day));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Solar Hijri (arithmetic: the 33-year rule between the jalaali breaks)

const PERSIAN_MONTHS: [(&str, u32); 26] = [
    ("فروردین", 1),
    ("اردیبهشت", 2),
    ("خرداد", 3),
    ("تیر", 4),
    ("امرداد", 5),
    ("مرداد", 5),
    ("شهریور", 6),
    ("مهر", 7),
    ("آبان", 8),
    ("آذر", 9),
    ("دی", 10),
    ("بهمن", 11),
    ("اسفند", 12),
    ("farvardin", 1),
    ("ordibehesht", 2),
    ("khordad", 3),
    ("tir", 4),
    ("mordad", 5),
    ("amordad", 5),
    ("shahrivar", 6),
    ("mehr", 7),
    ("aban", 8),
    ("azar", 9),
    ("dey", 10),
    ("bahman", 11),
    ("esfand", 12),
];

/// Solar Hijri marks (`ه.ش`, hejri shamsi) and lunar ones (`ه.ق`, qamari).
const SOLAR_MARKS: &[&str] = &["ه.ش", "هـ.ش", "ه ش", "شمسی"];
const LUNAR_MARKS: &[&str] = &["ه.ق", "هـ.ق", "قمری"];

const JALAALI_BREAKS: [i32; 20] = [
    -61, 9, 38, 199, 426, 686, 756, 818, 1111, 1181, 1210, 1635, 2060, 2097, 2192, 2262, 2324,
    2394, 2456, 3178,
];

/// (leap, Gregorian year of Farvardin 1, its day in March) of a Solar
/// Hijri year (the jalaali algorithm; `leap == 0` marks a leap year).
fn jal_cal(jy: i32) -> Option<(i32, i32, i32)> {
    let last = *JALAALI_BREAKS.last()?;
    if jy < JALAALI_BREAKS[0] || jy >= last {
        return None;
    }
    let gy = jy + 621;
    let mut leap_j = -14;
    let mut jp = JALAALI_BREAKS[0];
    let mut jump = 0;
    for &jm in &JALAALI_BREAKS[1..] {
        jump = jm - jp;
        if jy < jm {
            break;
        }
        leap_j += jump / 33 * 8 + (jump % 33) / 4;
        jp = jm;
    }
    let mut n = jy - jp;
    leap_j += n / 33 * 8 + (n % 33 + 3) / 4;
    if jump % 33 == 4 && jump - n == 4 {
        leap_j += 1;
    }
    let leap_g = gy / 4 - (gy / 100 + 1) * 3 / 4 - 150;
    let march = 20 + leap_j - leap_g;
    if jump - n < 6 {
        n = n - jump + (jump + 4) / 33 * 33;
    }
    let mut leap = ((n + 1) % 33 - 1) % 4;
    if leap == -1 {
        leap = 4;
    }
    Some((leap, gy, march))
}

fn solar_days(jy: i32, jm: u32, jd: u32) -> Option<i64> {
    let (leap, gy, march) = jal_cal(jy)?;
    let length = match jm {
        1..=6 => 31,
        7..=11 => 30,
        12 if leap == 0 => 30,
        12 => 29,
        _ => return None,
    };
    if !(1..=length).contains(&jd) {
        return None;
    }
    let jm = i64::from(jm);
    let offset = (jm - 1) * 31 - jm / 7 * (jm - 7) + i64::from(jd) - 1;
    Some(days_from_civil(gy, 3, march as u32) + offset)
}

/// `۱۵ فروردین ۱۴۰۳`, `1403/01/15 ه‍.ش`, `۱۴۰۳/۰۱/۱۵` (Persian digits).
fn solar_hijri(text: &str, persian_digits: bool) -> Option<Converted> {
    let (y, m, d) = match find_name(text, &PERSIAN_MONTHS) {
        Some((m, rest)) => {
            let (d, y) = day_and_year(&numbers(&rest))?;
            (y, m, d)
        }
        None => {
            let marked = has_any(text, SOLAR_MARKS) || has_latin_word(text, &["SH", "AP", "S.H"]);
            if !(marked || persian_digits) || has_any(text, LUNAR_MARKS) {
                return None;
            }
            numeric_ymd(&numbers(text))?
        }
    };
    if !(1200..=1600).contains(&y) {
        return None;
    }
    Some(converted(Calendar::SolarHijri, solar_days(y, m, d)?))
}

// ---------------------------------------------------------------------------
// Hebrew (arithmetic: Calendrical Calculations, Dershowitz and Reingold)

/// R.D. of 1 Tishrei A.M. 1 (7 October 3761 BCE, Julian).
const HEBREW_EPOCH: i64 = -1_373_427;
/// Days from R.D. 1 (1 January 1, Gregorian) to 1970-01-01, minus one.
const RD_TO_UNIX: i64 = 719_163;

fn hebrew_leap(y: i64) -> bool {
    (7 * y + 1).rem_euclid(19) < 7
}

fn hebrew_elapsed(y: i64) -> i64 {
    let months = (235 * y - 234).div_euclid(19);
    let parts = 12_084 + 13_753 * months;
    let days = 29 * months + parts.div_euclid(25_920);
    if (3 * (days + 1)).rem_euclid(7) < 3 {
        days + 1
    } else {
        days
    }
}

fn hebrew_new_year(y: i64) -> i64 {
    let (ny0, ny1, ny2) = (
        hebrew_elapsed(y - 1),
        hebrew_elapsed(y),
        hebrew_elapsed(y + 1),
    );
    let correction = if ny2 - ny1 == 356 {
        2
    } else if ny1 - ny0 == 382 {
        1
    } else {
        0
    };
    HEBREW_EPOCH + ny1 + correction
}

/// Days in month `m` (Nisan = 1 … Adar = 12, Adar II = 13) of year `y`.
fn hebrew_month_days(m: u32, y: i64) -> u32 {
    let year_days = hebrew_new_year(y + 1) - hebrew_new_year(y);
    match m {
        2 | 4 | 6 | 10 | 13 => 29,
        12 if !hebrew_leap(y) => 29,
        8 if !matches!(year_days, 355 | 385) => 29,
        9 if matches!(year_days, 353 | 383) => 29,
        _ => 30,
    }
}

fn hebrew_days(y: i64, m: u32, d: u32) -> Option<i64> {
    let last_month = if hebrew_leap(y) { 13 } else { 12 };
    if !(1..=last_month).contains(&m) || !(1..=hebrew_month_days(m, y)).contains(&d) {
        return None;
    }
    let months_before: i64 = if m < 7 {
        (7..=last_month)
            .chain(1..m)
            .map(|k| i64::from(hebrew_month_days(k, y)))
            .sum()
    } else {
        (7..m).map(|k| i64::from(hebrew_month_days(k, y))).sum()
    };
    let rd = hebrew_new_year(y) + months_before + i64::from(d) - 1;
    Some(rd - RD_TO_UNIX)
}

/// Month names; `0` marks a plain Adar, which in a leap year is ambiguous.
const HEBREW_MONTHS: [(&str, u32); 46] = [
    ("ניסן", 1),
    ("אייר", 2),
    ("איר", 2),
    ("סיוון", 3),
    ("סיון", 3),
    ("תמוז", 4),
    ("מנחם אב", 5),
    ("אב", 5),
    ("אלול", 6),
    ("תשרי", 7),
    ("מרחשוון", 8),
    ("מרחשון", 8),
    ("חשוון", 8),
    ("חשון", 8),
    ("כסליו", 9),
    ("כסלו", 9),
    ("טבת", 10),
    ("שבט", 11),
    ("אדר א'", 12),
    ("אדר א׳", 12),
    ("אדר ראשון", 12),
    ("אדר ב'", 13),
    ("אדר ב׳", 13),
    ("אדר שני", 13),
    ("אדר", 0),
    ("nisan", 1),
    ("iyar", 2),
    ("iyyar", 2),
    ("sivan", 3),
    ("tammuz", 4),
    ("tamuz", 4),
    ("av", 5),
    ("elul", 6),
    ("tishrei", 7),
    ("tishri", 7),
    ("cheshvan", 8),
    ("heshvan", 8),
    ("marcheshvan", 8),
    ("kislev", 9),
    ("tevet", 10),
    ("shevat", 11),
    ("shvat", 11),
    ("adar i", 12),
    ("adar ii", 13),
    ("adar", 0),
    ("adar 1", 12),
];

/// A Hebrew letter numeral (`כ״ג` = 23, `תשפ״ד` = 784, `ה׳תשפ״ד` = 5784).
fn gematria(word: &str) -> Option<u32> {
    let value = |c: char| -> Option<u32> {
        Some(match c {
            'א' => 1,
            'ב' => 2,
            'ג' => 3,
            'ד' => 4,
            'ה' => 5,
            'ו' => 6,
            'ז' => 7,
            'ח' => 8,
            'ט' => 9,
            'י' => 10,
            'כ' | 'ך' => 20,
            'ל' => 30,
            'מ' | 'ם' => 40,
            'נ' | 'ן' => 50,
            'ס' => 60,
            'ע' => 70,
            'פ' | 'ף' => 80,
            'צ' | 'ץ' => 90,
            'ק' => 100,
            'ר' => 200,
            'ש' => 300,
            'ת' => 400,
            _ => return None,
        })
    };
    let marks = ['\'', '"', '\u{05F3}', '\u{05F4}', '\u{2019}', '\u{201D}'];
    let chars: Vec<char> = word.chars().collect();
    let mut total = 0;
    let mut letters = 0;
    for (i, &c) in chars.iter().enumerate() {
        if marks.contains(&c) {
            continue;
        }
        let v = value(c)?;
        // A letter and a geresh before more letters counts thousands.
        let thousands = i == 0
            && chars
                .get(1)
                .is_some_and(|n| ['\'', '\u{05F3}', '\u{2019}'].contains(n))
            && chars.len() > 2;
        total += if thousands { v * 1000 } else { v };
        letters += 1;
    }
    (letters > 0).then_some(total)
}

/// `כ״ג באדר ב׳ תשפ״ד`, `15 בניסן 5784`, `23 Adar II 5784`.
fn hebrew(text: &str) -> Option<Converted> {
    let hebrew_script = text.chars().any(|c| ('\u{05D0}'..='\u{05EA}').contains(&c));
    // `ב` ("in") before a month name: `באדר`, `בניסן`.
    let spaced: String = if hebrew_script {
        text.split(' ')
            .map(|w| match w.strip_prefix('ב') {
                Some(rest)
                    if HEBREW_MONTHS
                        .iter()
                        .any(|(n, _)| n.split(' ').next() == Some(rest)) =>
                {
                    rest.to_owned()
                }
                _ => w.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        text.to_owned()
    };
    let (month, rest) = find_name(&spaced, &HEBREW_MONTHS)?;
    // Numbers: digits, or letter numerals in Hebrew script.
    let mut nums: Vec<u32> = numbers(&rest).into_iter().map(|n| n.0).collect();
    if hebrew_script {
        // A letter numeral carries a geresh or gershayim, or is one letter.
        nums.extend(
            rest.split(|c: char| c.is_whitespace() || c == ',')
                .filter(|w| {
                    w.chars().count() == 1
                        || w.contains(['\'', '"', '\u{05F3}', '\u{05F4}', '\u{2019}', '\u{201D}'])
                })
                .filter_map(gematria),
        );
    }
    let (days, years): (Vec<u32>, Vec<u32>) = nums.into_iter().partition(|&n| n <= 30);
    let ([day], [year]) = (days.as_slice(), years.as_slice()) else {
        return None;
    };
    let year = if *year < 1000 && hebrew_script {
        year + 5000
    } else {
        *year
    };
    if !(5000..=6000).contains(&year) {
        return None;
    }
    let y = i64::from(year);
    let month = match month {
        0 if hebrew_leap(y) => return None,
        0 => 12,
        12 if !hebrew_leap(y) => 12,
        13 if !hebrew_leap(y) => return None,
        m => m,
    };
    Some(converted(Calendar::Hebrew, hebrew_days(y, month, *day)?))
}

// ---------------------------------------------------------------------------
// Hijri (Umm al-Qura table)

/// 1 Muharram 1343 AH.
const UMM_AL_QURA_START: (i32, u32, u32) = (1924, 8, 2);
const UMM_AL_QURA_FIRST_YEAR: i32 = 1343;
/// One entry per year from 1343 to 1500 AH: bit `m - 1` is set when month
/// `m` has 30 days (else 29). Generated from the Umm al-Qura calendar of
/// ICU 77 (`Intl.DateTimeFormat` with `ca-islamic-umalqura`).
const UMM_AL_QURA: [u16; 158] = [
    0x6a9, 0x535, 0x25d, 0x4bd, 0x9ba, 0x3b4, 0xb69, 0xb2a, 0xa55, 0x4ad, 0xa5d, 0x2da, 0x6d9,
    0xeaa, 0xe94, 0xd2a, 0xc56, 0x4ae, 0xa6d, 0x56a, 0xd55, 0xd4a, 0xa93, 0x52b, 0xa5b, 0x53a,
    0x6b5, 0xea9, 0xd52, 0xd29, 0xa55, 0x4ad, 0x56d, 0xaea, 0x6e4, 0xed1, 0xda2, 0xaaa, 0x95a,
    0x2da, 0x5b9, 0xbb2, 0x764, 0x6c9, 0x555, 0x2ab, 0x4db, 0xaba, 0x5b4, 0xda9, 0xd52, 0xaa5,
    0x92d, 0x26d, 0x8ed, 0x2da, 0xad5, 0xaa5, 0xa4b, 0x497, 0x937, 0x2b6, 0x975, 0xd69, 0xd52,
    0xc95, 0x92b, 0x25b, 0x4db, 0x9d5, 0x5d2, 0xda5, 0xd4a, 0xa95, 0x54d, 0xaad, 0x3aa, 0xbd2,
    0xbc4, 0xb89, 0xa95, 0x52d, 0x5ad, 0xb6a, 0x6d4, 0xdc9, 0xd92, 0xaa6, 0x956, 0x2ae, 0x56d,
    0x36a, 0xb55, 0xaaa, 0x94d, 0x49d, 0x95d, 0x2ba, 0x5b5, 0x5aa, 0xd55, 0xa9a, 0x92e, 0x26e,
    0x55d, 0xada, 0x6d4, 0x6a5, 0xb27, 0xa4d, 0x4ad, 0x56d, 0xb5a, 0x754, 0xf49, 0xe92, 0xd26,
    0xa56, 0x356, 0x6b5, 0xbaa, 0xb92, 0xb25, 0x68b, 0xa9b, 0x55a, 0xada, 0x5b4, 0xda9, 0xb52,
    0xa9a, 0x536, 0x276, 0x575, 0xaf2, 0x6d4, 0x6a9, 0x555, 0x2ad, 0x4bd, 0x9ba, 0x574, 0xb69,
    0xb52, 0xa95, 0x52d, 0xa5d, 0x4da, 0xad9, 0x6b2, 0xe95, 0xe2a, 0xc96, 0x92e, 0xaad, 0x56a,
    0xd65, 0xd4a,
];

fn hijri_days(y: i32, m: u32, d: u32) -> Option<i64> {
    let index = usize::try_from(y - UMM_AL_QURA_FIRST_YEAR).ok()?;
    let mask = *UMM_AL_QURA.get(index)?;
    if !(1..=12).contains(&m) {
        return None;
    }
    let month_days = |mask: u16, k: u32| 29 + u32::from(mask >> (k - 1) & 1);
    if !(1..=month_days(mask, m)).contains(&d) {
        return None;
    }
    let (sy, sm, sd) = UMM_AL_QURA_START;
    let mut days = days_from_civil(sy, sm, sd);
    for year in &UMM_AL_QURA[..index] {
        days += 348 + i64::from(year.count_ones());
    }
    for k in 1..m {
        days += i64::from(month_days(mask, k));
    }
    Some(days + i64::from(d) - 1)
}

const HIJRI_MONTHS: [(&str, u32); 50] = [
    ("محرم", 1),
    ("صفر", 2),
    ("ربيع الأول", 3),
    ("ربيع الاول", 3),
    ("ربيع أول", 3),
    ("ربيع الآخر", 4),
    ("ربيع الاخر", 4),
    ("ربيع الثاني", 4),
    ("ربيع ثاني", 4),
    ("جمادى الأولى", 5),
    ("جمادى الاولى", 5),
    ("جمادى الأول", 5),
    ("جمادى الآخرة", 6),
    ("جمادى الاخرة", 6),
    ("جمادى الثانية", 6),
    ("جمادى الآخر", 6),
    ("رجب", 7),
    ("شعبان", 8),
    ("رمضان", 9),
    ("شوال", 10),
    ("ذو القعدة", 11),
    ("ذي القعدة", 11),
    ("ذو الحجة", 12),
    ("ذي الحجة", 12),
    ("muharram", 1),
    ("safar", 2),
    ("rabi al-awwal", 3),
    ("rabi' al-awwal", 3),
    ("rabi ul awwal", 3),
    ("rabi i", 3),
    ("rabi al-thani", 4),
    ("rabi al-akhir", 4),
    ("rabi' al-thani", 4),
    ("rabi ul akhir", 4),
    ("rabi ii", 4),
    ("jumada al-ula", 5),
    ("jumada al-awwal", 5),
    ("jumada i", 5),
    ("jumada al-akhirah", 6),
    ("jumada al-thani", 6),
    ("jumada ii", 6),
    ("rajab", 7),
    ("sha'ban", 8),
    ("shaban", 8),
    ("ramadan", 9),
    ("ramadhan", 9),
    ("shawwal", 10),
    ("dhu al-qadah", 11),
    ("dhul qadah", 11),
    ("dhu al-hijjah", 12),
];

/// `1 رمضان 1445`, `01/09/1445 هـ`, `1445-09-01 AH`, `1 Ramadan 1445`.
fn hijri(text: &str) -> Option<Converted> {
    if has_any(text, SOLAR_MARKS) {
        return None;
    }
    let named = find_name(text, &HIJRI_MONTHS)
        .or_else(|| find_name(text, &[("dhul hijjah", 12), ("dhu al-qi'dah", 11)]));
    let (y, m, d) = match named {
        Some((m, rest)) => {
            let rest = rest.replace("هـ", " ");
            let (d, y) = day_and_year(&numbers(&rest))?;
            (y, m, d)
        }
        None => {
            let marked = has_any(text, LUNAR_MARKS)
                || has_any(text, &["هـ", "هجري", "هجرية"])
                || has_latin_word(text, &["AH", "A.H", "H"])
                || text
                    .trim_end()
                    .strip_suffix('ه')
                    .is_some_and(|r| r.trim_end().ends_with(|c: char| c.is_ascii_digit()));
            if !marked {
                return None;
            }
            numeric_ymd(&numbers(text))?
        }
    };
    if !(1300..=1600).contains(&y) {
        return None;
    }
    Some(converted(Calendar::Hijri, hijri_days(y, m, d)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso(text: &str) -> Option<(String, &'static str)> {
        to_iso(text).map(|c| (c.iso(), c.calendar.as_str()))
    }

    fn check(pairs: &[(&str, &str)], calendar: &str) {
        for (text, want) in pairs {
            assert_eq!(
                iso(text),
                Some(((*want).to_owned(), calendar)),
                "{text} should be {want}"
            );
        }
    }

    #[test]
    fn day_counts_round_trip() {
        for (y, m, d) in [
            (1970, 1, 1),
            (2000, 2, 29),
            (1924, 8, 2),
            (2077, 11, 16),
            (1, 1, 1),
        ] {
            assert_eq!(civil_from_days(days_from_civil(y, m, d)), (y, m, d));
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2024, 3, 11), 19_793);
    }

    #[test]
    fn thai_buddhist_years_are_543_ahead() {
        check(
            &[
                ("14 มีนาคม 2567", "2024-03-14"),
                ("๑๔ มีนาคม ๒๕๖๗", "2024-03-14"),
                ("1 ม.ค. 2568", "2025-01-01"),
                ("วันที่ 29 กุมภาพันธ์ พ.ศ. 2567", "2024-02-29"),
                ("14/03/2567", "2024-03-14"),
                ("2567-03-14", "2024-03-14"),
                ("31/12/2566 พ.ศ.", "2023-12-31"),
                // Before 1941 the Thai year began on 1 April.
                ("15 กุมภาพันธ์ 2482", "1940-02-15"),
                ("15 เมษายน 2482", "1939-04-15"),
            ],
            "thai_buddhist",
        );
        for text in [
            "29 กุมภาพันธ์ 2566", // 2023 is not a leap year
            "14/03/2024",      // a Gregorian date
            "2024-03-14",
            "14 มีนาคม 67", // a two-digit year is not converted
        ] {
            assert_eq!(iso(text), None, "{text}");
        }
    }

    #[test]
    fn japanese_eras_count_from_their_first_day() {
        check(
            &[
                ("令和6年3月14日", "2024-03-14"),
                ("令和元年5月1日", "2019-05-01"),
                ("平成31年4月30日", "2019-04-30"),
                ("平成元年1月8日", "1989-01-08"),
                ("昭和64年1月7日", "1989-01-07"),
                ("昭和20年8月15日", "1945-08-15"),
                ("平成三十一年四月三十日", "2019-04-30"),
                ("令和６年３月１４日", "2024-03-14"),
                ("R6.3.14", "2024-03-14"),
                ("H31/4/30", "2019-04-30"),
                ("Reiwa 6.3.14", "2024-03-14"),
                ("\u{32FF}6年3月14日", "2024-03-14"),
                ("大正15年12月24日", "1926-12-24"),
                ("明治45年7月29日", "1912-07-29"),
            ],
            "japanese_era",
        );
        for text in [
            "平成31年5月1日",  // Heisei ended on 30 April 2019
            "令和元年4月30日", // Reiwa began on 1 May 2019
            "令和6年2月30日",
            "2024年3月14日", // Gregorian
            "R6",
        ] {
            assert_eq!(iso(text), None, "{text}");
        }
    }

    #[test]
    fn solar_hijri_follows_the_33_year_rule() {
        check(
            &[
                ("۱ فروردین ۱۴۰۳", "2024-03-20"),
                ("1 Farvardin 1404", "2025-03-21"),
                ("۲۹ اسفند ۱۴۰۲", "2024-03-19"),
                ("30 Esfand 1399", "2021-03-20"),
                ("۲۲ بهمن ۱۳۵۷", "1979-02-11"),
                ("۱۴۰۳/۰۱/۱۵", "2024-04-03"),
                ("1403/07/01 ه.ش", "2024-09-22"),
                ("10 Dey 1402", "2023-12-31"),
            ],
            "solar_hijri",
        );
        for text in [
            "30 Esfand 1402", // 1402 is not a leap year
            "۳۲ فروردین ۱۴۰۳",
            "1403/01/15", // no calendar mark
        ] {
            assert_eq!(iso(text), None, "{text}");
        }
    }

    #[test]
    fn hebrew_dates_follow_the_molad_and_postponements() {
        check(
            &[
                ("1 Tishrei 5785", "2024-10-03"),
                ("א׳ תשרי תשפ״ד", "2023-09-16"),
                ("15 בניסן 5784", "2024-04-23"),
                ("י״ד באדר ב׳ תשפ״ד", "2024-03-24"),
                ("14 Adar II 5784", "2024-03-24"),
                ("כ״ה בכסלו ה׳תשפ״ד", "2023-12-08"),
                ("14 Adar 5785", "2025-03-14"),
                ("29 Cheshvan 5784", "2023-11-13"),
                ("6 Sivan 5784", "2024-06-12"),
            ],
            "hebrew",
        );
        for text in [
            "14 Adar 5784",    // a leap year: Adar I or Adar II?
            "14 Adar II 5785", // no Adar II in a common year
            "30 Tevet 5784",   // Tevet has 29 days
            "15 Nisan 2024",
        ] {
            assert_eq!(iso(text), None, "{text}");
        }
    }

    #[test]
    fn hijri_dates_come_from_the_umm_al_qura_table() {
        check(
            &[
                ("1 رمضان 1445", "2024-03-11"),
                ("١ شوال ١٤٤٥ هـ", "2024-04-10"),
                ("10 ذو الحجة 1445", "2024-06-16"),
                ("1 Muharram 1446", "2024-07-07"),
                ("01/09/1444 هـ", "2023-03-23"),
                ("1445-09-01 AH", "2024-03-11"),
                ("1 محرم 1343", "1924-08-02"),
                ("30 ذو الحجة 1500", "2077-11-16"),
            ],
            "hijri",
        );
        assert_eq!(UMM_AL_QURA.len(), (1500 - 1343 + 1) as usize);
        for text in [
            "1 رمضان 1501",  // past the table
            "30 رمضان 1444", // Ramadan 1444 had 29 days
            "01/09/1445",    // no calendar mark
        ] {
            assert_eq!(iso(text), None, "{text}");
        }
    }

    #[test]
    fn gregorian_and_unclear_text_is_left_alone() {
        for text in [
            "2024-03-14",
            "14/03/2024",
            "March 14, 2024",
            "",
            "Invoice 2567",
            "1445 1446 رمضان 1",
            "Av",
            "Tir",
        ] {
            assert_eq!(iso(text), None, "{text}");
        }
        assert_eq!(kanji_number("三十一"), Some(31));
        assert_eq!(kanji_number("十"), Some(10));
        assert_eq!(kanji_number("二十"), Some(20));
        assert_eq!(gematria("תשפ״ד"), Some(784));
        assert_eq!(gematria("ה׳תשפ״ד"), Some(5784));
        assert_eq!(gematria("כ״ג"), Some(23));
    }
}
