//! Встроенная панель команд: логика работы с введёнными командами.
//!
//! Хранит историю команд, вывод и текущий ввод. Собственное отображение
//! интегрируется в `app.rs`; здесь — только данные и простая логика
//! (без зависимостей от egui).
//!
//! Это **не полноценный терминал**: поддерживается фиксированный набор
//! встроенных команд (`help`, `pwd`, `cd`, `ls`, `cat`, `open`, `clear`)
//! и асинхронный запуск программ через `run`. Полноценный shell
//! (переадресация, фоновые процессы и т.п.) не поддерживается.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Результат выполнения команды панели команд.
#[derive(Clone, Debug)]
pub struct CommandOutput {
    /// Текст вывода.
    pub text: String,
    /// Код возврата (None — успешное выполнение).
    pub exit_code: Option<i32>,
    /// Файл, который нужно открыть в редакторе (команда `open`).
    pub open_file: Option<PathBuf>,
    /// Запрос очистки панели (команда `clear`).
    pub clear: bool,
    /// Новый рабочий каталог (команда `cd`).
    pub cwd: Option<PathBuf>,
    /// Запрос асинхронного запуска программы (команда `run`).
    ///
    /// Сам процесс запускается в рабочем потоке приложения (см. `app.rs`),
    /// чтобы не блокировать интерфейс; вывод показывается поступенно.
    pub start_run: Option<PathBuf>,
}

impl CommandOutput {
    /// Успешный вывод без эффектов.
    pub fn ok(text: String) -> Self {
        CommandOutput {
            text,
            exit_code: None,
            open_file: None,
            clear: false,
            cwd: None,
            start_run: None,
        }
    }

    /// Ошибка с кодом возврата.
    pub fn error(text: String) -> Self {
        CommandOutput {
            text,
            exit_code: Some(1),
            open_file: None,
            clear: false,
            cwd: None,
            start_run: None,
        }
    }

    /// Запрос асинхронного запуска программы.
    pub fn start_run(path: PathBuf) -> Self {
        CommandOutput {
            text: String::new(),
            exit_code: None,
            open_file: None,
            clear: false,
            cwd: None,
            start_run: Some(path),
        }
    }
}

/// Максимальный объём вывода запуска, который хранится в памяти и
/// показывается в интерфейсе (в символах). Большие объёмы обрезаются
/// с отметкой, чтобы панель не разрасталась бесконечно.
pub const MAX_RUN_OUTPUT_CHARS: usize = 100_000;

/// Буфер вывода запущенной программы с лимитом хранения.
#[derive(Clone, Debug, Default)]
pub struct OutputBuffer {
    /// Сохранённый текст вывода.
    text: String,
    /// Накопилась ли обрезка (вывод превысил лимит).
    truncated: bool,
}

impl OutputBuffer {
    /// Создать пустой буфер.
    pub fn new() -> Self {
        OutputBuffer::default()
    }

    /// Добавить кусок вывода, обрезая по лимиту.
    pub fn push_str(&mut self, chunk: &str) {
        if self.text.chars().count() >= MAX_RUN_OUTPUT_CHARS {
            self.truncated = true;
            return;
        }
        let remaining = MAX_RUN_OUTPUT_CHARS - self.text.chars().count();
        if chunk.chars().count() <= remaining {
            self.text.push_str(chunk);
        } else {
            let take: String = chunk.chars().take(remaining).collect();
            self.text.push_str(&take);
            self.truncated = true;
        }
    }

    /// Текст вывода.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Был ли вывод обрезан по лимиту.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }
}

/// Максимальное количество строк вывода для `cat`.
const MAX_CAT_LINES: usize = 500;

/// Одна команда в истории терминала.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// Текст команды.
    pub text: String,
    /// Вывод, созданный командой.
    pub output: String,
    /// Код возврата (None, если не завершён).
    pub exit_code: Option<i32>,
}

/// Состояние встроенного терминала.
#[derive(Clone, Debug, Default)]
pub struct Terminal {
    /// Текущий ввод (строка, редактируемая пользователем).
    pub input: String,
    /// Курсор во входной строке (offset в символах).
    pub cursor: usize,
    /// Рабочий каталог терминала (по умолчанию — корень проекта).
    pub cwd: PathBuf,
    /// История выполненных команд.
    pub history: VecDeque<Command>,
    /// Позиция в истории для навигации стрелками (len = «за будущим концом»).
    pub history_pos: usize,
    /// Размер истории (максимум).
    pub max_history: usize,
    /// Активен ли терминал.
    pub active: bool,
}

impl Terminal {
    /// Создать терминал.
    pub fn new() -> Self {
        Terminal {
            max_history: 500,
            active: false,
            history_pos: 0,
            cwd: PathBuf::new(),
            ..Default::default()
        }
    }

    /// Вставить символ в текущий ввод.
    pub fn insert_char(&mut self, ch: char) {
        let idx = self.cursor.min(self.input.chars().count());
        let mut chars: Vec<char> = self.input.chars().collect();
        chars.insert(idx, ch);
        self.input = chars.into_iter().collect();
        self.cursor = idx + 1;
    }

    /// Удалить символ перед курсором (Backspace).
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut chars: Vec<char> = self.input.chars().collect();
        chars.remove(self.cursor - 1);
        self.input = chars.into_iter().collect();
        self.cursor = self.cursor.saturating_sub(1);
    }

    /// Удалить символ под курсором (Delete).
    pub fn delete(&mut self) {
        let mut chars: Vec<char> = self.input.chars().collect();
        if self.cursor < chars.len() {
            chars.remove(self.cursor);
            self.input = chars.into_iter().collect();
        }
    }

    /// Переместить курсор (левый/правый).
    pub fn move_cursor(&mut self, delta: i64) {
        let max = self.input.chars().count();
        let new = (self.cursor as i64 + delta).clamp(0, max as i64) as usize;
        self.cursor = new;
    }

    /// Вставить текст.
    pub fn insert_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.insert_char(ch);
        }
    }

    /// Добавить команду в историю.
    pub fn push_command(&mut self, text: String, output: String, exit_code: Option<i32>) {
        let cmd = Command {
            text,
            output,
            exit_code,
        };
        self.history.push_back(cmd);
        while self.history.len() > self.max_history {
            self.history.pop_front();
        }
        // Навигация начинается заново с «будущего» конца.
        self.history_pos = self.history.len();
    }

    /// Получить предыдущую команду из истории (интерактивный проход наверх).
    pub fn previous_history(&mut self) -> Option<String> {
        if self.history.is_empty() {
            return None;
        }
        // На самом раннем месте — остаёмся на нём.
        self.history_pos = self.history_pos.saturating_sub(1);
        self.history.get(self.history_pos).map(|c| c.text.clone())
    }

    /// Получить следующую команду в истории (при движении вниз).
    /// Возвращает None, когда достигнут «будущий» конец истории.
    pub fn next_history(&mut self) -> Option<String> {
        if self.history.is_empty() {
            return None;
        }
        if self.history_pos + 1 >= self.history.len() {
            self.history_pos = self.history.len();
            return None;
        }
        self.history_pos += 1;
        self.history.get(self.history_pos).map(|c| c.text.clone())
    }

    /// Очистить терминал.
    pub fn clear(&mut self) {
        self.input.clear();
        self.cursor = 0;
    }

    /// Проверить, пуст ли ввод.
    pub fn input_is_empty(&self) -> bool {
        self.input.trim().is_empty()
    }

    /// Найти команды в истории по подстроке (без учёта регистра).
    /// Возвращает текст найденных команд в порядке обхода истории
    /// (самые новые — в конце).
    pub fn search_history(&self, query: &str) -> Vec<String> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<String> = Vec::new();
        for cmd in &self.history {
            if cmd.text.to_lowercase().contains(&q) && !out.contains(&cmd.text) {
                out.push(cmd.text.clone());
            }
        }
        out
    }

    /// Список подсказок команд по префиксу (без учёта регистра).
    pub fn command_completions(&self, prefix: &str) -> Vec<String> {
        const COMMANDS: &[&str] = &[
            "help", "pwd", "cd", "clear", "ls", "cat", "open", "run",
        ];
        let p = prefix.trim().to_lowercase();
        if p.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<String> = COMMANDS
            .iter()
            .map(|c| c.to_string())
            .filter(|c| c.to_lowercase().starts_with(&p))
            .collect();
        // Добавляем уникальные команды из истории.
        for cmd in &self.history {
            let first = cmd.text.split_whitespace().next().unwrap_or("");
            if !first.is_empty() && first.to_lowercase().starts_with(&p)
                && !out.iter().any(|c| c == first)
            {
                out.push(first.to_string());
            }
        }
        out
    }
}

/// Выбрать интерпретор для запуска файла: `python3` для `.py`,
/// `None` — для остальных (прямой запуск файла).
pub fn interpreter_for(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("py") => Some("python3"),
        _ => None,
    }
}

/// Выполнить команду панели команд относительно рабочего каталога `cwd`.
///
/// Поддерживаемые команды: `help`, `pwd`, `cd <путь>`, `ls [путь]`,
/// `cat <файл>`, `open <файл>`, `clear`. Все пути рассматриваются как
/// относительные к `cwd`; абсолютные пути и попытки выхода за пределы
/// рабочего каталога отклоняются.
///
/// Команда `run <файл>` не выполняет процесс синхронно (это блокировало
/// бы интерфейс): она возвращает запрос асинхронного запуска через
/// [`CommandOutput::start_run`], который приложение выполняет в рабочем
/// потоке с поступенным выводом.
pub fn execute_command(cwd: &Path, input: &str) -> CommandOutput {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return CommandOutput::ok(String::new());
    }
    let mut parts = trimmed.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    match cmd {
        "help" => CommandOutput::ok(
            "Доступные команды:\n  help        — список команд\n  pwd         — текущий каталог\n  cd <путь>   — сменить каталог\n  ls [путь]   — содержимое каталога\n  cat <файл>  — содержимое файла\n  open <файл> — открыть файл в редакторе\n  run <файл>  — запустить файл асинхронно (python3 для .py)\n  clear       — очистить панель команд"
                .to_string(),
        ),
        "pwd" => CommandOutput::ok(cwd.display().to_string()),
        "cd" => {
            let Some(rel) = parts.next() else {
                return CommandOutput::error("cd: не указан каталог".to_string());
            };
            match resolve_under_root(cwd, rel) {
                Ok(path) => {
                    if !path.is_dir() {
                        return CommandOutput::error(format!(
                            "cd: {} не является каталогом",
                            path.display()
                        ));
                    }
                    CommandOutput {
                        text: String::new(),
                        exit_code: None,
                        open_file: None,
                        clear: false,
                        cwd: Some(path),
                        start_run: None,
                    }
                }
                Err(e) => CommandOutput::error(e),
            }
        }
        "clear" => CommandOutput {
            text: String::new(),
            exit_code: None,
            open_file: None,
            clear: true,
            cwd: None,
            start_run: None,
        },
        "ls" => {
            let rel = parts.next().unwrap_or(".");
            match resolve_under_root(cwd, rel) {
                Ok(path) => match std::fs::read_dir(&path) {
                    Ok(entries) => {
                        let mut dirs: Vec<String> = Vec::new();
                        let mut files: Vec<String> = Vec::new();
                        for entry in entries.flatten() {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if entry.path().is_dir() {
                                dirs.push(format!("{name}/"));
                            } else {
                                files.push(name);
                            }
                        }
                        dirs.sort();
                        files.sort();
                        let mut out = dirs.into_iter().chain(files).collect::<Vec<_>>();
                        if out.is_empty() {
                            out.push("(пусто)".to_string());
                        }
                        CommandOutput::ok(out.join("\n"))
                    }
                    Err(e) => CommandOutput::error(format!("ls: {e}")),
                },
                Err(e) => CommandOutput::error(e),
            }
        }
        "cat" => {
            let Some(rel) = parts.next() else {
                return CommandOutput::error("cat: не указан файл".to_string());
            };
            match resolve_under_root(cwd, rel) {
                Ok(path) => match std::fs::read_to_string(&path) {
                    Ok(content) => {
                        let mut lines: Vec<&str> = content.lines().collect();
                        if lines.len() > MAX_CAT_LINES {
                            let skipped = lines.len() - MAX_CAT_LINES;
                            lines = lines.split_off(skipped);
                            return CommandOutput::ok(format!(
                                "... пропущено {skipped} строк ...\n{}",
                                lines.join("\n")
                            ));
                        }
                        CommandOutput::ok(lines.join("\n"))
                    }
                    Err(e) => CommandOutput::error(format!("cat: {e}")),
                },
                Err(e) => CommandOutput::error(e),
            }
        }
        "open" => {
            let Some(rel) = parts.next() else {
                return CommandOutput::error("open: не указан файл".to_string());
            };
            match resolve_under_root(cwd, rel) {
                Ok(path) => {
                    if path.is_file() {
                        CommandOutput {
                            text: format!("Открыто: {}", path.display()),
                            exit_code: None,
                            open_file: Some(path),
                            clear: false,
                            cwd: None,
                            start_run: None,
                        }
                    } else {
                        CommandOutput::error(format!("open: {} не является файлом", path.display()))
                    }
                }
                Err(e) => CommandOutput::error(e),
            }
        }
        "run" => {
            let Some(rel) = parts.next() else {
                return CommandOutput::error("run: не указан файл".to_string());
            };
            match resolve_under_root(cwd, rel) {
                Ok(path) => {
                    if !path.is_file() {
                        return CommandOutput::error(format!("run: {} не является файлом", path.display()));
                    }
                    // Асинхронный запуск: сам процесс запускается в рабочем
                    // потоке приложения (см. app.rs), здесь — только запрос.
                    CommandOutput::start_run(path)
                }
                Err(e) => CommandOutput::error(e),
            }
        }
        other => CommandOutput::error(format!("{other}: команда не найдена (`help` для списка)")),
    }
}

/// Присоединить относительный путь к корню, отклонив абсолютные пути
/// и попытки выхода за пределы корня.
fn resolve_under_root(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(format!("{rel}: абсолютные пути недопустимы"));
    }
    let joined = root.join(p);
    // Для существующих путей проверим, что canonicalize остаётся в корне.
    if let Ok(canon) = std::fs::canonicalize(&joined) {
        let root_canon = std::fs::canonicalize(root)
            .unwrap_or_else(|_| root.to_path_buf());
        if canon.starts_with(&root_canon) {
            return Ok(canon);
        }
        return Err(format!("{rel}: выход за пределы корня проекта"));
    }
    // Несуществующий путь — возвращаем как есть (ошибка будет на уровне
    // чтения/открытия), но без обхода корня через симлинки.
    Ok(joined)
}
