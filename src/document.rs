//! Модель открытого файла (документ).
//!
//! Хранит текст, курсоры/выделения, блоки свопа (fold), результаты подсветки
//! синтаксиса. Все операции безопасны для UTF-8: офсеты — это byte-offset'ы
//! в строке, а переход между ними всегда происходит через границы символов.

use std::path::{Path, PathBuf};
use std::ops::Range;

use ecolor::Color32;

/// Блок, который можно свопнуть (fold): строки `start_row..=end_row`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldRange {
    /// Индекс первой строки блока (0-based).
    pub start_row: usize,
    /// Индекс последней строки блока (0-based).
    pub end_row: usize,
    /// Закрыт ли блок (скрыто содержимое).
    pub collapsed: bool,
}

/// Описание одного курсора/выделения.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// Начало выделения (byte-offset, включительно).
    pub anchor: usize,
    /// Конец выделения (byte-offset, исключительно).
    pub head: usize,
}

impl Selection {
    /// Пустое выделение (только курсор).
    pub fn cursor(pos: usize) -> Self {
        Selection { anchor: pos, head: pos }
    }

    /// Легкое создание выделения.
    pub fn new(anchor: usize, head: usize) -> Self {
        Selection { anchor, head }
    }

    /// Начало диапазона.
    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    /// Конец диапазона (исключительно).
    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }

    /// Длина выделения в байтах.
    pub fn len(&self) -> usize {
        self.end() - self.start()
    }

    /// Является ли выделение пустым.
    pub fn is_empty(&self) -> bool {
        self.start() == self.end()
    }
}

/// Документ: текстовый файл с поддержкой мультикурсора, свопов и подсветки.
#[derive(Clone)]
pub struct Document {
    /// Путь к файлу (отсутствует для неспамленного документа).
    path: Option<PathBuf>,
    /// Содержимое файла.
    text: String,
    /// Количество строк (вычисляется при нужде, хранится для оптимизации).
    line_count: usize,
    /// Выделения (мультикурсор).
    selections: Vec<Selection>,
    /// Блоки свопа.
    folds: Vec<FoldRange>,
    /// Подсветка синтаксиса: (byte-range, цвет).
    highlighted: Vec<(Range<usize>, Color32)>,
    /// Требует ли перезапись на диск.
    dirty: bool,
    /// Режим чтения (редактирование заблокировано).
    read_only: bool,
    /// Стек undo (снимки перед операциями).
    undo_stack: Vec<Snapshot>,
    /// Стек redo (снимки, отменённые undo).
    redo_stack: Vec<Snapshot>,
}

/// Снимок состояния документа для undo/redo.
#[derive(Clone)]
struct Snapshot {
    text: String,
    selections: Vec<Selection>,
}

/// Максимальное количество шагов undo.
const MAX_UNDO_STEPS: usize = 100;

impl Document {
    /// Создание документа из текста без привязки к файлу.
    pub fn from_text(text: String) -> Self {
        let line_count = count_lines(&text);
        Document {
            path: None,
            text,
            line_count,
            selections: vec![Selection::cursor(0)],
            folds: Vec::new(),
            highlighted: Vec::new(),
            dirty: false,
            read_only: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Создание документа из текста с указанием пути файла.
    pub fn from_file(path: impl Into<PathBuf>, text: String) -> Self {
        let mut doc = Document::from_text(text);
        doc.path = Some(path.into());
        doc
    }

    /// Путь к файлу документа.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Установить путь файла.
    pub fn set_path(&mut self, path: impl Into<PathBuf>) {
        self.path = Some(path.into());
    }

    /// Получить содержимое документа.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Получить содержимое в виде строки (для изменения).
    pub fn text_mut(&mut self) -> &mut String {
        &mut self.text
    }

    /// Количество строк.
    pub fn line_count(&self) -> usize {
        self.line_count
    }

    /// Длина текста в байтах.
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Является ли документ пустым.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Нужно ли сохранять документ.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Отметить документ как измененный.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Режим чтения активен.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Включить / выключить режим чтения.
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// Сбросить флаг изменения.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Все выделения (мультикурсор).
    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    /// Заменить набор выделений.
    pub fn set_selections(&mut self, selections: Vec<Selection>) {
        self.selections = selections;
    }

    /// Добавить выделение (Alt+клик создаёт дополнительный курсор).
    pub fn add_selection(&mut self, sel: Selection) {
        self.selections.push(sel);
    }

    /// Установить один курсор в позицию.
    pub fn set_cursor(&mut self, pos: usize) {
        self.selections = vec![Selection::cursor(pos)];
    }

    /// Синхронизировать первичный курсор с позицией, сохраняя остальные
    /// курсоры (мультикурсор: Alt+клик добавляет дополнительные).
    pub fn sync_primary_cursor(&mut self, pos: usize) {
        match self.selections.first_mut() {
            Some(sel) => *sel = Selection::cursor(pos),
            None => self.selections = vec![Selection::cursor(pos)],
        }
    }

    /// Блоки свопа.
    pub fn folds(&self) -> &[FoldRange] {
        &self.folds
    }

    /// Заменить блоки свопа.
    pub fn set_folds(&mut self, folds: Vec<FoldRange>) {
        self.folds = folds;
    }

    /// Добавить блок свопа.
    pub fn add_fold(&mut self, fold: FoldRange) {
        self.folds.push(fold);
    }

    /// Переключить состояние свопа по строке.
    pub fn toggle_fold(&mut self, row: usize) {
        if let Some(fold) = self.folds.iter_mut().find(|f| f.start_row == row) {
            fold.collapsed = !fold.collapsed;
        }
    }

    /// Результаты подсветки синтаксиса.
    pub fn highlighted(&self) -> &[(Range<usize>, Color32)] {
        &self.highlighted
    }

    /// Установить результаты подсветки.
    pub fn set_highlighted(&mut self, highlighted: Vec<(Range<usize>, Color32)>) {
        self.highlighted = highlighted;
    }

    /// Пересчитать количество строк (вызывать после изменения текста).
    fn recompute_line_count(&mut self) {
        self.line_count = count_lines(&self.text);
    }

    /// Записать снимок состояния (для undo/redo). Должно вызываться
    /// до каждой операции изменения текста.
    pub(crate) fn push_undo(&mut self) {
        self.undo_stack.push(Snapshot {
            text: self.text.clone(),
            selections: self.selections.clone(),
        });
        while self.undo_stack.len() > MAX_UNDO_STEPS {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    /// Вставить текст в заданную позицию (byte-offset на границе символа).
    pub fn insert_text(&mut self, pos: usize, text: &str) {
        let pos = clamp_char_boundary(&self.text, pos);
        self.push_undo();
        self.text.insert_str(pos, text);
        self.recompute_line_count();
        self.dirty = true;
    }

    /// Удалить текст в диапазоне `[start, end)`.
    pub fn delete_range(&mut self, start: usize, end: usize) {
        let start = clamp_char_boundary(&self.text, start);
        let end = clamp_char_boundary(&self.text, end.min(self.text.len()));
        if start < end {
            self.push_undo();
            self.text.replace_range(start..end, "");
            self.recompute_line_count();
            self.dirty = true;
        }
    }

    /// Заменить текст в диапазоне `[start, end)` на новый.
    pub fn replace_range(&mut self, start: usize, end: usize, new: &str) {
        let start = clamp_char_boundary(&self.text, start);
        let end = clamp_char_boundary(&self.text, end.min(self.text.len()));
        self.push_undo();
        self.text.replace_range(start..end, new);
        self.recompute_line_count();
        self.dirty = true;
    }

    /// Получить строку по индексу строки (0-based).
    pub fn row(&self, row: usize) -> Option<&str> {
        line_at(&self.text, row)
    }

    /// Пересчитать подсветку (зовёт [`crate::syntax`] или syntect).
    ///
    /// Если документ привязан к файлу с известным расширением — используется
    /// мультиязычная подсветка на syntect ([`crate::syntect_hl`]). Для
    /// несохранённого документа или неизвестного расширения — токенизатор
    /// Python ([`crate::syntax`]) как запасной вариант.
    pub fn ensure_highlight(&mut self) {
        let ext = self
            .path()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .map(|s| s.to_string());
        let ranges = match ext {
            Some(e) => crate::syntect_hl::highlight_syntect(&self.text, &e),
            None => crate::syntax::highlight(&self.text),
        };
        self.highlighted = ranges;
    }

    /// Позиция (строка, столбец) для byte-offset'а.
    /// Столбец — в символах (не в байтах) для корректной отрисовки.
    pub fn char_index_to_rowcol_pub(&self, index: usize) -> (usize, usize) {
        let index = clamp_char_boundary(&self.text, index);
        let mut row = 0usize;
        let mut col = 0usize;
        let mut cur = 0usize;
        for ch in self.text.chars() {
            if cur >= index {
                break;
            }
            if ch == '\n' {
                row += 1;
                col = 0;
            } else {
                col += 1;
            }
            cur += ch.len_utf8();
        }
        (row, col)
    }

    /// Позиция (строка, столбец) для byte-offset'а — альтернатива с учётом
    /// того, что offset может лежать ровно на новомлоде.
    pub fn rowcol(&self, index: usize) -> (usize, usize) {
        self.char_index_to_rowcol_pub(index)
    }

    /// Самый большой byte-offset <= `index`, лежащий на границе символа.
    pub fn prev_char_boundary(&self, index: usize) -> usize {
        clamp_char_boundary(&self.text, index)
    }

    /// Наибольший byte-offset >= `index`, лежащий на границе символа.
    pub fn next_char_boundary(&self, index: usize) -> usize {
        let max = self.text.len();
        let mut idx = index.min(max);
        while idx < max && !self.text.is_char_boundary(idx) {
            idx += 1;
        }
        idx
    }

    /// Перевод character-offset (index в последовательности `char`)
    /// в byte-offset. Возвращает `self.len()` если индекс выходит за длину.
    pub fn char_to_byte(&self, char_index: usize) -> usize {
        if char_index == 0 {
            return 0;
        }
        self.text
            .char_indices()
            .nth(char_index)
            .map(|(b, _)| b)
            .unwrap_or_else(|| self.text.len())
    }

    /// Позиция (byte-offset) по (строка, столбец).
    pub fn rowcol_to_index(&self, row: usize, col: usize) -> usize {
        let mut idx = 0usize;
        let mut r = 0usize;
        let mut c = col;
        let chars: Vec<char> = self.text.chars().collect();
        for &ch in &chars {
            if r == row {
                if c == 0 {
                    return idx;
                }
                c -= 1;
            }
            if ch == '\n' {
                r += 1;
            }
            idx += ch.len_utf8();
            if r > row {
                break;
            }
        }
        idx
    }

    /// Строка (1-based) основного курсора.
    pub fn row_of_cursor(&self) -> usize {
        match self.selections.first() {
            Some(sel) => self.char_index_to_rowcol_pub(sel.start()).0 + 1,
            None => 1,
        }
    }

    /// Переместить текущую строку (или строки выборки) на одну строку вверх.
    /// Возвращает `true` при успехе. Считается, что строка курсора 1-based.
    pub fn move_line_up(&mut self) -> bool {
        let (row, col) = match self.selections.first() {
            Some(s) => self.char_index_to_rowcol_pub(s.start()),
            None => return false,
        };
        if row == 0 {
            return false;
        }
        // Определяем границы строки курсора (0-based).
        let cur_start = line_start(&self.text, row);
        let cur_end = line_end(&self.text, row);
        // Строка выше (0-based row-1).
        let prev_start = line_start(&self.text, row - 1);
        let prev_end = line_end(&self.text, row - 1);
        let prev_line = &self.text[prev_start..prev_end];
        let cur_line = &self.text[cur_start..cur_end];
        let new_text = format!(
            "{}{}{}{}{}",
            &self.text[..prev_start],
            cur_line,
            &self.text[prev_end..cur_start],
            prev_line,
            &self.text[cur_end..]
        );
        self.text = new_text;
        self.recompute_line_count();
        // Сдвигаем курсор вместе со строкой (столбец сохраняём).
        let new_row = row - 1;
        let new_pos = self.rowcol_to_index(new_row, col);
        self.set_selections(vec![Selection::cursor(new_pos)]);
        self.dirty = true;
        true
    }

    /// Переместить текущую строку (или строки выборки) на одну строку вниз.
    /// Возвращает `true` при успехе. Считается, что строка курсора 1-based.
    pub fn move_line_down(&mut self) -> bool {
        let (row, col) = match self.selections.first() {
            Some(s) => self.char_index_to_rowcol_pub(s.start()),
            None => return false,
        };
        let total = self.text.matches('\n').count();
        // Последняя строка с содержимым: фантомная пустая строка после
        // завершающего \n не считается.
        let last_row = if self.text.ends_with('\n') && !self.text.is_empty() {
            total - 1
        } else {
            total
        };
        if row + 1 > last_row {
            return false;
        }
        let cur_start = line_start(&self.text, row);
        let cur_end = line_end(&self.text, row);
        let next_start = line_start(&self.text, row + 1);
        let next_end = line_end(&self.text, row + 1);
        let cur_line = &self.text[cur_start..cur_end];
        let next_line = &self.text[next_start..next_end];
        let new_text = format!(
            "{}{}{}{}{}",
            &self.text[..cur_start],
            next_line,
            &self.text[cur_end..next_start],
            cur_line,
            &self.text[next_end..]
        );
        self.text = new_text;
        self.recompute_line_count();
        let new_row = row + 1;
        let new_pos = self.rowcol_to_index(new_row, col);
        self.set_selections(vec![Selection::cursor(new_pos)]);
        self.dirty = true;
        true
    }

    /// Скопировать текущую строку курсора вверх (к строке row-1).
    /// Строка дублируется, курсор перемещается на копию.
    pub fn copy_line_up(&mut self) -> bool {
        let (row, col) = match self.selections.first() {
            Some(s) => self.char_index_to_rowcol_pub(s.start()),
            None => return false,
        };
        if row == 0 {
            return false;
        }
        let prev_start = line_start(&self.text, row - 1);
        let cur_start = line_start(&self.text, row);
        let cur_end = line_end(&self.text, row);
        let cur_line = &self.text[cur_start..cur_end];
        // Вставить копию строки с переносом перед строкой row-1.
        let new_text = format!(
            "{}{}{}{}",
            cur_line,
            "\n",
            &self.text[..prev_start],
            &self.text[prev_start..]
        );
        self.text = new_text;
        self.recompute_line_count();
        let new_row = row - 1;
        let new_pos = self.rowcol_to_index(new_row, col);
        self.set_selections(vec![Selection::cursor(new_pos)]);
        self.dirty = true;
        true
    }

    /// Скопировать текущую строку курсора вниз (после строки row+1).
    /// Строка дублируется, курсор перемещается на копию.
    pub fn copy_line_down(&mut self) -> bool {
        let (row, col) = match self.selections.first() {
            Some(s) => self.char_index_to_rowcol_pub(s.start()),
            None => return false,
        };
        let total = self.text.matches('\n').count();
        let last_row = if self.text.ends_with('\n') && !self.text.is_empty() {
            total - 1
        } else {
            total
        };
        if row + 1 > last_row {
            return false;
        }
        let cur_start = line_start(&self.text, row);
        let cur_end = line_end(&self.text, row);
        let next_start = line_start(&self.text, row + 1);
        let next_end = line_end(&self.text, row + 1);
        let cur_line = &self.text[cur_start..cur_end];
        let next_line = &self.text[next_start..next_end];
        // Вставить копию строки с переносом после строки row+1
        // (next_end — позиция перевода строки, его пропускаем).
        let after_next = if next_end < self.text.len() {
            &self.text[next_end + 1..]
        } else {
            ""
        };
        let new_text = format!(
            "{}{}{}{}{}{}",
            &self.text[..next_start],
            next_line,
            "\n",
            cur_line,
            "\n",
            after_next
        );
        self.text = new_text;
        self.recompute_line_count();
        let new_row = row + 2;
        let new_pos = self.rowcol_to_index(new_row, col);
        self.set_selections(vec![Selection::cursor(new_pos)]);
        self.dirty = true;
        true
    }

    /// Последняя позиция в тексте.
    pub fn len_end(&self) -> usize {
        self.text.len()
    }

    /// Проверить, является ли символ идентификатором (для перемещения по словам
    /// и переименованию): буква, цифра или подчёркивание.
    fn is_ident_char(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    /// Переименовать символ `old` в `new` по всему документу,
    /// заменяя только целые слова (word boundaries). UTF-8-безопасно.
    /// Возвращает количество замен.
    pub fn rename_symbol(&mut self, old: &str, new: &str) -> usize {
        if old.is_empty() {
            return 0;
        }
        self.push_undo();
        let mut result = String::with_capacity(self.text.len());
        let mut count = 0usize;
        let mut i = 0usize;
        let bytes: Vec<char> = self.text.chars().collect();
        while i < bytes.len() {
            let ch = bytes[i];
            if Self::is_ident_char(ch) {
                // Собираем полно слово.
                let word_start = i;
                while i < bytes.len() && Self::is_ident_char(bytes[i]) {
                    i += 1;
                }
                let word: String = bytes[word_start..i].iter().collect();
                if word == old {
                    result.push_str(new);
                    count += 1;
                } else {
                    result.push_str(&word);
                }
            } else {
                result.push(ch);
                i += 1;
            }
        }
        self.text = result;
        self.recompute_line_count();
        self.dirty = true;
        count
    }

    /// Извлечь выбранный фрагмент в переменную.
    ///
    /// Заменяет выделение `[start, end)` на имя переменной и добавляет
    /// однострочное объявление перед текущей строкой. Возвращает имя
    /// переменной. Результат всегда однострочный (новые строки в исходном
    /// фрагменте заменяются пробелами).
    pub fn extract_variable(&mut self, start: usize, end: usize) -> Result<String, String> {
        let start = clamp_char_boundary(&self.text, start);
        let end = clamp_char_boundary(&self.text, end.min(self.text.len()));
        if start >= end {
            return Err("Нет выделенного фрагмента для извлечения".to_string());
        }
        let selected: String = self.text[start..end].chars().collect();
        // Сокращаем до одной строки: заменяем переводы строк и пробелы.
        let collapsed: String = selected
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        let trimmed = collapsed.trim();
        if trimmed.is_empty() {
            return Err("Выделенный фрагмент пуст".to_string());
        }
        let var_name = sanitize_identifier(&trimmed);

        self.push_undo();
        // Заменяем выделение на имя переменной.
        self.text.replace_range(start..end, &var_name);
        // Определяем строку, в которой находился фрагмент, и вставляем
        // объявление перед ней (одна строка).
        let (row, _col) = self.char_index_to_rowcol_pub(start);
        let prefix = format!("{var_name} = ");
        let line_start = self.rowcol_to_index(row, 0);
        self.text.insert_str(line_start, &prefix);

        self.recompute_line_count();
        self.dirty = true;
        Ok(var_name)
    }

    /// Записать документ в файл.
    pub fn save(&mut self) -> std::io::Result<()> {
        if let Some(path) = &self.path {
            std::fs::write(path, &self.text)?;
            self.dirty = false;
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Документ не привязан к файлу",
            ))
        }
    }

    /// Сохранить в заданный файл и обновить путь.
    ///
    /// При ошибке записи (нет прав, диск полон и т.п.) путь и содержимое
    /// документа не меняются — документ остаётся несохранённым.
    pub fn save_as(&mut self, path: impl Into<PathBuf>) -> std::io::Result<()> {
        let path = path.into();
        std::fs::write(&path, &self.text)?;
        self.path = Some(path);
        self.dirty = false;
        Ok(())
    }

    /// Доступен ли отменить операцию.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Доступна ли отмена отмены (redo).
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Отменить последнюю операцию (восстановить текст и курсоры).
    pub fn undo(&mut self) -> bool {
        if let Some(snap) = self.undo_stack.pop() {
            self.redo_stack.push(Snapshot {
                text: self.text.clone(),
                selections: self.selections.clone(),
            });
            self.text = snap.text;
            self.selections = snap.selections;
            self.recompute_line_count();
            self.ensure_highlight();
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// Повторить отменённую операцию.
    pub fn redo(&mut self) -> bool {
        if let Some(snap) = self.redo_stack.pop() {
            self.undo_stack.push(Snapshot {
                text: self.text.clone(),
                selections: self.selections.clone(),
            });
            self.text = snap.text;
            self.selections = snap.selections;
            self.recompute_line_count();
            self.ensure_highlight();
            self.dirty = true;
            true
        } else {
            false
        }
    }
}

/// Построить целевой путь для операции «сохранить как» из каталога и
/// имени файла.
///
/// Имя проверяется: пустое имя, разделители пути и точки обходления
/// отклоняются — пользователь должен выбрать каталог в диалоге, а не
/// вводить путь целиком.
pub fn save_target_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Имя файла не указано".to_string());
    }
    if name.contains('/') || name.contains('\\') {
        return Err("Имя не должно содержать разделители пути".to_string());
    }
    if name == ".." || name == "." {
        return Err("Недопустимое имя файла".to_string());
    }
    Ok(dir.join(name))
}

/// Подсчитать количество строк в тексте (пустой текст — 1 строка).
fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        1
    } else {
        text.matches('\n').count() + 1
    }
}

/// Получить строку по индексу (0-based).
fn line_at(text: &str, row: usize) -> Option<&str> {
    for (i, line) in text.split_inclusive('\n').enumerate() {
        if i == row {
            return Some(line.trim_end_matches('\n'));
        }
    }
    if row == text.matches('\n').count() && !text.is_empty() {
        // Последняя строка без завершающего \n.
        let last_start = text.rfind('\n').map(|p| p + 1).unwrap_or(0);
        return Some(&text[last_start..]);
    }
    None
}

/// Byte-offset начала строки `row` (0-based). Возвращает `text.len()` для
/// строки вне диапазона.
fn line_start(text: &str, row: usize) -> usize {
    if row == 0 {
        return 0;
    }
    match text.find('\n') {
        Some(p) => {
            let mut pos = p + 1;
            for _ in 1..row {
                match text[pos..].find('\n') {
                    Some(p2) => pos += p2 + 1,
                    None => return text.len(),
                }
            }
            pos
        }
        None => text.len(),
    }
}

/// Byte-offset конца строки `row` (0-based) — ровно перед `\n` или конец
/// текста.
fn line_end(text: &str, row: usize) -> usize {
    match text[line_start(text, row)..].find('\n') {
        Some(p) => line_start(text, row) + p,
        None => text.len(),
    }
}

/// Привести byte-offset на границу символа (внутри строки).
fn clamp_char_boundary(text: &str, mut offset: usize) -> usize {
    if offset > text.len() {
        offset = text.len();
    }
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Преобразовать текст в допустимое имя переменной.
fn sanitize_identifier(text: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_sep = false;
        } else if ch == '_' {
            out.push('_');
            prev_sep = false;
        } else {
            // Другой символ — отделитель; склеиваем в один подчёркивание.
            if !prev_sep && !out.is_empty() {
                out.push('_');
                prev_sep = true;
            }
        }
    }
    // Убираем хвостовые подчёркивания.
    let out = out.trim_end_matches('_').to_string();
    if out.is_empty() {
        "value".to_string()
    } else if out.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        format!("v_{out}")
    } else {
        out
    }
}
