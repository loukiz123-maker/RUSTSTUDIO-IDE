//! Панели: поиск и замена по всему проекту.
//!
//! Реализация поиска/замены с поддержкой regex, регистронезависимого
//! поиска, UTF-8 и пустого запроса. Работает только с `std`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use regex::Regex;

/// Опции поиска.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchOptions {
    /// Игнорировать регистр.
    pub case_insensitive: bool,
    /// Использовать regex.
    pub use_regex: bool,
    /// Заменять целые слова.
    pub whole_word: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            case_insensitive: false,
            use_regex: false,
            whole_word: false,
        }
    }
}

/// Один результат поиска.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    /// Путь файла.
    pub path: PathBuf,
    /// Строка (0-based).
    pub row: usize,
    /// Начало совпадения в строке (byte-offset).
    pub start: usize,
    /// Конец совпадения в строке (byte-offset, исключая).
    pub end: usize,
    /// Текст совпадения.
    pub text: String,
}

/// Панель поиска/замены.
pub struct SearchPanel {
    /// Запрос для поиска.
    pub query: String,
    /// Замена.
    pub replacement: String,
    /// Опции.
    pub options: SearchOptions,
}

impl Default for SearchPanel {
    fn default() -> Self {
        SearchPanel {
            query: String::new(),
            replacement: String::new(),
            options: SearchOptions::default(),
        }
    }
}

impl SearchPanel {
    /// Создать панель поиска.
    pub fn new() -> Self {
        SearchPanel::default()
    }

    /// Построить regex из запроса и опций. Возвращает Err при неверном regex.
    pub fn build_regex(&self) -> Result<Regex, String> {
        let pattern = if self.options.use_regex {
            self.query.clone()
        } else {
            regex::escape(&self.query)
        };
        let mut pat = pattern;
        if self.options.case_insensitive {
            pat = format!("(?i){pat}");
        }
        if self.options.whole_word {
            pat = format!("\\b{pat}\\b");
        }
        Regex::new(&pat).map_err(|e| format!("Неверный regex: {e}"))
    }

    /// Найти все совпадения запроса в одной строке.
    pub fn run_line(&self, line: &str) -> Vec<(usize, usize, String)> {
        if self.query.is_empty() {
            return Vec::new();
        }
        match self.build_regex() {
            Ok(re) => {
                let mut out = Vec::new();
                for m in re.find_iter(line) {
                    out.push((m.start(), m.end(), m.as_str().to_string()));
                }
                out
            }
            Err(_) => Vec::new(),
        }
    }

    /// Найти все совпадения запроса в тексте (строка за строкой).
    /// Возвращает результаты со строковыми индексами.
    pub fn run(&self, text: &str) -> Vec<SearchMatch> {
        if self.query.is_empty() {
            return Vec::new();
        }
        let re = match self.build_regex() {
            Ok(re) => re,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for (row, line) in text.split('\n').enumerate() {
            for m in re.find_iter(line) {
                out.push(SearchMatch {
                    path: PathBuf::new(),
                    row,
                    start: m.start(),
                    end: m.end(),
                    text: m.as_str().to_string(),
                });
            }
        }
        out
    }

    /// Заменить все совпадения в строке.
    pub fn replace_in_line(&self, line: &str) -> String {
        if self.query.is_empty() {
            return line.to_string();
        }
        match self.build_regex() {
            Ok(re) => re.replace_all(line, self.replacement.as_str()).to_string(),
            Err(_) => line.to_string(),
        }
    }

    /// Заменить все совпадения в тексте.
    pub fn replace_in_text(&self, text: &str) -> String {
        if self.query.is_empty() {
            return text.to_string();
        }
        match self.build_regex() {
            Ok(re) => re.replace_all(text, self.replacement.as_str()).to_string(),
            Err(_) => text.to_string(),
        }
    }

    /// Заменить все совпадения по всему проекту (в указанных файлах).
    ///
    /// `root` — корневой каталог проекта. Файлы обходятся рекурсивно,
    /// исключая `target`, `__pycache__`, `node_modules`, `.venv`, `venv`,
    /// `dist`, `build` и скрытые каталоги/файлы. Возвращает
    /// (path, old_text, new_text) для каждого изменённого файла.
    pub fn replace_all_in_project(
        &self,
        root: &Path,
        files: &[PathBuf],
    ) -> std::io::Result<Vec<(PathBuf, String, String)>> {
        let mut changed = Vec::new();
        for file in files {
            if !file.is_file() {
                continue;
            }
            if !is_allowed_file(file) {
                continue;
            }
            let content = match std::fs::read_to_string(file) {
                Ok(c) => c,
                Err(_) => continue,
            };
            if self.query.is_empty() {
                continue;
            }
            let re = match self.build_regex() {
                Ok(re) => re,
                Err(_) => continue,
            };
            let new_content = re.replace_all(&content, self.replacement.as_str()).to_string();
            if new_content != content {
                changed.push((file.clone(), content, new_content));
            }
        }
        // Если не заданы явные файлы — обходим каталог.
        if files.is_empty() {
            for file in walk_files(root) {
                if self.query.is_empty() {
                    continue;
                }
                let content = match std::fs::read_to_string(&file) {
                    Ok(c) => c,
                    Err(_) => continue,
                };
                let re = match self.build_regex() {
                    Ok(re) => re,
                    Err(_) => continue,
                };
                let new_content = re.replace_all(&content, self.replacement.as_str()).to_string();
                if new_content != content {
                    changed.push((file, content, new_content));
                }
            }
        }
        Ok(changed)
    }

    /// Применить замены и записать файлы обратно.
    pub fn apply_replacements(
        &self,
        changes: &[(PathBuf, String, String)],
    ) -> std::io::Result<usize> {
        let mut count = 0usize;
        for (path, _old, new) in changes {
            std::fs::write(path, new)?;
            count += 1;
        }
        Ok(count)
    }
}

/// Найти все текстовые файлы в каталоге рекурсивно, исключая
/// сборочные и виртуальные каталоги.
pub fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = HashSet::new();
    while let Some(dir) = stack.pop() {
        if !visited.insert(dir.clone()) {
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                if is_excluded_dir(&name) {
                    continue;
                }
                stack.push(path);
            } else if path.is_file() && is_allowed_file(&path) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Проверить, исключается ли каталог.
fn is_excluded_dir(name: &str) -> bool {
    matches!(
        name,
        "target" | "__pycache__" | "node_modules" | ".venv" | "venv" | "dist" | "build" | ".git"
    )
}

/// Проверить, допустим ли файл для обработки (по расширению).
fn is_allowed_file(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => matches!(
            ext,
            "py" | "rs" | "toml" | "md" | "txt" | "json" | "js" | "ts" | "c" | "cpp" | "h"
                | "hpp" | "css" | "html"
        ),
        None => false,
    }
}

/// Найти все совпадения запроса по проекту (без замены).
pub fn search_project(panel: &SearchPanel, root: &Path) -> Vec<SearchMatch> {
    let mut out = Vec::new();
    if panel.query.is_empty() {
        return out;
    }
    for file in walk_files(root) {
        let content = match std::fs::read_to_string(&file) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let re = match panel.build_regex() {
            Ok(re) => re,
            Err(_) => continue,
        };
        for (row, line) in content.split('\n').enumerate() {
            for m in re.find_iter(line) {
                out.push(SearchMatch {
                    path: file.clone(),
                    row,
                    start: m.start(),
                    end: m.end(),
                    text: m.as_str().to_string(),
                });
            }
        }
    }
    out
}
