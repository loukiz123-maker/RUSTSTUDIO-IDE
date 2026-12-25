//! Python IntelliSense: автодополнение, фильтрация, блоки свопа (fold),
//! хлебные крошки и список символов.
//!
//! Все функции работают с текстом как с `&str` (UTF-8) и возвращают
//! byte-offset'ы или строки. Никаких паник в обычных сценариях.

use std::ops::Range;

use crate::syntax;

/// Один элемент автодополнения.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    /// Имя (токен) предлагаемого элемента.
    pub label: String,
    /// Разделитель (`.` для методов, пусто для имён).
    pub kind: CompletionKind,
    /// Доп. текст для подсказки.
    pub detail: String,
}

/// Тип элемента автодополнения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    /// Обычное имя.
    Name,
    /// Метод (после точки).
    Method,
    /// Ключевое слово.
    Keyword,
    /// Бит-ин (builtin).
    Builtin,
}

/// Блок кода для свопа (fold): строки `start_row..=end_row`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldBlock {
    /// Индекс первой строки (0-based).
    pub start_row: usize,
    /// Индекс последней строки (0-based).
    pub end_row: usize,
    /// Заголовок блока (например, `def name(...)`).
    pub label: String,
}

/// Один символ (функция, класс, переменная) для списка символов.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    /// Название.
    pub name: String,
    /// Тип: `def`, `class`, `assign`.
    pub kind: String,
    /// Строка, в которой объявлен.
    pub row: usize,
}

/// Короткий список ключевых слов Python для автодополнения.
const KEYWORD_LIST: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
    "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
    "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
    "try", "while", "with", "yield", "match", "case",
];

/// Короткий список бит-инов для автодополнения.
const BUILTIN_LIST: &[&str] = &[
    "abs", "all", "any", "ascii", "bin", "bool", "bytearray", "bytes", "callable", "chr",
    "compile", "complex", "delattr", "dict", "dir", "divmod", "enumerate", "eval", "exec",
    "filter", "float", "format", "frozenset", "getattr", "globals", "hasattr", "hash", "help",
    "hex", "id", "input", "int", "isinstance", "issubclass", "iter", "len", "list", "locals",
    "map", "max", "min", "next", "object", "oct", "open", "ord", "pow", "print", "range",
    "repr", "reversed", "round", "set", "setattr", "slice", "sorted", "str", "sum", "super",
    "tuple", "type", "vars", "zip",
];

/// Основной набор имён, предлагаемых для автодополнения (без фильтра).
fn base_completions() -> Vec<Completion> {
    let mut out = Vec::new();
    for kw in KEYWORD_LIST {
        out.push(Completion {
            label: kw.to_string(),
            kind: CompletionKind::Keyword,
            detail: "ключевое слово".to_string(),
        });
    }
    for b in BUILTIN_LIST {
        out.push(Completion {
            label: b.to_string(),
            kind: CompletionKind::Builtin,
            detail: "builtin".to_string(),
        });
    }
    out
}

/// Сгенерировать предложения автодополнения для текста до позиции `pos`.
///
/// Возвращает все кандидаты (без фильтрации). Позиция `pos` — byte-offset,
/// до которого рассматривается текст.
pub fn completions_at(text: &str, pos: usize) -> Vec<Completion> {
    let prefix = prefix_at(text, pos);
    let mut out = base_completions();
    // Добавляем имена, определённые в тексте (def/class/assign).
    for sym in symbols(text) {
        out.push(Completion {
            label: sym.name.clone(),
            kind: if sym.kind == "class" {
                CompletionKind::Name
            } else {
                CompletionKind::Method
            },
            detail: sym.kind,
        });
    }
    // Уточняем по последнему идентификатору перед позицией.
    let last_word = last_identifier(&prefix);
    if !last_word.is_empty() {
        out.retain(|c| {
            c.label.starts_with(&last_word)
                || last_word
                    .chars()
                    .zip(c.label.chars())
                    .all(|(a, b)| a.eq_ignore_ascii_case(&b))
        });
    }
    out
}

/// Отфильтровать индексы кандидатов по аппроксимации строки `query`.
///
/// `candidates` — строки; возвращает индексы тех, которые начинаются с
/// `query` (регистронезависимо) или содержат его. Пустой запрос оставляет
/// всё как есть.
pub fn filter_indices(candidates: &[String], query: &str) -> Vec<usize> {
    let q = query.trim();
    if q.is_empty() {
        return (0..candidates.len()).collect();
    }
    let ql = q.to_lowercase();
    let mut out = Vec::new();
    for (i, c) in candidates.iter().enumerate() {
        let cl = c.to_lowercase();
        if cl.starts_with(&ql) || cl.contains(&ql) {
            out.push(i);
        }
    }
    out
}

/// Отфильтровать предложения автодополнения по запросу.
pub fn filter_completions<'a>(
    completions: &'a [Completion],
    query: &str,
) -> Vec<&'a Completion> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return completions.iter().collect();
    }
    completions
        .iter()
        .filter(|c| c.label.to_lowercase().starts_with(&q))
        .collect()
}

/// Найти блоки для свопа в тексте Python (по инденту и `def`/`class`).
///
/// Возвращает вектор блоков с byte-range строк (в терминах строк).
pub fn fold_ranges(text: &str) -> Vec<FoldBlock> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut blocks = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i].trim_start();
        if line.starts_with("def ") || line.starts_with("class ") || line.starts_with("async def ") {
            // Определяем базовую индетацию текущей строки.
            let base_indent = lines[i].len() - line.len();
            let start = i;
            let label = line.trim().to_string();
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j];
                if l.trim().is_empty() {
                    j += 1;
                    continue;
                }
                let indent = l.len() - l.trim_start().len();
                if indent <= base_indent {
                    break;
                }
                j += 1;
            }
            blocks.push(FoldBlock {
                start_row: start,
                end_row: j.saturating_sub(1),
                label,
            });
            i = j;
        } else {
            i += 1;
        }
    }
    blocks
}

/// Преобразовать блоки свопа в `FoldRange` для документа.
pub fn fold_blocks_to_ranges(blocks: &[FoldBlock]) -> Vec<crate::document::FoldRange> {
    blocks
        .iter()
        .map(|b| crate::document::FoldRange {
            start_row: b.start_row,
            end_row: b.end_row,
            collapsed: false,
        })
        .collect()
}

/// Сгенерировать хлебные крошки для строки: цепочка `def`/`class`,
/// ведущих к текущей строке. Каждая крошка — `(имя, номер строки
/// 0-based)` — номер нужен для кликабельного перехода.
pub fn breadcrumbs(text: &str, row: usize) -> Vec<(String, usize)> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut crumbs = Vec::new();
    if row >= lines.len() {
        return crumbs;
    }
    // Собираем все def/class до и включая строку.
    for i in 0..=row {
        if i >= lines.len() {
            break;
        }
        let line = lines[i].trim_start();
        if let Some(name) = extract_def_name(line) {
            crumbs.push((name, i));
        }
    }
    crumbs
}

/// Извлечь имя из строки `def name(...)` или `class Name`.
fn extract_def_name(line: &str) -> Option<String> {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix("async def ") {
        Some(first_token(rest))
    } else if let Some(rest) = line.strip_prefix("def ") {
        Some(first_token(rest))
    } else if let Some(rest) = line.strip_prefix("class ") {
        Some(first_token(rest))
    } else {
        None
    }
}

/// Первый токен строки (до пробела или `(`).
fn first_token(s: &str) -> String {
    let end = s
        .find(|c: char| c == ' ' || c == '(' || c == ':')
        .unwrap_or(s.len());
    s[..end].trim().to_string()
}

/// Проверить: является ли символ `=` на позиции `i` настоящим оператором
/// присваивания, а не частью сравнения (`==`, `!=`, `<=`, `>=`).
fn is_assignment_eq(s: &str, i: usize) -> bool {
    let bytes = s.as_bytes();
    let prev_ok = i == 0 || !matches!(bytes[i - 1], b'!' | b'<' | b'>' | b'=');
    let next_ok = i + 1 >= bytes.len() || bytes[i + 1] != b'=';
    prev_ok && next_ok
}

/// Список символов (функции, классы, присваивания) в тексте.
pub fn symbols(text: &str) -> Vec<Symbol> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some(name) = extract_def_name(trimmed) {
            let kind = if trimmed.starts_with("class ") {
                "class"
            } else {
                "def"
            };
            out.push(Symbol { name, kind: kind.to_string(), row });
        } else if let Some(rest) = trimmed.strip_prefix("async ") {
            // Может быть `async def` — уже обработано выше, пропускаем.
            let _ = rest;
        }
        // Простые присваивания уровня модуля.
        if !trimmed.starts_with("def ") && !trimmed.starts_with("class ") {
            // Ищем настоящий оператор присваивания — не часть ==, !=, <=, >=.
            if let Some(eq) = trimmed.find('=').filter(|&i| is_assignment_eq(trimmed, i)) {
                let left = &trimmed[..eq];
                let left = left.trim_end();
                if !left.is_empty() && !left.starts_with('#') {
                    let name = left.split(|c: char| !c.is_alphanumeric() && c != '_').find(|s| !s.is_empty()).unwrap_or("");
                    if !name.is_empty() && !name.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                        out.push(Symbol {
                            name: name.to_string(),
                            kind: "assign".to_string(),
                            row,
                        });
                    }
                }
            }
        }
    }
    out
}

/// Текст до позиции `pos`.
fn prefix_at(text: &str, pos: usize) -> String {
    let pos = pos.min(text.len());
    text[..pos].to_string()
}

/// Последний идентификатор в строке (токен, который вводит пользователь
/// перед позицией). Используется для фильтрации автодополнения.
///
/// Возвращает идентификатор (буквы, цифры, `_`), заканчивающийся в конце
/// строки. Если строка заканчивается на точку (`obj.`), идентификатор не
/// вводится — возвращается пустая строка (показываем всё). Для `obj.met`
/// возвращается `met`.
fn last_identifier(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    // Если курсор после точки (или строка из точек) — идентификатор не
    // вводится, фильтрации не нужна.
    let mut i = len;
    while i > 0 && chars[i - 1] == '.' {
        i -= 1;
    }
    if i < len {
        return String::new();
    }
    // Индекс одного за последним идентификаторным символом.
    let id_end = len;
    let mut j = len;
    while j > 0 && (chars[j - 1].is_alphanumeric() || chars[j - 1] == '_') {
        j -= 1;
    }
    chars[j..id_end].iter().collect()
}

/// Получить цвет для range подсветки (для UI). Возвращает None, если
/// range не подсвечен.
pub fn color_for_range(ranges: &[(Range<usize>, ecolor::Color32)], idx: usize) -> Option<ecolor::Color32> {
    ranges.iter().find(|(r, _)| r.start <= idx && idx < r.end).map(|(_, c)| *c)
}

/// Проверить: является ли слово ключевым (переиспользование из syntax).
pub fn is_keyword(word: &str) -> bool {
    syntax::is_keyword(word)
}
