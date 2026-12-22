//! Which characters of a text do not show: the rule `labels::show` escapes by, and a label name is refused by.
//!
//! The data is Unicode 18.0's: `White_Space` (`ucd/PropList.txt`), `Default_Ignorable_Code_Point`
//! (`ucd/DerivedCoreProperties.txt`) and `Extended_Pictographic` (`ucd/emoji/emoji-data.txt`).

/// Whether the character at `i` does not show, or shows as a space other than U+0020:
///
/// - a control character (`Cc`);
/// - `White_Space` other than U+0020, such as U+00A0 NO-BREAK SPACE and U+3000 IDEOGRAPHIC SPACE;
/// - `Default_Ignorable_Code_Point`: U+00AD, U+034F, U+061C, U+115F..U+1160, U+17B4..U+17B5, U+180B..U+180F,
///   U+200B..U+200F, U+202A..U+202E, U+2060..U+206F, U+3164, U+FE00..U+FE0F, U+FEFF, U+FFA0, U+FFF0..U+FFF8,
///   U+1BCA0..U+1BCA3, U+1D173..U+1D17A, U+E0000..U+E0FFF.
///
/// Two of them are part of an emoji, and count as shown, only here:
///
/// - U+FE0F VARIATION SELECTOR-16 directly after an `Extended_Pictographic` character (`❤️`), or between one of
///   `0-9#*` and U+20E3 (the keycap `1️⃣`): UTS #51 ED-9a and ED-14c;
/// - U+200D ZERO WIDTH JOINER between two `Extended_Pictographic` characters, the first of which may be followed by
///   U+FE0F or skin tones (U+1F3FB..U+1F3FF) before the joiner (`👩‍💻`, `🏳️‍🌈`, `🧑🏽‍🚀`): UAX #29 rule GB11.
///
/// Every other variation selector, and the tag characters of subdivision flags (`🏴󠁧󠁢󠁥󠁮󠁧󠁿`), count as hidden.
pub(crate) fn hidden(chars: &[char], i: usize) -> bool {
    let c = chars[i];
    if c.is_control() {
        return true;
    }
    if !((c.is_whitespace() && c != ' ') || default_ignorable(c)) {
        return false;
    }
    let before = i.checked_sub(1).map(|j| chars[j]);
    let after = chars.get(i + 1).copied();
    let shown = match c {
        '\u{fe0f}' => {
            before.is_some_and(pictographic) || (before.is_some_and(|b| matches!(b, '0'..='9' | '#' | '*')) && after == Some('\u{20e3}'))
        }
        '\u{200d}' => {
            let mut j = i;
            while j > 0 && matches!(chars[j - 1], '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}') {
                j -= 1;
            }
            j > 0 && pictographic(chars[j - 1]) && after.is_some_and(pictographic)
        }
        _ => false,
    };
    !shown
}

fn default_ignorable(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

fn pictographic(c: char) -> bool {
    let c = u32::from(c);
    let i = PICTOGRAPHIC.partition_point(|&(_, hi)| hi < c);
    PICTOGRAPHIC.get(i).is_some_and(|&(lo, _)| lo <= c)
}

/// `Extended_Pictographic`, adjacent ranges joined, in order.
#[rustfmt::skip]
const PICTOGRAPHIC: &[(u32, u32)] = &[
    (0xA9, 0xA9), (0xAE, 0xAE), (0x203C, 0x203C), (0x2049, 0x2049), (0x2122, 0x2122), (0x2139, 0x2139),
    (0x2194, 0x2199), (0x21A9, 0x21AA), (0x231A, 0x231B), (0x2328, 0x2328), (0x23CF, 0x23CF), (0x23E9, 0x23F3),
    (0x23F8, 0x23FA), (0x24C2, 0x24C2), (0x25AA, 0x25AB), (0x25B6, 0x25B6), (0x25C0, 0x25C0), (0x25FB, 0x25FE),
    (0x2600, 0x2604), (0x260E, 0x260E), (0x2611, 0x2611), (0x2614, 0x2615), (0x2618, 0x2618), (0x261D, 0x261D),
    (0x2620, 0x2620), (0x2622, 0x2623), (0x2626, 0x2626), (0x262A, 0x262A), (0x262E, 0x262F), (0x2638, 0x263A),
    (0x2640, 0x2640), (0x2642, 0x2642), (0x2648, 0x2653), (0x265F, 0x2660), (0x2663, 0x2663), (0x2665, 0x2666),
    (0x2668, 0x2668), (0x267B, 0x267B), (0x267E, 0x267F), (0x2692, 0x2697), (0x2699, 0x2699), (0x269B, 0x269C),
    (0x26A0, 0x26A1), (0x26A7, 0x26A7), (0x26AA, 0x26AB), (0x26B0, 0x26B1), (0x26BD, 0x26BE), (0x26C4, 0x26C5),
    (0x26C8, 0x26C8), (0x26CE, 0x26CF), (0x26D1, 0x26D1), (0x26D3, 0x26D4), (0x26E9, 0x26EA), (0x26F0, 0x26F5),
    (0x26F7, 0x26FA), (0x26FD, 0x26FD), (0x2702, 0x2702), (0x2705, 0x2705), (0x2708, 0x270D), (0x270F, 0x270F),
    (0x2712, 0x2712), (0x2714, 0x2714), (0x2716, 0x2716), (0x271D, 0x271D), (0x2721, 0x2721), (0x2728, 0x2728),
    (0x2733, 0x2734), (0x2744, 0x2744), (0x2747, 0x2747), (0x274C, 0x274C), (0x274E, 0x274E), (0x2753, 0x2755),
    (0x2757, 0x2757), (0x2763, 0x2764), (0x2795, 0x2797), (0x27A1, 0x27A1), (0x27B0, 0x27B0), (0x27BF, 0x27BF),
    (0x2934, 0x2935), (0x2B05, 0x2B07), (0x2B1B, 0x2B1C), (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x3030, 0x3030),
    (0x303D, 0x303D), (0x3297, 0x3297), (0x3299, 0x3299), (0x1F004, 0x1F004), (0x1F02C, 0x1F02F), (0x1F094, 0x1F09F),
    (0x1F0AF, 0x1F0B0), (0x1F0C0, 0x1F0C0), (0x1F0CF, 0x1F0D0), (0x1F0F6, 0x1F0FF), (0x1F170, 0x1F171),
    (0x1F17E, 0x1F17F), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A), (0x1F1AF, 0x1F1E5), (0x1F201, 0x1F20F),
    (0x1F21A, 0x1F21A), (0x1F22F, 0x1F22F), (0x1F232, 0x1F23A), (0x1F23C, 0x1F23F), (0x1F249, 0x1F25F),
    (0x1F266, 0x1F321), (0x1F324, 0x1F393), (0x1F396, 0x1F397), (0x1F399, 0x1F39B), (0x1F39E, 0x1F3F0),
    (0x1F3F3, 0x1F3F5), (0x1F3F7, 0x1F3FA), (0x1F400, 0x1F4FD), (0x1F4FF, 0x1F53D), (0x1F549, 0x1F54E),
    (0x1F550, 0x1F567), (0x1F56F, 0x1F570), (0x1F573, 0x1F57A), (0x1F587, 0x1F587), (0x1F58A, 0x1F58D),
    (0x1F590, 0x1F590), (0x1F595, 0x1F596), (0x1F5A4, 0x1F5A5), (0x1F5A8, 0x1F5A8), (0x1F5B1, 0x1F5B2),
    (0x1F5BC, 0x1F5BC), (0x1F5C2, 0x1F5C4), (0x1F5D1, 0x1F5D3), (0x1F5DC, 0x1F5DE), (0x1F5E1, 0x1F5E1),
    (0x1F5E3, 0x1F5E3), (0x1F5E8, 0x1F5E8), (0x1F5EF, 0x1F5EF), (0x1F5F3, 0x1F5F3), (0x1F5FA, 0x1F64F),
    (0x1F680, 0x1F6C5), (0x1F6CB, 0x1F6D2), (0x1F6D5, 0x1F6E5), (0x1F6E9, 0x1F6E9), (0x1F6EB, 0x1F6F0),
    (0x1F6F3, 0x1F6FF), (0x1F7DC, 0x1F7F0), (0x1F80C, 0x1F80F), (0x1F848, 0x1F84F), (0x1F85A, 0x1F85F),
    (0x1F888, 0x1F88F), (0x1F8AE, 0x1F8AF), (0x1F8BC, 0x1F8BF), (0x1F8C2, 0x1F8CF), (0x1F8D9, 0x1F8FF),
    (0x1F90C, 0x1F93A), (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF), (0x1FA58, 0x1FA5F), (0x1FA6E, 0x1FAFF),
    (0x1FC00, 0x1FFFD),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn hidden_in(text: &str) -> Vec<char> {
        let chars: Vec<char> = text.chars().collect();
        (0..chars.len()).filter(|&i| hidden(&chars, i)).map(|i| chars[i]).collect()
    }

    #[test]
    fn invisible_characters_and_odd_spaces_are_hidden() {
        for c in ['\u{feff}', '\u{200b}', '\u{200c}', '\u{200e}', '\u{202e}', '\u{2066}', '\u{ad}', '\u{3164}', '\u{e0041}'] {
            assert_eq!(hidden_in(&format!("b{c}ug")), [c], "{:?}", c.escape_unicode().to_string());
        }
        for c in ['\u{a0}', '\u{2003}', '\u{3000}', '\u{2028}', '\t', '\u{85}', '\u{1b}'] {
            assert_eq!(hidden_in(&format!("a{c}b")), [c], "{:?}", c.escape_unicode().to_string());
        }
    }

    #[test]
    fn ordinary_text_and_emoji_are_shown() {
        for text in [
            "good first issue",
            "área ü ß 日本語 русский עברית",
            "🐛 bug",
            "❤️",
            "⚠️ breaking",
            "1️⃣ first",
            "#️⃣",
            "👩‍💻",
            "🏳️‍🌈",
            "🏴‍☠️",
            "🧑🏽‍🚀",
            "👨‍👩‍👧‍👦",
            "🧑🏻‍❤️‍💋‍🧑🏼",
            "👁️‍🗨️",
            "🏃‍➡️",
            "🇯🇵",
            "👍🏽",
        ] {
            assert_eq!(hidden_in(text), [], "{text}");
        }
    }

    #[test]
    fn a_joiner_or_selector_outside_an_emoji_is_hidden() {
        for (text, want) in [
            ("b\u{200d}ug", '\u{200d}'),
            ("🐛\u{200d}", '\u{200d}'),
            ("\u{200d}🐛", '\u{200d}'),
            ("🐛\u{200d}x", '\u{200d}'),
            ("x\u{200d}🐛", '\u{200d}'),
            ("🐛 \u{200d}🐛", '\u{200d}'),
            ("bug\u{fe0f}", '\u{fe0f}'),
            ("1\u{fe0f}", '\u{fe0f}'),
            ("\u{fe0f}🐛", '\u{fe0f}'),
            ("❤\u{fe0e}", '\u{fe0e}'),
            ("❤\u{fe0f}\u{fe0f}", '\u{fe0f}'),
        ] {
            assert_eq!(hidden_in(text), [want], "{text:?}");
        }
        // A subdivision flag is refused: its tags could spell anything.
        assert_eq!(hidden_in("🏴\u{e0067}\u{e0062}\u{e007f}"), ['\u{e0067}', '\u{e0062}', '\u{e007f}']);
    }

    #[test]
    fn the_table_is_in_order_and_has_the_edges() {
        assert!(PICTOGRAPHIC.windows(2).all(|w| w[0].0 <= w[0].1 && w[0].1 + 1 < w[1].0));
        for c in ['\u{a9}', '\u{2764}', '\u{1f9ff}', '\u{1fffd}', '\u{1f600}'] {
            assert!(pictographic(c), "{c}");
        }
        for c in ['a', '1', '#', '\u{a8}', '\u{1f3fb}', '\u{1f1ef}', '\u{1fffe}', '\u{2765}'] {
            assert!(!pictographic(c), "{}", c.escape_unicode());
        }
    }
}
