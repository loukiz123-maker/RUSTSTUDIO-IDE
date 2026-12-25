//! Подсветка синтаксиса.
//!
//! Простой токенизатор для Python: распознаёт ключевые слова, строки,
//! комментарии, числа, имена и другие токены, возвращая диапазоны
//! (byte-offset'ы) и цвета. Результат — `Vec<(Range<usize>, Color32)>`,
//! где Range — это byte-range в исходной строке. UTF-8-безопасно.

use std::ops::Range;

use ecolor::Color32;

/// Цвет фона (не используется для подсветки, но может быть полезным).
pub const BACKGROUND: Color32 = Color32::from_rgb(30, 30, 34);

// Набор цветов тона (тонкая палитра в стиле VS).
const COLOR_KEYWORD: Color32 = Color32::from_rgb(56, 110, 230);
const COLOR_STRING: Color32 = Color32::from_rgb(120, 180, 90);
const COLOR_COMMENT: Color32 = Color32::from_rgb(120, 120, 120);
const COLOR_NUMBER: Color32 = Color32::from_rgb(200, 130, 90);
const COLOR_NAME: Color32 = Color32::from_rgb(220, 220, 220);
const COLOR_OPERATOR: Color32 = Color32::from_rgb(200, 200, 200);
const COLOR_FUNC: Color32 = Color32::from_rgb(120, 200, 230);

/// Ключевые слова Python.
const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
    "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
    "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
    "try", "while", "with", "yield", "match", "case",
];

/// Кратковременные ключевые слова ( builtins ), подсвечиваем как функции.
const BUILTINS: &[&str] = &[
    "abs", "all", "any", "ascii", "bin", "bool", "bytearray", "bytes", "callable", "chr",
    "classmethod", "compile", "complex", "delattr", "dict", "dir", "divmod", "enumerate",
    "eval", "exec", "filter", "float", "format", "frozenset", "getattr", "globals", "hasattr",
    "hash", "help", "hex", "id", "input", "int", "isinstance", "issubclass", "iter", "len",
    "list", "locals", "map", "max", "min", "next", "object", "oct", "open", "ord", "pow",
    "print", "property", "range", "repr", "reversed", "round", "set", "setattr", "slice",
    "sorted", "staticmethod", "str", "sum", "super", "tuple", "type", "vars", "zip",
];

/// Подсветить текст Python. Возвращает вектор (byte-range, цвет).
pub fn highlight(text: &str) -> Vec<(Range<usize>, Color32)> {
    let mut result: Vec<(Range<usize>, Color32)> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    // Текущая позиция в байтах.
    let mut byte_pos = 0usize;

    while i < n {
        let ch = chars[i];

        // Комментарий до конца строки.
        if ch == '#' {
            let start = byte_pos;
            while i < n && chars[i] != '\n' {
                byte_pos += chars[i].len_utf8();
                i += 1;
            }
            result.push((start..byte_pos, COLOR_COMMENT));
            continue;
        }

        // Строка: single, double, triple.
        if ch == '"' || ch == '\'' {
            if let Some((end_byte, consumed)) = read_string(&chars, i, byte_pos) {
                result.push((byte_pos..end_byte, COLOR_STRING));
                byte_pos = end_byte;
                i += consumed;
                continue;
            }
        }

        // Цифра (число).
        if ch.is_ascii_digit() {
            let start = byte_pos;
            while i < n {
                let c = chars[i];
                if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
                    byte_pos += c.len_utf8();
                    i += 1;
                } else {
                    break;
                }
            }
            result.push((start..byte_pos, COLOR_NUMBER));
            continue;
        }

        // Имя / ключевое слово / функция.
        if is_ident_start(ch) {
            let start = byte_pos;
            while i < n && is_ident_continue(chars[i]) {
                byte_pos += chars[i].len_utf8();
                i += 1;
            }
            let word = &text[start..byte_pos];
            let color = if KEYWORDS.contains(&word) {
                COLOR_KEYWORD
            } else if BUILTINS.contains(&word) {
                COLOR_FUNC
            } else {
                COLOR_NAME
            };
            result.push((start..byte_pos, color));
            continue;
        }

        // Операторы и знаки.
        if is_operator(ch) {
            let start = byte_pos;
            byte_pos += ch.len_utf8();
            i += 1;
            result.push((start..byte_pos, COLOR_OPERATOR));
            continue;
        }

        // Прочее (пробелы, переводы строк) — пропускаем.
        byte_pos += ch.len_utf8();
        i += 1;
    }

    result
}

/// Прочитать строку, начиная с позиции `i` (индекс символа).
/// Возвращает (end_byte, consumed_chars) при успешном чтении.
fn read_string(chars: &[char], i: usize, byte_pos: usize) -> Option<(usize, usize)> {
    let quote = chars[i];
    let n = chars.len();
    // Проверяем triple-quoted.
    let triple = i + 2 < n && chars[i + 1] == quote && chars[i + 2] == quote;
    let qlen = if triple { 3 } else { 1 };
    let start_byte = byte_pos;
    let mut j = i + qlen;
    while j < n {
        let c = chars[j];
        if c == '\\' {
            // Экранирование: пропускаем следующий символ.
            j += 2;
            continue;
        }
        if c == quote {
            // Проверяем, что это закрывающая кавычка (triple или одиночная).
            if triple && j + 2 < n && chars[j + 1] == quote && chars[j + 2] == quote {
                let end_byte = start_byte + chars[i..=j + 2].iter().map(|c| c.len_utf8()).sum::<usize>();
                return Some((end_byte, (j + 3) - i));
            }
            if !triple {
                let end_byte = start_byte + chars[i..=j].iter().map(|c| c.len_utf8()).sum::<usize>();
                return Some((end_byte, (j + 1) - i));
            }
        }
        if c == '\n' && !triple {
            // Одиночная строка не может содержать нововложение строки.
            // Завершаем до перевода строки.
            let end_byte = start_byte + chars[i..j].iter().map(|c| c.len_utf8()).sum::<usize>();
            return Some((end_byte, j - i));
        }
        j += 1;
    }
    // Незавершённая строка — подсветим до конца.
    let end_byte = start_byte + chars[i..n].iter().map(|c| c.len_utf8()).sum::<usize>();
    Some((end_byte, n - i))
}

/// Начало идентификатора.
fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

/// Продолжение идентификатора.
fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Оператор.
fn is_operator(c: char) -> bool {
    matches!(
        c,
        '+' | '-' | '*' | '/' | '%' | '=' | '<' | '>' | '!' | '&' | '|' | '^' | '~' | '@'
            | ':' | ';' | ',' | '(' | ')' | '[' | ']' | '{' | '}' | '.'
    )
}

/// Проверка: является ли слово ключевым (внешний API для tests).
pub fn is_keyword(word: &str) -> bool {
    KEYWORDS.contains(&word)
}

/// Проверка: является ли слово builtin (внешний API для tests).
pub fn is_builtin(word: &str) -> bool {
    BUILTINS.contains(&word)
}
