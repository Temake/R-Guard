//! Address normalisation and generation of fictional phone numbers.

/// Real US area codes. Combined with the 555-0100..555-0199 block, which is
/// reserved for fiction in every North American area code, they give numbers
/// that pass format validators (libphonenumber uses +1 201-555-0123 as its own
/// US example) but can never reach a real subscriber.
const US_AREA_CODES: &[u16] = &[
    201, 202, 203, 205, 206, 207, 208, 209, 210, 212, 213, 214, 215, 216, 217, 218, 219, 224,
    225, 228, 229, 231, 234, 239, 240, 248, 251, 252, 253, 254, 256, 260, 262, 267, 269, 270,
    272, 276, 281, 301, 302, 303, 304, 305, 307, 308, 309, 310, 312, 313, 314, 315, 316, 317,
    318, 319, 320, 321, 323, 325, 330, 331, 334, 336, 337, 339, 347, 351, 352, 360, 361, 385,
    386, 401, 402, 404, 405, 406, 407, 408, 409, 410, 412, 413, 414, 415, 417, 419, 423, 424,
    425, 430, 432, 434, 435, 440, 442, 443, 458, 469, 470, 475, 478, 479, 480, 484, 501, 502,
    503, 504, 505, 507, 508, 509, 510, 512, 513, 515, 516, 517, 518, 520, 530, 540, 541, 551,
    559, 561, 562, 563, 567, 570, 571, 573, 574, 575, 580, 585, 586, 601, 602, 603, 605, 606,
    607, 608, 609, 610, 612, 614, 615, 616, 617, 618, 619, 620, 623, 626, 630, 631, 636, 641,
    646, 650, 651, 657, 660, 661, 662, 678, 682, 701, 702, 703, 704, 706, 707, 708, 712, 713,
    714, 715, 716, 717, 718, 719, 720, 724, 727, 731, 732, 734, 737, 740, 747, 754, 757, 760,
    762, 763, 765, 770, 772, 773, 774, 775, 779, 781, 785, 786, 801, 802, 803, 804, 805, 806,
    808, 810, 812, 813, 814, 815, 816, 817, 818, 828, 830, 831, 832, 843, 845, 847, 848, 850,
    856, 857, 858, 859, 860, 862, 863, 864, 865, 870, 878, 901, 903, 904, 906, 907, 908, 909,
    910, 912, 913, 914, 915, 916, 917, 918, 919, 920, 925, 928, 931, 936, 937, 940, 941, 947,
    949, 951, 952, 954, 956, 970, 971, 972, 973, 978, 979, 980, 985, 989,
];

/// How generated phone numbers are built.
#[derive(Debug, Clone)]
pub enum PhoneScheme {
    /// `+1 AAA 555 01XX` across many real area codes (fictional block).
    UsFictional,
    /// `prefix` followed by a zero-padded counter of `width` digits.
    /// The caller is responsible for choosing a range that is not in service.
    Prefix { prefix: String, width: u32 },
}

impl PhoneScheme {
    /// Number of distinct phone numbers this scheme can produce.
    pub fn capacity(&self) -> u64 {
        match self {
            PhoneScheme::UsFictional => US_AREA_CODES.len() as u64 * 100,
            PhoneScheme::Prefix { width, .. } => 10u64.saturating_pow(*width),
        }
    }

    /// The `n`th number of the scheme; `n` must be below [`Self::capacity`].
    pub fn nth(&self, n: u64) -> String {
        match self {
            PhoneScheme::UsFictional => {
                let area = US_AREA_CODES[(n / 100) as usize];
                format!("+1{area}55501{:02}", n % 100)
            }
            PhoneScheme::Prefix { prefix, width } => {
                format!("{prefix}{n:0w$}", w = *width as usize)
            }
        }
    }
}

/// Canonical form used as an inbox key: emails are lower-cased, phone numbers
/// become `+` followed by digits only, so `+1 (201) 555-0100`, `12015550100`
/// and `whatsapp:+12015550100` all land in the same inbox.
pub fn normalize_address(raw: &str) -> String {
    let s = raw.trim().trim_matches(|c| c == '<' || c == '>').trim();
    if s.contains('@') {
        return s.to_ascii_lowercase();
    }
    let s = s
        .split_once(':')
        .map_or(s, |(scheme, rest)| if scheme.chars().all(|c| c.is_ascii_alphabetic()) { rest } else { s });
    let mut digits: String = s.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return s.to_ascii_lowercase();
    }
    if !s.trim_start().starts_with('+') && digits.starts_with("00") {
        digits.drain(..2);
    }
    format!("+{digits}")
}

pub fn is_email(address: &str) -> bool {
    address.contains('@')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_phone_variants() {
        for raw in ["+1 (201) 555-0100", "12015550100", "whatsapp:+12015550100", " +12015550100 ", "0012015550100"] {
            assert_eq!(normalize_address(raw), "+12015550100", "{raw}");
        }
    }

    #[test]
    fn normalizes_email() {
        assert_eq!(normalize_address("<U1.Run@RGuard.Test>"), "u1.run@rguard.test");
    }

    #[test]
    fn us_scheme_is_fictional_and_unique() {
        let s = PhoneScheme::UsFictional;
        assert_eq!(s.nth(0), "+12015550100");
        assert_eq!(s.nth(99), "+12015550199");
        assert_eq!(s.nth(100), "+12025550100");
        let all: std::collections::HashSet<_> = (0..s.capacity()).map(|n| s.nth(n)).collect();
        assert_eq!(all.len() as u64, s.capacity());
        assert!(all.iter().all(|p| p.len() == 12 && &p[5..9] == "5550"));
    }

    #[test]
    fn prefix_scheme() {
        let s = PhoneScheme::Prefix { prefix: "+2348000".into(), width: 6 };
        assert_eq!(s.capacity(), 1_000_000);
        assert_eq!(s.nth(42), "+2348000000042");
    }
}
