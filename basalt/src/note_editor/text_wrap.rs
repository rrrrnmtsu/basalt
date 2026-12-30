use textwrap::WordSeparator;

pub fn wrap_preserve_trailing(text: &str, first_width: usize, rest_width: usize) -> Vec<String> {
    use textwrap::core::display_width;
    use unicode_width::UnicodeWidthChar;

    let separator = WordSeparator::AsciiSpace;
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_width = 0;
    let max_width = |lines: &Vec<String>| match lines.is_empty() {
        true => first_width,
        false => rest_width,
    };

    for word in separator.find_words(text) {
        let word_width = display_width(word.word);

        // Trailing whitespace may run past the edge: it shows nothing there.
        if !cur.is_empty() && cur_width + word_width > max_width(&lines) {
            lines.push(std::mem::take(&mut cur));
            cur_width = 0;
        }

        // Overlong ASCII words (URLs, paths) stay whole so they remain
        // copyable; only wide-character runs are broken below.
        let breakable = word
            .word
            .chars()
            .any(|character| character.width() == Some(2));
        if !breakable || cur_width + word_width <= max_width(&lines) || max_width(&lines) == 0 {
            cur.push_str(word.word);
            cur.push_str(word.whitespace);
            cur_width += word_width + display_width(word.whitespace);
            continue;
        }

        // A wide-character "word" wider than a line: Japanese has no spaces,
        // so a whole paragraph is one word. Break between characters rather
        // than let it run off screen. Lines still concatenate back to `text`.
        for character in word.word.chars() {
            let width = character.width().unwrap_or(0);
            if !cur.is_empty() && cur_width + width > max_width(&lines) {
                lines.push(std::mem::take(&mut cur));
                cur_width = 0;
            }
            cur.push(character);
            cur_width += width;
        }
        cur.push_str(word.whitespace);
        cur_width += display_width(word.whitespace);
    }

    // Always emit at least one line, even for empty input, so callers (e.g. an
    // empty list item `- `) still render a row instead of vanishing.
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wrap_fills_each_line_to_its_width() {
        assert_eq!(
            wrap_preserve_trailing("aaaa bbbb cccc dddd", 9, 4),
            ["aaaa bbbb ", "cccc ", "dddd"]
        );
    }

    #[test]
    fn test_wrap_keeps_an_overlong_word_whole() {
        assert_eq!(
            wrap_preserve_trailing("abcdefgh ij", 4, 4),
            ["abcdefgh ", "ij"]
        );
    }

    #[test]
    fn japanese_without_spaces_wraps_at_the_width_and_loses_nothing() {
        let text = "日本語の段落にはスペースがないので文字の境目で折り返す";
        let lines = wrap_preserve_trailing(text, 10, 10);
        assert!(lines.len() > 1);
        assert!(lines
            .iter()
            .all(|line| textwrap::core::display_width(line) <= 10));
        assert_eq!(lines.concat(), text);
    }

    #[test]
    fn a_long_word_after_short_ones_starts_on_its_own_line_then_breaks() {
        let lines = wrap_preserve_trailing("ab あいうえおかきくけこ", 6, 6);
        assert_eq!(lines.concat(), "ab あいうえおかきくけこ");
        assert_eq!(lines[0], "ab ");
        assert_eq!(lines[1], "あいう");
    }
}
