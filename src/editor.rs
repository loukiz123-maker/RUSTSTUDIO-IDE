//! Логика редактора: мультикурсоры, свопы, миникарта, обработка ввода.
//!
//! Этот модуль не зависит от egui/eframe — он содержит чистую логику
//! редактора, которую можно тестировать. Отрисовка происходит в `app.rs`.

use std::ops::Range;

use crate::document::{Document, FoldRange, Selection};

/// Состояние редактора: работает над документом.
#[derive(Clone, Debug)]
pub struct EditorState {
    /// Сдвиг отображения (по строкам) — вертикальная прокрутка.
    pub scroll_row: usize,
    /// Горизонтальный сдвиг (в символах).
    pub scroll_col: usize,
    /// Видимое количество строк.
    pub viewport_rows: usize,
    /// Видимое количество символов в строке.
    pub viewport_cols: usize,
    /// Character-index под указателем мыши (с прошлого кадра — галлей
    /// TextEdit доступен только после рендера). Используется для
    /// hover-подсветки слова.
    pub hover_char: Option<usize>,
}

impl Default for EditorState {
    fn default() -> Self {
        EditorState {
            scroll_row: 0,
            scroll_col: 0,
            viewport_rows: 40,
            viewport_cols: 100,
            hover_char: None,
        }
    }
}

/// Один блок свопа в редакторе (позиция в текстовых координатах).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorFold {
    /// Первый byte-offset блока.
    pub start: usize,
    /// Последний byte-offset блока (исключая).
    pub end: usize,
    /// Закрыт ли блок.
    pub collapsed: bool,
}

/// Информация для отрисовки миникарты.
#[derive(Clone, Debug, PartialEq)]
pub struct MinimapData {
    /// Шаг уменьшения (в символах) — один «пиксель» миникарты.
    pub step: usize,
    /// Количество «пикселей» по высоте.
    pub lines: usize,
    /// Цвета для каждого пикселя (по одному на строку).
    pub colors: Vec<ecolor::Color32>,
    /// Номер строки курсора (для подсветки в миникарте).
    pub current_row: usize,
    /// Диапазон строк выделения (start, end) для подсветки в миникарте.
    pub selection_range: Option<(usize, usize)>,
}

impl Default for MinimapData {
    fn default() -> Self {
        MinimapData {
            step: 4,
            lines: 0,
            colors: Vec::new(),
            current_row: 0,
            selection_range: None,
        }
    }
}

/// Создать состояние редактора для документа.
pub fn editor_state_for(doc: &Document) -> EditorState {
    let mut state = EditorState::default();
    // Видимое количество строк — не меньше половины документа.
    state.viewport_rows = (doc.line_count() / 2).max(20);
    state
}

/// Добавить курсор (Alt+клик): создаёт дополнительное выделение.
pub fn add_cursor(doc: &mut Document, pos: usize) {
    let sel = Selection::cursor(pos);
    doc.add_selection(sel);
}

/// Заменить все курсоры одним (Alt+клик без Ctrl — новая позиция).
pub fn set_single_cursor(doc: &mut Document, pos: usize) {
    doc.set_cursor(pos);
}

/// Удалить курсор в позиции (Alt+клик для удаления).
pub fn remove_cursor_at(doc: &mut Document, pos: usize) {
    let before = doc.selections().len();
    let sels: Vec<Selection> = doc
        .selections()
        .iter()
        .filter(|s| {
            // Удаляем курсор, если его позиция совпадает.
            s.start() == pos && s.end() == pos
        })
        .cloned()
        .collect();
    let _ = sels;
    // Проще: оставляем курсоры, не совпадающие с pos.
    let filtered: Vec<Selection> = doc
        .selections()
        .iter()
        .filter(|s| !(s.start() == pos && s.end() == pos))
        .cloned()
        .collect();
    let _ = before;
    if !filtered.is_empty() {
        doc.set_selections(filtered);
    }
}

/// Привести byte-offset к границе символа (внутри строки).
fn clamp_byte(text: &str, mut off: usize) -> usize {
    if off > text.len() {
        off = text.len();
    }
    while off > 0 && !text.is_char_boundary(off) {
        off -= 1;
    }
    off
}

/// Проверить: совпадает ли подстрока, начиная с символа `s`, с запросом
/// `q` (lowercase-символы), не зависящая от регистра.
///
/// Совпадение лежит на границах символов исходного текста: каждый символ
/// сворачивается через `to_lowercase` и должен дать один lowercase-символ
/// запроса. Совпадение не пытается сопоставить символ, сворачивающийся
/// в несколько символов (например, `İ`), с одним символом запроса.
fn match_ci(chars: &[char], s: usize, q: &[char]) -> bool {
    if s + q.len() > chars.len() {
        return false;
    }
    for k in 0..q.len() {
        let lower: Vec<char> = chars[s + k].to_lowercase().collect();
        if lower.len() != 1 || lower[0] != q[k] {
            return false;
        }
    }
    true
}

/// Перейти к следующему совпадению (F3).
/// Возвращает byte-offset совпадения в исходном тексте или None.
///
/// Поиск не зависит от регистра и UTF-8-безопасен: офсет возврата —
/// byte-offset в `text`. Не использует `str::to_lowercase` для смещения,
/// поскольку она может менять длину строки для некоторых символов
/// Unicode (например, `İ`), и тогда офсет совпадения не соответствовал
/// бы исходному тексту.
pub fn next_match(doc: &Document, query: &str, from: usize) -> Option<usize> {
    if query.is_empty() {
        return None;
    }
    let text = doc.text();
    let q: Vec<char> = query.to_lowercase().chars().collect();
    let chars: Vec<char> = text.chars().collect();
    let byte_of: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    let start_char = text[..clamp_byte(text, from.min(text.len()))].chars().count();
    for s in start_char..chars.len() {
        if match_ci(&chars, s, &q) {
            return Some(byte_of[s]);
        }
    }
    None
}

/// Перейти к предыдущему совпадению (Shift+F3).
/// Возвращает byte-offset совпадения в исходном тексте или None.
pub fn prev_match(doc: &Document, query: &str, from: usize) -> Option<usize> {
    if query.is_empty() {
        return None;
    }
    let text = doc.text();
    let q: Vec<char> = query.to_lowercase().chars().collect();
    let chars: Vec<char> = text.chars().collect();
    let byte_of: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    let start_char = text[..clamp_byte(text, from.min(text.len()))].chars().count();
    for s in (0..start_char).rev() {
        if match_ci(&chars, s, &q) {
            return Some(byte_of[s]);
        }
    }
    None
}

/// Вычислить блоки свопа в терминах byte-offset'ов для документа.
pub fn fold_offsets(doc: &Document) -> Vec<EditorFold> {
    let mut out = Vec::new();
    for fold in doc.folds() {
        let start = doc.rowcol_to_index(fold.start_row, 0);
        let end = doc
            .rowcol_to_index(fold.end_row, 0)
            .max(doc.len_end());
        out.push(EditorFold {
            start,
            end,
            collapsed: fold.collapsed,
        });
    }
    out
}

/// Свернуть/развернуть блок свопа по byte-offset'у.
pub fn toggle_fold_at(doc: &mut Document, offset: usize) {
    let (row, _) = doc.char_index_to_rowcol_pub(offset);
    for fold in doc.folds().iter() {
        if fold.start_row == row {
            // Нужно установить collapsed. Используем toggle через новую структуру.
            if let Some(f) = doc.folds().iter().find(|f| f.start_row == row) {
                let collapsed = !f.collapsed;
                let mut folds: Vec<FoldRange> = doc.folds().to_vec();
                if let Some(f) = folds.iter_mut().find(|f| f.start_row == row) {
                    f.collapsed = collapsed;
                }
                doc.set_folds(folds);
            }
            break;
        }
    }
}

/// Свернуть все блоки.
pub fn fold_all(doc: &mut Document) {
    let mut folds: Vec<FoldRange> = doc.folds().to_vec();
    for f in folds.iter_mut() {
        f.collapsed = true;
    }
    doc.set_folds(folds);
}

/// Развернуть все блоки.
pub fn unfold_all(doc: &mut Document) {
    let mut folds: Vec<FoldRange> = doc.folds().to_vec();
    for f in folds.iter_mut() {
        f.collapsed = false;
    }
    doc.set_folds(folds);
}

/// Сдвинуть курсор вверх/вниз на одну строку (Alt+Up/Down) для каждого
/// курсора. Возвращает новое множество курсоров.
pub fn move_cursors_vertical(doc: &Document, delta: i64) -> Vec<Selection> {
    let mut out = Vec::new();
    for sel in doc.selections() {
        let col = sel.start().min(doc.len_end());
        let (row, c) = doc.char_index_to_rowcol_pub(col);
        let new_row = (row as i64 + delta).max(0) as usize;
        let new_idx = doc.rowcol_to_index(new_row, c);
        out.push(Selection::cursor(new_idx));
    }
    out
}

/// Вставить/заменить текст в каждом курсоре.
pub fn insert_at_cursors(doc: &mut Document, text: &str) {
    // Обрабатываем с конца, чтобы не нарушать офсеты.
    let mut positions: Vec<usize> = doc
        .selections()
        .iter()
        .map(|s| s.start())
        .collect();
    positions.sort_unstable();
    positions.dedup();
    for pos in positions.into_iter().rev() {
        // Если есть выделение — заменяем его.
        let has_sel = doc
            .selections()
            .iter()
            .any(|s| s.start() != s.end() && s.start() <= pos && pos < s.end());
        if has_sel {
            let end = doc
                .selections()
                .iter()
                .map(|s| s.end())
                .max()
                .unwrap_or(pos);
            doc.delete_range(pos, end);
        }
        doc.insert_text(pos, text);
    }
    // Сбросить курсоры в конец вставки.
    let mut new_sels = Vec::new();
    for sel in doc.selections() {
        let start = sel.start();
        let end = start + text.len();
        new_sels.push(Selection::new(end, end));
        let _ = start;
    }
    doc.set_selections(new_sels);
}

/// Вычислить данные миникарты для документа.
pub fn minimap_data(doc: &Document, theme: &crate::theme::Theme) -> MinimapData {
    let text = doc.text();
    let lines = text.split('\n').count();
    let step = 4usize;
    let colors = (0..lines).map(|_| theme.editor_background).collect();
    let current_row = doc
        .selections()
        .first()
        .map(|s| doc.char_index_to_rowcol_pub(s.start()).0)
        .unwrap_or(0);
    // Диапазон строк выделения (если выделение не пустое).
    let selection_range = doc.selections().first().and_then(|s| {
        if s.start() != s.end() {
            let start_row = doc.char_index_to_rowcol_pub(s.start()).0;
            let end_row = doc.char_index_to_rowcol_pub(s.end()).0;
            Some((start_row, end_row))
        } else {
            None
        }
    });
    MinimapData {
        step,
        lines,
        colors,
        current_row,
        selection_range,
    }
}

/// Получить видимый диапазон строк.
pub fn visible_rows(state: &EditorState) -> Range<usize> {
    let start = state.scroll_row;
    let end = (start + state.viewport_rows).max(start + 1);
    start..end
}

/// Найти byte-range'и пробелов в конце строк (trailing whitespace).
///
/// Для каждой строки находим байты пробелов (` `) и табуляций (`\t`),
/// идущие после последнего не-пробельного символа до конца строки.
/// Возвращает вектор byte-range'ов (в порядке строк). Пустые строки
/// и строки без trailing whitespace не включаются.
pub fn trailing_whitespace_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let bytes = text.as_bytes();
    let mut line_start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let mut end = i;
            while end > line_start
                && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t')
            {
                end -= 1;
            }
            if end < i {
                ranges.push(end..i);
            }
            line_start = i + 1;
        }
    }
    let len = bytes.len();
    if line_start < len {
        let mut end = len;
        while end > line_start
            && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t')
        {
            end -= 1;
        }
        if end < len {
            ranges.push(end..len);
        }
    }
    ranges
}

/// Найти все вхождения слова (идентификатора) под курсором.
///
/// `pos` — character-index (не byte-offset). Возвращает byte-range'и
/// всех вхождений слова с учётом границ слова. Если под курсором нет
/// символа идентификатора — пустой вектор.
pub fn word_occurrences(text: &str, pos: usize) -> Vec<Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    if pos >= chars.len() {
        return Vec::new();
    }
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    if !is_ident(chars[pos]) {
        return Vec::new();
    }
    let mut start = pos;
    while start > 0 && is_ident(chars[start - 1]) {
        start -= 1;
    }
    let mut end = pos;
    while end < chars.len() && is_ident(chars[end]) {
        end += 1;
    }
    let word: String = chars[start..end].iter().collect();
    if word.is_empty() {
        return Vec::new();
    }
    // Байтовые offset'ы начала строки для перевода char-index в byte-range.
    let mut byte_pos = 0usize;
    let mut char_to_byte = Vec::with_capacity(chars.len() + 1);
    for &c in &chars {
        char_to_byte.push(byte_pos);
        byte_pos += c.len_utf8();
    }
    char_to_byte.push(byte_pos);
    let word_chars: Vec<char> = word.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + word_chars.len() <= chars.len() {
        let boundary_ok = (i == 0 || !is_ident(chars[i - 1]))
            && (i + word_chars.len() == chars.len() || !is_ident(chars[i + word_chars.len()]));
        if boundary_ok && chars[i..i + word_chars.len()] == word_chars[..] {
            out.push(char_to_byte[i]..char_to_byte[i + word_chars.len()]);
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

/// Добавить следующее совпадение слова под курсором в выбор выделений
/// (поведение Ctrl+Shift+D как в VS Code).
///
/// Если под курсором нет слова — ничего не делать. Если слово уже
/// выбрано (одно или несколько совпадений), добавляется следующее
/// совпадение по порядку в тексте; когда все совпадения уже выбраны,
/// удаляется последнее из них. Возвращает `true`, если выбор изменился.
pub fn add_next_occurrence(doc: &mut Document) -> bool {
    let text = doc.text();
    let pos = doc
        .selections()
        .first()
        .map(|s| s.start())
        .unwrap_or(0);
    let char_idx = text[..pos.min(text.len())].chars().count();
    let ranges = word_occurrences(text, char_idx);
    if ranges.is_empty() {
        return false;
    }
    let mut selections = doc.selections().to_vec();
    // Какие из совпадений уже входят в выбор.
    let mut selected_idx: Vec<usize> = selections
        .iter()
        .filter_map(|s| {
            ranges
                .iter()
                .position(|r| r.start == s.start() && r.end == s.end())
        })
        .collect();
    if selected_idx.is_empty() {
        // Слово под курсором ещё не выбрано — заменяем курсор на
        // первое совпадение слова (поведение как в VS Code).
        let r = ranges[0].clone();
        if selections.is_empty() {
            selections.push(Selection::new(r.start, r.end));
        } else {
            selections[0] = Selection::new(r.start, r.end);
        }
    } else {
        selected_idx.sort_unstable();
        if selected_idx.len() == ranges.len() {
            // Все совпадения выбраны — удаляем последнее.
            let r = ranges[selected_idx[selected_idx.len() - 1]].clone();
            selections.retain(|s| !(s.start() == r.start && s.end() == r.end));
        } else {
            // Добавляем следующее по порядку в тексте.
            let next = selected_idx
                .iter()
                .find(|&i| *i + 1 < ranges.len() && !selected_idx.contains(&(*i + 1)))
                .map(|i| i + 1)
                .or_else(|| {
                    // Не нашли следующего после выбранных — берём первое
                    // невыбранное в порядке текста.
                    ranges
                        .iter()
                        .enumerate()
                        .find(|(i, _)| !selected_idx.contains(i))
                        .map(|(i, _)| i)
                });
            // По логике здесь всегда есть невыбранное совпадение (не все
            // выбраны), но из соображений устойчивости — без паники:
            // если вдруг ничего не нашлось, просто не меняем выбор.
            let Some(next) = next else {
                return true;
            };
            let r = ranges[next].clone();
            selections.push(Selection::new(r.start, r.end));
        }
    }
    doc.set_selections(selections);
    true
}

/// Граница слова слева от `pos` (char-index): переход к началу слова
/// или пропуск блока знаков препинания/пробелов.
///
/// Поведение как в классических редакторах: если символ перед курсором
/// относится к слову, переход к началу этого слова; если к пробелу/
/// знаку — пропускаются до начала предыдущего слова.
pub fn word_left(text: &str, pos: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let pos = pos.min(chars.len());
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut i = pos;
    // Сначала пропускаем не-слово (пробелы, знаки).
    while i > 0 && !is_word(chars[i - 1]) {
        i -= 1;
    }
    // Затем переходим к началу слова.
    while i > 0 && is_word(chars[i - 1]) {
        i -= 1;
    }
    i
}

/// Граница слова справа от `pos` (char-index): переход к концу слова.
/// Если курсор внутри слова — к концу этого слова; если на не-слове —
/// пропускаются не-слова и позиция — конец следующего слова.
pub fn word_right(text: &str, pos: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let pos = pos.min(chars.len());
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut i = pos;
    // Внутри слова — к концу этого слова.
    if i < chars.len() && is_word(chars[i]) {
        while i < chars.len() && is_word(chars[i]) {
            i += 1;
        }
        return i;
    }
    // На не-слове — пропускаем не-слово, затем до конца следующего слова.
    while i < chars.len() && !is_word(chars[i]) {
        i += 1;
    }
    while i < chars.len() && is_word(chars[i]) {
        i += 1;
    }
    i
}

/// Найти границы слова под позицией `pos` (char-index) для выделения
/// при двойном клике.
///
/// Возвращает `(start, end)` в char-index'ах, охватывающее слово
/// (алфавитно-цифровые символы и `_`), содержащее символ под `pos`.
/// Если символ под `pos` не относится к слову — `None`.
pub fn word_bounds(text: &str, pos: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let pos = pos.min(chars.len());
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if pos >= chars.len() || !is_word(chars[pos]) {
        return None;
    }
    let mut start = pos;
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    let mut end = pos;
    while end < chars.len() && is_word(chars[end]) {
        end += 1;
    }
    Some((start, end))
}

/// Найти пару для скобки под указателем `pos`.
///
/// Возвращает `Some(byte_range)`, охватывающий обе скобки (открывающую и
/// закрывающую). Если символ под `pos` не является скобкой или пары нет
/// — `None`. Учитывает вложенность: `(a(b)c)` — для первой `(` вернёт
/// диапазон от первой до последней скобки.
pub fn matching_bracket(text: &str, pos: usize) -> Option<std::ops::Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    if pos >= chars.len() {
        return None;
    }
    let is_open = matches!(chars[pos], '(' | '[' | '{');
    let (open, close) = match chars[pos] {
        '(' => ('(', ')'),
        '[' => ('[', ']'),
        '{' => ('{', '}'),
        ')' => ('(', ')'),
        ']' => ('[', ']'),
        '}' => ('{', '}'),
        _ => return None,
    };
    let char_to_byte = char_to_bytes(&chars);
    // Открывающая: считаем от pos вперёд. Сам символ pos — это открывающая,
    // поэтому старт счётчика 1, и ищем, где он вернётся к нулю.
    if is_open {
        let mut depth = 1i32;
        let mut i = pos + 1;
        while i < chars.len() {
            if chars[i] == open {
                depth += 1;
            } else if chars[i] == close {
                depth -= 1;
                if depth == 0 {
                    let a = char_to_byte[pos];
                    let b = char_to_byte[i] + chars[i].len_utf8();
                    return Some(a..b);
                }
            }
            i += 1;
        }
        None
    } else {
        // Закрывающая: считаем от pos назад. Сам символ pos — закрывающая,
        // старт счётчика 1, ищем открывающую, где он вернётся к нулю.
        let mut depth = 1i32;
        let mut i = pos;
        while i > 0 {
            i -= 1;
            if chars[i] == close {
                depth += 1;
            } else if chars[i] == open {
                depth -= 1;
                if depth == 0 {
                    let a = char_to_byte[i];
                    let b = char_to_byte[pos] + chars[pos].len_utf8();
                    return Some(a..b);
                }
            }
        }
        None
    }
}

/// Пары скобок, для которых ввод открывающей автоматически вставляет
/// закрывающую (автозакрытие скобок).
const AUTO_PAIRS: [(char, char); 6] = [
    ('(', ')'),
    ('[', ']'),
    ('{', '}'),
    ('"', '"'),
    ('\'', '\''),
    ('`', '`'),
];

/// Возвращает `Some(закрывающая)`, если `ch` — открывающая скобка с
/// автозакрытием. Для закрывающей или прочих символов — `None`.
pub fn auto_close_for(ch: char) -> Option<char> {
    AUTO_PAIRS
        .iter()
        .find(|(open, _)| *open == ch)
        .map(|(_, close)| *close)
}

/// Учитывать ли символ при вводе для автозакрытия скобок: только
/// открывающие скобки пары (и не смешивать с копипастом).
pub fn is_auto_pair_open(ch: char) -> bool {
    AUTO_PAIRS.iter().any(|(open, _)| *open == ch)
}

/// Возвращает `true`, если символ — закрывающая скобка с автозакрытием.
pub fn is_auto_pair_close(ch: char) -> bool {
    AUTO_PAIRS.iter().any(|(_, close)| *close == ch)
}

/// Преобразовать char-index в byte-offset (для UTF-8).
fn char_to_bytes(chars: &[char]) -> Vec<usize> {
    let mut out = Vec::with_capacity(chars.len() + 1);
    let mut b = 0usize;
    for &c in chars {
        out.push(b);
        b += c.len_utf8();
    }
    out.push(b);
    out
}

/// Тоггл комментария в строке (Python: «# »).
///
/// Если строка уже начинается с `#` (после пробелов) — удаляет одну
/// решётку и пробел после неё; иначе вставляет `# ` перед первым
/// непробельным символом.
pub fn toggle_comment_line(line: &str) -> String {
    // Первый непробельный символ (пробелы/табули — отступ, '\n' — конец).
    let idx = line.find(|c: char| c != ' ' && c != '\t').unwrap_or(line.len());
    let prefix = &line[..idx];
    let rest = &line[idx..];
    if rest.starts_with('#') {
        let after = &rest[1..];
        let after = after.strip_prefix(' ').unwrap_or(after);
        let mut out = String::with_capacity(line.len());
        out.push_str(prefix);
        out.push_str(after);
        out
    } else {
        let mut out = String::with_capacity(line.len() + 2);
        out.push_str(prefix);
        out.push_str("# ");
        out.push_str(rest);
        out
    }
}

/// Тоггл комментария для всех строк под курсорами.
pub fn toggle_line_comments(doc: &mut Document) {
    let mut rows: Vec<usize> = doc
        .selections()
        .iter()
        .map(|s| doc.char_index_to_rowcol_pub(s.start()).0)
        .collect();
    rows.sort_unstable();
    rows.dedup();
    // Обрабатываем снизу вверх, чтобы offset'ы верхних строк не сдвигались.
    for row in rows.iter().rev() {
        let start = doc.rowcol_to_index(*row, 0);
        let Some(line) = doc.row(*row).map(|l| l.to_string()) else {
            continue
        };
        let new_line = toggle_comment_line(&line);
        if new_line != line {
            doc.replace_range(start, start + line.len(), &new_line);
        }
    }
}

/// Дублировать строки под всеми курсорами.
pub fn duplicate_lines(doc: &mut Document) {
    let rows: Vec<usize> = doc
        .selections()
        .iter()
        .map(|s| doc.char_index_to_rowcol_pub(s.start()).0)
        .collect();
    // Снизу вверх — вставки снизу не сдвигают offset'ы верхних строк.
    for row in rows.iter().rev() {
        let start = doc.rowcol_to_index(*row, 0);
        // Строка без завершающего переноса — дублируем с переносом.
        let Some(line) = doc.row(*row).map(|l| format!("{l}\n")) else {
            continue
        };
        if !line.is_empty() {
            doc.insert_text(start + line.len(), &line);
        }
    }
}

/// Удалить строки под всеми курсорами.
pub fn delete_lines(doc: &mut Document) {
    let rows: Vec<usize> = doc
        .selections()
        .iter()
        .map(|s| doc.char_index_to_rowcol_pub(s.start()).0)
        .collect();
    // Снизу вверх — удаления снизу не сдвигают offset'ы верхних строк.
    for row in rows.iter().rev() {
        let start = doc.rowcol_to_index(*row, 0);
        // Строка без завершающего переноса — удаляем строку и её перенос
        // (delete_range климпует конец, если переноса нет).
        let Some(line) = doc.row(*row) else { continue };
        if !line.is_empty() {
            doc.delete_range(start, start + line.len() + 1);
        }
    }
}

/// Изменить отступы строк под курсорами: `delta > 0` — добавить отступ,
/// `delta < 0` — убрать (по 4 символа за шаг).
pub fn indent_lines(doc: &mut Document, delta: i64) {
    let mut rows: Vec<usize> = doc
        .selections()
        .iter()
        .map(|s| doc.char_index_to_rowcol_pub(s.start()).0)
        .collect();
    rows.sort_unstable();
    rows.dedup();
    // Снизу вверх — вставки/удаления снизу не сдвигают верхние offset'ы.
    for row in rows.iter().rev() {
        let start = doc.rowcol_to_index(*row, 0);
        if delta > 0 {
            doc.insert_text(start, "    ");
        } else {
            // Удаляем до 4 символов отступа с начала строки.
            let Some(line) = doc.row(*row).map(|l| l.to_string()) else {
                continue
            };
            let trimmed_len = line
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .map(|c| c.len_utf8())
                .take(4)
                .sum::<usize>();
            if trimmed_len > 0 {
                doc.delete_range(start, start + trimmed_len);
            }
        }
    }
}

/// Границы строки `row` в char-index'ах: `(start, end)`, где `end` —
/// позиция после последнего символа строки (или конец текста).
fn row_char_bounds(text: &str, row: usize) -> (usize, usize) {
    let mut start = 0usize;
    for _ in 0..row {
        match text[start..].find('\n') {
            Some(i) => start += i + 1,
            None => {
                let chars = text[start..].chars().count();
                let total = text.chars().count();
                return (total - chars.min(total), total);
            }
        }
    }
    let chars_before_start = text[..start].chars().count();
    let end_byte = text[start..]
        .find('\n')
        .map(|i| start + i)
        .unwrap_or(text.len());
    let chars_end = text[..end_byte].chars().count();
    (chars_before_start, chars_end)
}

/// Первый не-пробельный символ строки `row` (char-index) или начало
/// строки, если строка пустая или состоит из пробелов/табуляций.
pub fn line_first_char(text: &str, row: usize) -> usize {
    let (start, end) = row_char_bounds(text, row);
    let chars: Vec<char> = text.chars().collect();
    for i in start..end {
        if !chars[i].is_whitespace() {
            return i;
        }
    }
    start
}

/// Последний не-пробельный символ строки `row` (позиция после него,
/// char-index) или конец строки, если строка пустая.
pub fn line_last_char(text: &str, row: usize) -> usize {
    let (start, end) = row_char_bounds(text, row);
    let chars: Vec<char> = text.chars().collect();
    for i in (start..end).rev() {
        if !chars[i].is_whitespace() {
            return i + 1;
        }
    }
    end
}

/// Переименовать символ: заменить все вхождения слова под курсором
/// на `new_name`. Вся замена выполняется как один шаг undo.
///
/// Возвращает `true`, если слово под курсором найдено и замена
/// выполнена. Пустое `new_name`, отсутствие слова под курсором или
/// отсутствие совпадений — ничего не происходит, `false`.
pub fn rename_symbol(doc: &mut Document, new_name: &str) -> bool {
    if new_name.is_empty() {
        return false;
    }
    let text = doc.text().to_string();
    let pos = doc
        .selections()
        .first()
        .map(|s| s.start())
        .unwrap_or(0);
    let char_idx = text[..pos.min(text.len())].chars().count();
    // Слово под курсором должно существовать.
    if word_bounds(&text, char_idx).is_none() {
        return false;
    }
    let ranges = word_occurrences(&text, char_idx);
    if ranges.is_empty() {
        return false;
    }
    // Собрать новую строку: промежутки копируем, совпадения — new_name.
    let mut out = String::with_capacity(text.len() + 8);
    let mut last = 0usize;
    for r in &ranges {
        out.push_str(&text[last..r.start]);
        out.push_str(new_name);
        last = r.end;
    }
    out.push_str(&text[last..]);
    // Единый шаг undo: снимок делается один раз до изменения.
    doc.push_undo();
    let text_mut = doc.text_mut();
    *text_mut = out;
    doc.ensure_highlight();
    doc.mark_dirty();
    true
}

/// Отформатировать документ: переотступить все строки по глубине
/// скобок. Каждая строка получает отступ `depth * 4` пробелов, где
/// `depth` — глубина незакрытых скобок `(`, `[`, `{` на этой строке
/// (с учётом баланса предыдущих строк). Строка добавляет свой баланс
/// к глубине для следующей строки. Пустые строки остаются пустыми.
pub fn format_document(doc: &mut Document) {
    let text = doc.text().to_string();
    let mut out: String = String::with_capacity(text.len() + 16);
    let mut depth: i64 = 0i64;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push('\n');
            continue;
        }
        // Закрывающие скобки выравниваются на один уровень меньше
        // (как у большинства форматтеров).
        let starts_with_close = matches!(
            trimmed.chars().next(),
            Some(')' | ']' | '}')
        );
        let indent_depth = if starts_with_close {
            (depth - 1).max(0)
        } else {
            depth.max(0)
        };
        for _ in 0..indent_depth {
            out.push_str("    ");
        }
        out.push_str(trimmed);
        out.push('\n');
        // Баланс скобок строки (не учитывая содержимое строк — просто
        // считаем открывающие и закрывающие скобки).
        let mut bal = 0i64;
        for c in trimmed.chars() {
            match c {
                '(' | '[' | '{' => bal += 1,
                ')' | ']' | '}' => bal -= 1,
                _ => {}
            }
        }
        depth += bal;
        if depth < 0 {
            depth = 0;
        }
    }
    // Убрать последний перевод строки, если оригинал его не имел.
    if !text.is_empty() && !text.ends_with('\n') {
        out.pop();
    }
    let text_mut = doc.text_mut();
    *text_mut = out;
}

/// Вычислить отступ для новой строки (авто-отступ по Enter).
///
/// `text` — новый текст после вставки перевода строки. Возвращается
/// отступ (пробелы/табуляции) предыдущей строки; если предыдущая строка
/// заканчивается на `:`, `(`, `[` или `{` — добавляется ещё один уровень
/// (4 пробела). Пустой текст или текст без перевода строки — пустой
/// отступ.
pub fn indent_for_newline(text: &str) -> String {
    if !text.ends_with('\n') {
        return String::new();
    }
    // Начало текущей (новой, пустой) строки.
    let line_start = text.rfind('\n').map(|i| i + 1).unwrap_or(0);
    // Конец предыдущей строки (без её переноса).
    let prev_end = line_start.saturating_sub(1);
    // Начало предыдущей строки.
    let prev_start = text[..prev_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let prev_line = &text[prev_start..prev_end];
    let mut indent: String = prev_line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let trimmed = prev_line.trim_end();
    if trimmed.ends_with(':')
        || trimmed.ends_with('(')
        || trimmed.ends_with('[')
        || trimmed.ends_with('{')
    {
        indent.push_str("    ");
    }
    indent
}
