//! Темы оформления: набор цветов для редактора и панелей.
//!
//! Определяет цветовую палитру в стиле Visual Studio. Все цвета —
//! `ecolor::Color32`.

use ecolor::Color32;

/// Набор цветов темы.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// Цвет фона окна.
    pub background: Color32,
    /// Цвет фона редактора.
    pub editor_background: Color32,
    /// Цвет фона панели (справа/слева).
    pub panel_background: Color32,
    /// Цвет текста по умолчанию.
    pub text: Color32,
    /// Цвет фона строки с курсором.
    pub cursor_row: Color32,
    /// Цвет фона выделения.
    pub selection: Color32,
    /// Цвет фона строки числа (line number gutter).
    pub gutter: Color32,
    /// Цвет числа строки.
    pub gutter_text: Color32,
    /// Цвет фона миникарты.
    pub minimap_background: Color32,
    /// Цвет границы разделителя панелей.
    pub border: Color32,
    /// Цвет кнопки/фокус.
    pub accent: Color32,
    /// Цвет ошибки.
    pub error: Color32,
    /// Цвет предупреждения.
    pub warning: Color32,
    /// Цвет подсказки.
    pub hint: Color32,
    /// Цвет подсветки вхождений слова под курсором.
    pub word_highlight: Color32,
    /// Цвет подсветки строки, на которой приостановлен отладчик.
    pub debugger_row: Color32,
}

impl Default for Theme {
    fn default() -> Self {
        // Темная тема в стиле VS Code Dark+.
        Theme {
            background: Color32::from_rgb(30, 30, 34),
            editor_background: Color32::from_rgb(30, 30, 34),
            panel_background: Color32::from_rgb(25, 25, 28),
            text: Color32::from_rgb(220, 220, 220),
            cursor_row: Color32::from_rgb(48, 48, 54),
            selection: Color32::from_rgb(60, 80, 120),
            gutter: Color32::from_rgb(35, 35, 40),
            gutter_text: Color32::from_rgb(140, 140, 150),
            minimap_background: Color32::from_rgb(28, 28, 32),
            border: Color32::from_rgb(60, 60, 68),
            accent: Color32::from_rgb(70, 130, 240),
            error: Color32::from_rgb(240, 90, 90),
            warning: Color32::from_rgb(230, 180, 70),
            hint: Color32::from_rgb(150, 150, 160),
            word_highlight: Color32::from_rgb(90, 120, 170),
            debugger_row: Color32::from_rgb(90, 70, 30),
        }
    }
}

/// Светлая тема.
pub fn light_theme() -> Theme {
    Theme {
        background: Color32::from_rgb(245, 245, 248),
        editor_background: Color32::from_rgb(255, 255, 255),
        panel_background: Color32::from_rgb(240, 240, 244),
        text: Color32::from_rgb(40, 40, 45),
        cursor_row: Color32::from_rgb(230, 235, 250),
        selection: Color32::from_rgb(180, 200, 240),
        gutter: Color32::from_rgb(248, 248, 250),
        gutter_text: Color32::from_rgb(150, 150, 160),
        minimap_background: Color32::from_rgb(248, 248, 250),
        border: Color32::from_rgb(200, 200, 210),
        accent: Color32::from_rgb(40, 110, 220),
        error: Color32::from_rgb(200, 40, 40),
        warning: Color32::from_rgb(180, 120, 0),
        hint: Color32::from_rgb(120, 120, 130),
        word_highlight: Color32::from_rgb(150, 170, 210),
        debugger_row: Color32::from_rgb(255, 225, 170),
    }
}

/// Выбрать тему по имени.
pub fn theme_by_name(name: &str) -> Theme {
    if name.eq_ignore_ascii_case("light") {
        light_theme()
    } else {
        Theme::default()
    }
}
