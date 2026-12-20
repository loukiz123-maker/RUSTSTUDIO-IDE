//! Протокол взаимодействия с отладчиком Python (`pdb`).
//!
//! Запуск: `python3 -m pdb <файл>`. Обмен — текстовые команды через
//! stdin, вывод (программа + pdb) — через stdout. Эта логика не зависит
//! от egui и проверяется unit-тестами, включая интеграционный тест с
//! реальным `python3` (он пропускается, если интерпретора нет).
//!
//! Схема работы:
//! 1. Запуск процесса в рабочем потоке, вывод поступает в UI по каналу.
//! 2. Перед `continue` загружаем точки останова: `break <файл>:<строка>`.
//! 3. Приглашение `(Pdb)` в выводе означает, что выполнение приостановлено
//!    (или завершено) — фиксируем строку остановки и запрашиваем
//!    локальные переменные (`p locals()`).

use std::collections::BTreeMap;

/// Приглашение pdb — знак готовности к следующей команде.
pub const PROMPT: &str = "(Pdb)";

/// Содержит ли текст приглашение pdb.
pub fn has_prompt(text: &str) -> bool {
    text.contains(PROMPT)
}

/// Команда установки точки останова.
pub fn break_command(file: &str, row: usize) -> String {
    format!("break {file}:{row}")
}

/// Команды загрузки точек останова перед запуском.
pub fn breakpoint_commands(breakpoints: &[(String, usize)]) -> Vec<String> {
    breakpoints
        .iter()
        .map(|(file, row)| break_command(file, *row))
        .collect()
}

/// Действие пошагового выполнения в терминах pdb.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StepAction {
    /// Продолжить выполнение до следующей точки останова.
    Continue,
    /// Шаг вперёд (не заходить в функции).
    Next,
    /// Шаг внутрь функции.
    Step,
    /// Шаг из функции (до возврата).
    Return,
    /// Выход из отладки.
    Quit,
}

/// Команда pdb для действия.
pub fn step_command(action: StepAction) -> &'static str {
    match action {
        StepAction::Continue => "continue",
        StepAction::Next => "next",
        StepAction::Step => "step",
        StepAction::Return => "return",
        StepAction::Quit => "quit",
    }
}

/// Команда чтения локальных переменных при приостановке.
pub fn locals_command() -> String {
    "p locals()".to_string()
}

/// Извлечь номер строки остановки из вывода pdb.
///
/// При приостановке pdb печатает путь к файлу и строку:
/// `/путь/файл.py(12)<module>`, поэтому ищем последнее `*.py(<число>)`.
/// Если совпадение по расширению не найдено — как местоположение
/// для отображения берётся последнее `(<число>)` в тексте.
pub fn stopped_row(text: &str) -> Option<usize> {
    last_row_after(text, ".py(").or_else(|| last_row_after(text, "("))
}

/// Найти последнее `anchor` в тексте и после него parse цифры до `)`.
fn last_row_after(text: &str, anchor: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut pos = text.rfind(anchor)? + anchor.len();
    let start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos > start && pos < bytes.len() && bytes[pos] == b')' {
        text[start..pos].parse().ok()
    } else {
        None
    }
}

/// Разобрать вывод `p locals()` — верхний уровень словаря Python.
///
/// Поддерживает вложенные круглые/квадратные/фигурные скобки и строки
/// со скобочками и экранированием. Ключи — идентификаторы, значения —
/// представление, как дал Python.
pub fn parse_locals(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let start = match text.find('{') {
        Some(i) => i,
        None => return out,
    };
    // Ищем парную закрывающую фигурную скобку по глубине.
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = start;
    let mut end = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                i = skip_string(bytes, i, bytes[i]);
            }
            b'{' | b'(' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b')' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(i);
                    break;
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    let end = match end {
        Some(e) => e,
        None => return out,
    };
    let inner = &text[start + 1..end];
    // Разбиваем на пары по запятой на глубине 0.
    for pair in split_top_level(inner) {
        if let Some((k, v)) = split_pair(pair) {
            let k = unquote(k.trim());
            if !k.is_empty() {
                out.insert(k, v.trim().to_string());
            }
        }
    }
    out
}

/// Разбить текст по запятым на верхнем уровне (глубина скобок = 0).
fn split_top_level(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut i = 0usize;
    let mut start = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                i = skip_string(bytes, i, bytes[i]);
            }
            b'{' | b'(' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b')' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    parts.push(&s[start..]);
    parts
}

/// Разделить `ключ: значение` по первой двоеточии на верхнем уровне.
fn split_pair(pair: &str) -> Option<(&str, &str)> {
    let bytes = pair.as_bytes();
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                i = skip_string(bytes, i, bytes[i]);
            }
            b'{' | b'(' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b')' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b':' if depth == 0 => {
                return Some((&pair[..i], &pair[i + 1..]));
            }
            _ => {
                i += 1;
            }
        }
    }
    None
}

/// Пропустить строку, начиная с позиции под кавычкой (включая её).
/// Возвращает индекс после закрывающей кавычки.
fn skip_string(bytes: &[u8], i: usize, quote: u8) -> usize {
    let mut j = i + 1;
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            j += 2;
            continue;
        }
        if bytes[j] == quote {
            return j + 1;
        }
        j += 1;
    }
    bytes.len()
}

/// Убрать внешние кавычки и разобрать экранирование.
fn unquote(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'\'' && last == b'\'') || (first == b'"' && last == b'"') {
            return unescape(&s[1..s.len() - 1]);
        }
    }
    s.to_string()
}

/// Разобрать экранированные символы Python-строки.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Грубая инференция типа по представлению значения.
pub fn value_type(value: &str) -> &'static str {
    let v = value.trim();
    if v.starts_with('\'') || v.starts_with('"') {
        "str"
    } else if v.starts_with('[') {
        "list"
    } else if v.starts_with('{') {
        "dict"
    } else if v.starts_with('(') {
        "tuple"
    } else if v == "None" {
        "None"
    } else if v == "True" || v == "False" {
        "bool"
    } else if v.starts_with('<') {
        "object"
    } else if v
        .chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
        || (v.starts_with('-')
            && v.chars().nth(1).map(|c| c.is_ascii_digit()).unwrap_or(false))
    {
        "int"
    } else {
        "other"
    }
}
