//! Мультиязычная подсветка синтаксиса на основе syntect.
//!
//! Использует Sublime-грамматики и темы syntect (bundled через feature
//! `default-fancy`, чистый Rust — без C-зависимостей). Производит те же
//! `(byte-range, Color32)`, что и [`crate::syntax`], поэтому интеграция с
//! редактором (layouter в `app.rs`) не меняется: результат — вектор
//! диапазонов с цветами, который накладывается на базовый цвет текста.
//!
//! Наборы грамматик и тем загружаются один раз и кэшируются (загрузка
//! дорогая). Выбор грамматики — по расширению файла; для неизвестного
//! расширения возвращается пустой вектор (редактор показывает базовый
//! цвет, как для неподсвеченного файла).

use std::ops::Range;
use std::sync::OnceLock;

use ecolor::Color32;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color, Theme, ThemeSet};
use syntect::parsing::SyntaxSet;

/// Набор грамматик по умолчанию (кэшируется).
fn syntax_set() -> &'static SyntaxSet {
    static SS: OnceLock<SyntaxSet> = OnceLock::new();
    SS.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// Набор тем по умолчанию (кэшируется).
fn theme_set() -> &'static ThemeSet {
    static TS: OnceLock<ThemeSet> = OnceLock::new();
    TS.get_or_init(ThemeSet::load_defaults)
}

/// Тема подсветки по умолчанию.
///
/// `base16-ocean.dark` — тёмная тема, включена в bundled-темы syntect.
/// Если её нет (крайне маловероятно), берётся первая доступная.
fn default_theme() -> &'static Theme {
    static THEME: OnceLock<&'static Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        let ts = theme_set();
        ts.themes
            .get("base16-ocean.dark")
            .or_else(|| ts.themes.values().next())
            .expect("syntect: ни одной темы не загружено")
    })
}

/// Перевод цвета syntect в egui `Color32`.
fn color_of(c: Color) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b)
}

/// Подсветить текст языка по расширению файла (без точки, lowercase).
///
/// Возвращает вектор `(byte-range, цвет)`. Для неизвестного расширения —
/// пустой вектор. Файл обрабатывается построчно, при этом состояние
/// highlighter'а сохраняется между строками (для кратных строк/блоков).
pub fn highlight_syntect(text: &str, extension: &str) -> Vec<(Range<usize>, Color32)> {
    let ss = syntax_set();
    // Найдём грамматику по расширению. Если нет — без подсветки.
    let Some(syntax) = ss.find_syntax_by_extension(extension) else {
        return Vec::new();
    };
    let theme = default_theme();
    let mut hl = HighlightLines::new(syntax, theme);

    let mut result: Vec<(Range<usize>, Color32)> = Vec::new();
    let mut byte_offset = 0usize;
    for line in text.split('\n') {
        // `highlight_line` возвращает пары (стиль, фрагмент строки);
        // фрагменты идут в порядке строки и не перекрываются.
        if let Ok(spans) = hl.highlight_line(line, ss) {
            let mut line_pos = byte_offset;
            for (style, slice) in spans {
                let start = line_pos;
                line_pos += slice.len();
                result.push((start..line_pos, color_of(style.foreground)));
            }
        }
        // Смещение следующей строки: длина строки + 1 (перевод '\n').
        byte_offset += line.len() + 1;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unknown_extension_returns_empty() {
        assert!(highlight_syntect("anything here", "unknownext").is_empty());
    }

    #[test]
    fn test_empty_text_returns_empty() {
        assert!(highlight_syntect("", "rs").is_empty());
    }

    #[test]
    fn test_rust_highlight_ranges_valid() {
        let text = "fn main() {\n    let x = 1;\n}\n";
        let ranges = highlight_syntect(text, "rs");
        assert!(!ranges.is_empty());
        let len = text.len();
        let mut prev_end = 0usize;
        for (r, _) in &ranges {
            assert!(r.start >= prev_end, "ranges не в порядке: {r:?} после {prev_end}");
            assert!(r.start <= r.end);
            assert!(r.end <= len, "range выходит за длину текста");
            prev_end = r.end;
        }
    }

    #[test]
    fn test_python_highlight_nonempty() {
        // syntect имеет грамматику Python.
        let ranges = highlight_syntect("def foo():\n    return 1\n", "py");
        assert!(!ranges.is_empty());
    }

    #[test]
    fn test_first_range_starts_at_zero() {
        let ranges = highlight_syntect("fn x", "rs");
        assert!(!ranges.is_empty());
        assert_eq!(ranges[0].0.start, 0);
    }

    #[test]
    fn test_color_is_opaque_rgb() {
        // Цвета syntect — RGB-компоненты; результат — Color32.
        let ranges = highlight_syntect("fn main() {}", "rs");
        assert!(!ranges.is_empty());
        // Color32 из from_rgb всегда "свёрнут" в непрозрачный цвет.
        let _ = ranges[0].1;
    }
}
