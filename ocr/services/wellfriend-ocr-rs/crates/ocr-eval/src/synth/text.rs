//! Deterministic filler text per script.

use super::fonts::SynthScript;
use super::rng::Rng;

const LATIN: &[&str] = &[
    "the",
    "of",
    "and",
    "to",
    "in",
    "is",
    "for",
    "that",
    "with",
    "on",
    "as",
    "are",
    "this",
    "be",
    "by",
    "from",
    "at",
    "or",
    "an",
    "will",
    "account",
    "address",
    "agreement",
    "amount",
    "annual",
    "applicant",
    "approved",
    "balance",
    "between",
    "billing",
    "business",
    "company",
    "contract",
    "customer",
    "date",
    "delivery",
    "department",
    "description",
    "document",
    "employee",
    "equipment",
    "estimate",
    "following",
    "general",
    "government",
    "health",
    "however",
    "important",
    "information",
    "insurance",
    "invoice",
    "issued",
    "language",
    "maximum",
    "meeting",
    "minimum",
    "monthly",
    "national",
    "number",
    "office",
    "order",
    "payment",
    "period",
    "please",
    "policy",
    "position",
    "possible",
    "previous",
    "price",
    "process",
    "product",
    "project",
    "property",
    "provided",
    "quantity",
    "quarter",
    "received",
    "reference",
    "registration",
    "report",
    "required",
    "requested",
    "review",
    "schedule",
    "section",
    "service",
    "shipping",
    "signature",
    "statement",
    "subject",
    "subtotal",
    "summary",
    "supplier",
    "system",
    "terms",
    "together",
    "transfer",
    "under",
    "value",
    "within",
    "written",
    "year",
    "Total",
    "Name",
    "Street",
    "City",
    "Phone",
    "Email",
    "Notes",
    "Page",
    "Rate",
    "Tax",
    "Due",
    "Paid",
    "Unit",
    "while",
    "which",
    "would",
    "should",
    "could",
    "their",
    "there",
    "these",
    "those",
    "after",
    "before",
    "during",
    "about",
    "above",
    "below",
    "across",
    "through",
    "against",
    "without",
    "including",
    "regarding",
    "according",
    "available",
    "additional",
    "current",
    "quickly",
    "jumping",
    "happy",
    "lazy",
    "brown",
    "fox",
    "dog",
    "quality",
    "typography",
    "rhythm",
    "playful",
    "keyboard",
    "zigzag",
];

const DEVANAGARI: &[&str] = &[
    "भारत",
    "सरकार",
    "नमस्ते",
    "किताब",
    "पानी",
    "समाचार",
    "विद्यालय",
    "कार्यालय",
    "राज्य",
    "भाषा",
    "हिंदी",
    "संख्या",
    "दिनांक",
    "भुगतान",
    "विवरण",
    "ग्राहक",
    "सेवा",
    "पता",
    "नाम",
    "शहर",
    "राशि",
    "कुल",
    "प्रमाण",
    "पत्र",
    "आवेदन",
    "स्वीकृत",
    "अनुबंध",
    "वर्ष",
    "महीना",
    "और",
    "के",
    "में",
    "है",
    "से",
    "को",
    "का",
    "की",
    "पर",
    "यह",
    "वह",
];

const ARABIC: &[&str] = &[
    "السلام",
    "عليكم",
    "كتاب",
    "مدرسة",
    "الحكومة",
    "اللغة",
    "العربية",
    "رقم",
    "تاريخ",
    "المبلغ",
    "الإجمالي",
    "العميل",
    "الخدمة",
    "العنوان",
    "الاسم",
    "المدينة",
    "الفاتورة",
    "الدفع",
    "العقد",
    "السنة",
    "الشهر",
    "التقرير",
    "المشروع",
    "الشركة",
    "القسم",
    "في",
    "من",
    "إلى",
    "على",
    "هذا",
    "مع",
    "عن",
    "كان",
    "التي",
    "الذي",
];

const RUSSIAN: &[&str] = &[
    "счёт",
    "оплата",
    "договор",
    "сумма",
    "дата",
    "номер",
    "адрес",
    "город",
    "телефон",
    "клиент",
    "услуга",
    "поставка",
    "отчёт",
    "квартал",
    "регион",
    "продажи",
    "заказ",
    "компания",
    "сотрудник",
    "отдел",
    "директор",
    "подпись",
    "печать",
    "итого",
    "налог",
    "цена",
    "количество",
    "товар",
    "банк",
    "перевод",
    "получатель",
    "отправитель",
    "документ",
    "заявление",
    "справка",
    "решение",
    "проект",
    "график",
    "срок",
    "период",
    "условия",
    "ответственность",
    "стороны",
    "обязательства",
    "внимание",
    "пожалуйста",
    "также",
    "который",
    "которые",
    "будет",
    "может",
    "должен",
    "через",
    "после",
    "перед",
    "между",
    "согласно",
    "в",
    "на",
    "и",
    "с",
    "по",
    "для",
    "от",
    "до",
    "за",
    "не",
    "что",
    "это",
    "как",
    "все",
    "год",
    "месяц",
    "день",
    "рублей",
    "январь",
    "февраль",
    "ящик",
    "щётка",
    "жёлтый",
    "цифры",
    "физический",
    "юридический",
    "лицо",
    "счета",
    "оплаты",
    "акт",
    "услуг",
    "выполнены",
    "полностью",
    "претензий",
    "имеет",
];

const UKRAINIAN: &[&str] = &[
    "рахунок",
    "оплата",
    "договір",
    "сума",
    "дата",
    "номер",
    "адреса",
    "місто",
    "телефон",
    "клієнт",
    "послуга",
    "постачання",
    "звіт",
    "квартал",
    "область",
    "продаж",
    "замовлення",
    "компанія",
    "працівник",
    "відділ",
    "підпис",
    "разом",
    "податок",
    "ціна",
    "кількість",
    "товар",
    "банк",
    "переказ",
    "отримувач",
    "документ",
    "заява",
    "довідка",
    "рішення",
    "проєкт",
    "термін",
    "період",
    "умови",
    "сторони",
    "також",
    "який",
    "які",
    "буде",
    "може",
    "повинен",
    "через",
    "після",
    "перед",
    "між",
    "відповідно",
    "в",
    "на",
    "і",
    "з",
    "по",
    "для",
    "від",
    "до",
    "за",
    "не",
    "що",
    "це",
    "як",
    "усі",
    "рік",
    "місяць",
    "день",
    "гривень",
    "їх",
    "її",
    "ґанок",
    "є",
    "єдиний",
    "їжа",
];

const SERBIAN: &[&str] = &[
    "рачун",
    "плаћање",
    "уговор",
    "износ",
    "датум",
    "број",
    "адреса",
    "град",
    "телефон",
    "клијент",
    "услуга",
    "испорука",
    "извештај",
    "квартал",
    "регион",
    "продаја",
    "наруџбина",
    "компанија",
    "запослени",
    "одељење",
    "директор",
    "потпис",
    "укупно",
    "порез",
    "цена",
    "количина",
    "роба",
    "банка",
    "пренос",
    "прималац",
    "документ",
    "захтев",
    "решење",
    "пројекат",
    "рок",
    "период",
    "услови",
    "стране",
    "такође",
    "који",
    "која",
    "биће",
    "може",
    "мора",
    "после",
    "пре",
    "између",
    "према",
    "у",
    "на",
    "и",
    "са",
    "по",
    "за",
    "од",
    "до",
    "не",
    "што",
    "ово",
    "као",
    "сви",
    "година",
    "месец",
    "дан",
    "динара",
    "љубав",
    "њега",
    "ђак",
    "џеп",
    "ћерка",
    "јун",
    "јул",
];

/// Latin words that Cyrillic business text carries as they are.
const LATIN_IN_CYRILLIC: &[&str] = &[
    "PDF",
    "email",
    "IBAN",
    "SWIFT",
    "Visa",
    "USD",
    "EUR",
    "online",
    "ID",
    "Mastercard",
];

fn vocab(script: SynthScript) -> &'static [&'static str] {
    match script {
        SynthScript::Latin => LATIN,
        SynthScript::Devanagari => DEVANAGARI,
        SynthScript::Arabic => ARABIC,
        SynthScript::Russian => RUSSIAN,
        SynthScript::Ukrainian => UKRAINIAN,
        SynthScript::Serbian => SERBIAN,
    }
}

fn number(rng: &mut Rng) -> String {
    match rng.below(5) {
        0 => format!("{}", 1 + rng.below(9999)),
        1 => format!(
            "{},{:03}.{:02}",
            1 + rng.below(99),
            rng.below(1000),
            rng.below(100)
        ),
        2 => format!(
            "{:02}/{:02}/20{:02}",
            1 + rng.below(28),
            1 + rng.below(12),
            10 + rng.below(20)
        ),
        3 => format!("${}.{:02}", 1 + rng.below(999), rng.below(100)),
        _ => format!("{}%", 1 + rng.below(99)),
    }
}

/// A word: vocabulary, sometimes a number (Latin, Ukrainian, Serbian), and
/// in Ukrainian and Serbian sometimes a Latin word (mixed-script text).
/// Russian pages are pure Cyrillic prose: their lowercase letters drop
/// below the baseline more than they rise, with no digits or Latin words
/// to offset it, which is the hardest page for the up/down cues.
pub fn word(rng: &mut Rng, script: SynthScript) -> String {
    let mixed = script.is_cased() && script != SynthScript::Russian;
    if mixed && rng.chance(0.08) {
        number(rng)
    } else if mixed && script.is_cyrillic() && rng.chance(0.06) {
        rng.pick(LATIN_IN_CYRILLIC).to_string()
    } else {
        rng.pick(vocab(script)).to_string()
    }
}

/// A sentence of `min..max` words with sentence punctuation attached.
pub fn sentence(rng: &mut Rng, script: SynthScript, min: usize, max: usize) -> Vec<String> {
    let n = min + rng.below(max - min + 1);
    let mut words: Vec<String> = (0..n).map(|_| word(rng, script)).collect();
    if script.is_cased() {
        if let Some(first) = words.first_mut() {
            let mut c = first.chars();
            if let Some(f) = c.next() {
                *first = f.to_uppercase().collect::<String>() + c.as_str();
            }
        }
        for w in words.iter_mut().take(n.saturating_sub(1)) {
            if rng.chance(0.08) {
                w.push(',');
            }
        }
    }
    if let Some(last) = words.last_mut() {
        last.push_str(match script {
            SynthScript::Latin => ".",
            SynthScript::Devanagari => "।",
            _ => ".",
        });
    }
    words
}

/// A paragraph of `sentences` sentences.
pub fn paragraph(rng: &mut Rng, script: SynthScript, sentences: usize) -> Vec<String> {
    (0..sentences)
        .flat_map(|_| sentence(rng, script, 6, 14))
        .collect()
}

/// A short note: `sentences` sentences of 3 to 9 words.
pub fn note(rng: &mut Rng, script: SynthScript, sentences: usize) -> Vec<String> {
    (0..sentences)
        .flat_map(|_| sentence(rng, script, 3, 9))
        .collect()
}

/// A vocabulary word with no number, no Latin word and no punctuation
/// (lists, tables and forms written only in the page's script).
pub fn bare_word(rng: &mut Rng, script: SynthScript) -> String {
    rng.pick(vocab(script)).to_string()
}

/// A vocabulary word with a capital first letter (a heading or a label).
pub fn bare_label(rng: &mut Rng, script: SynthScript) -> String {
    capitalized(&bare_word(rng, script))
}

/// A punctuation-free cell: a whole number (a third of the time) or one
/// or two vocabulary words.
pub fn bare_cell(rng: &mut Rng, script: SynthScript) -> String {
    if rng.chance(0.33) {
        format!("{}", 1 + rng.below(9999))
    } else {
        let n = 1 + rng.below(2);
        (0..n)
            .map(|_| bare_word(rng, script))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn capitalized(w: &str) -> String {
    let mut c = w.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Short title-like words.
pub fn title(rng: &mut Rng, script: SynthScript) -> Vec<String> {
    let n = 2 + rng.below(3);
    (0..n)
        .map(|_| {
            let w = rng.pick(vocab(script)).to_string();
            if script.is_cased() {
                let mut c = w.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or(w)
            } else {
                w
            }
        })
        .collect()
}

pub const TABLE_HEADERS: &[&str] = &[
    "Item",
    "Description",
    "Qty",
    "Unit",
    "Price",
    "Total",
    "Date",
    "Code",
    "Status",
    "Account",
];
pub const FORM_LABELS: &[&str] = &[
    "Name:",
    "Address:",
    "City:",
    "Phone:",
    "Email:",
    "Account:",
    "Reference:",
    "Date:",
    "Signature:",
    "Company:",
];
pub const OPTIONS: &[&str] = &[
    "Yes", "No", "Cash", "Card", "Transfer", "Monthly", "Annual", "Other", "Urgent", "Standard",
];

/// A table cell value for a column.
pub fn cell(rng: &mut Rng, header: &str) -> String {
    match header {
        "Qty" => format!("{}", 1 + rng.below(250)),
        "Unit" | "Price" | "Total" => format!("{}.{:02}", 1 + rng.below(9999), rng.below(100)),
        "Date" => format!("{:02}/{:02}/2026", 1 + rng.below(28), 1 + rng.below(12)),
        "Code" | "Account" => format!(
            "{}-{:04}",
            ["AX", "BQ", "KT", "ZR", "MN"][rng.below(5)],
            rng.below(10000)
        ),
        "Status" => ["Open", "Paid", "Due", "Closed"][rng.below(4)].to_string(),
        _ => {
            let n = 1 + rng.below(2);
            (0..n)
                .map(|_| rng.pick(LATIN).to_string())
                .collect::<Vec<_>>()
                .join(" ")
        }
    }
}
