//! Разбор диагностик компилятора (cargo/rustc) и языковых серверов.
//!
//! Здесь — чистая логика без egui: из строкового вывода инструментов
//! извлекаются сообщения об ошибках и предупреждениях со строчной
//! локацией. Формат парсинга соответствует стандартному выводу rustc:
//!
//! ```text
//! error[E0308]: mismatched types
//!  --> src/main.rs:10:5
//!   |
//! 10 |     let x: i32 = "hi";
//!   |         ^^^^ expected `i32`, found `&str`
//! ```
//!
//! Поддерживаются `error`, `warning` (с необязательным кодом в скобках)
//! и `note`. Локация берётся из следующей строки `--> файл:строка:столбец`.

/// Серьёзность диагностики.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Ошибка (не пройден compile-time check).
    Error,
    /// Предупреждение.
    Warning,
    /// Пояснение (informational).
    Note,
}

impl Severity {
    /// Краткая подпись для отображения.
    pub fn label(self) -> &'static str {
        match self {
            Severity::Error => "Ошибка",
            Severity::Warning => "Предупреждение",
            Severity::Note => "Замечание",
        }
    }
}

/// Одна диагностика с локацией в файле.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    /// Серьёзность.
    pub severity: Severity,
    /// Сообщение (без кода ошибки, если код есть — в начале).
    pub message: String,
    /// Код ошибки, если инструмент его сообщает (например, `E0308`).
    pub code: Option<String>,
    /// Путь к файлу (относительно корня или абсолютный — как в выводе).
    pub file: String,
    /// Номер строки (1-based; 0, если не определён).
    pub line: usize,
    /// Столбец (1-based; 0, если не определён).
    pub column: usize,
}

impl Diagnostic {
    /// Создать диагностику без локации.
    pub fn new(severity: Severity, message: impl Into<String>) -> Self {
        Diagnostic {
            severity,
            message: message.into(),
            code: None,
            file: String::new(),
            line: 0,
            column: 0,
        }
    }

    /// Создать диагностику с локацией.
    pub fn with_location(
        severity: Severity,
        message: impl Into<String>,
        file: impl Into<String>,
        line: usize,
        column: usize,
    ) -> Self {
        Diagnostic {
            severity,
            message: message.into(),
            code: None,
            file: file.into(),
            line,
            column,
        }
    }

    /// Краткий текст для списка (с файлом и строкой, если есть).
    pub fn summary(&self) -> String {
        if self.line > 0 {
            format!("{}:{} — {}", self.file, self.line, self.message)
        } else {
            format!("{} — {}", self.file, self.message)
        }
    }
}

/// Извлечь код ошибки из начала сообщения вида `error[E0308]: ...`.
fn split_code(line: &str) -> (Option<String>, &str) {
    // Формат: `error[E0308]: сообщение` или `warning: сообщение`.
    if let Some(open) = line.find('[') {
        // Искать `]` начиная с позиции `[`: `str::find` не принимает
        // начальный индекс, поэтому ищем в подстроке и сдвигаем позицию.
        if let Some(close_rel) = line[open..].find(']') {
            let close = open + close_rel;
            let code = line[open + 1..close].to_string();
            let rest = line[close + 1..].trim_start_matches(':').trim_start();
            return (Some(code), rest);
        }
    }
    (None, line)
}

/// Разобрать строку-локацию вида `--> src/main.rs:10:5`.
///
/// Возвращает (файл, строка, столбец); столбец/строка — 0, если отсутствуют.
/// Путь может содержать пробелы и unicode — разбор идёт с конца.
fn parse_location(line: &str) -> Option<(String, usize, usize)> {
    let trimmed = line.trim();
    if !trimmed.starts_with("-->") {
        return None;
    }
    let path_part = trimmed[3..].trim();
    if path_part.is_empty() {
        return None;
    }
    // Разделяем с конца: `:столбец` (необязательно), `:строка` (необязательно).
    let mut parts = path_part.rsplit(':');
    let last = parts.next()?;
    let column: usize = if last.chars().all(|c| c.is_ascii_digit()) && !last.is_empty() {
        last.parse().ok()?
    } else {
        0
    };
    let second = parts.next();
    let line: usize = match second {
        Some(s) if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) => s.parse().ok()?,
        _ => 0,
    };
    let file = parts.collect::<Vec<_>>().join(":");
    if file.is_empty() {
        return None;
    }
    Some((file, line, column))
}

/// Разобрать вывод компилятора/языкового сервера на список диагностик.
///
/// Парсинг проходной: строка с `error`/`warning`/`note` начинает новую
/// диагностику, следующая строка-локация (`--> ...`) к ней привязывается.
/// Лишние строки (коды фрагментов кода, разделители) пропускаются.
pub fn parse_diagnostics(output: &str) -> Vec<Diagnostic> {
    let mut diags: Vec<Diagnostic> = Vec::new();
    let mut current: Option<Diagnostic> = None;

    let flush = |diags: &mut Vec<Diagnostic>, current: &mut Option<Diagnostic>| {
        if let Some(d) = current.take() {
            diags.push(d);
        }
    };

    for raw in output.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // Начало новой диагностики.
        let (severity, rest) = if let Some(rest) = line.strip_prefix("error") {
            (Severity::Error, rest)
        } else if let Some(rest) = line.strip_prefix("warning") {
            (Severity::Warning, rest)
        } else if let Some(rest) = line.strip_prefix("note") {
            (Severity::Note, rest)
        } else {
            // Не начало — проверяем, не локация ли это для текущей.
            if let Some(loc) = parse_location(line) {
                if let Some(d) = current.as_mut() {
                    d.file = loc.0;
                    d.line = loc.1;
                    d.column = loc.2;
                }
            }
            continue;
        };
        // Начали новую диагностику — завершим предыдущую.
        flush(&mut diags, &mut current);
        let (code, message) = split_code(rest);
        let message = message.trim_start_matches(':').trim();
        current = Some(Diagnostic {
            severity,
            message: message.to_string(),
            code,
            file: String::new(),
            line: 0,
            column: 0,
        });
    }
    flush(&mut diags, &mut current);
    diags
}

/// Отфильтровать диагностики, которые имеют локацию (для клика по файлу).
pub fn located(diags: &[Diagnostic]) -> impl Iterator<Item = &Diagnostic> + '_ {
    diags.iter().filter(|d| !d.file.is_empty() && d.line > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_error_with_location() {
        let out = "error[E0308]: mismatched types\n  --> src/main.rs:10:5\n   |";
        let diags = parse_diagnostics(out);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, Severity::Error);
        assert_eq!(diags[0].code.as_deref(), Some("E0308"));
        assert_eq!(diags[0].message, "mismatched types");
        assert_eq!(diags[0].file, "src/main.rs");
        assert_eq!(diags[0].line, 10);
        assert_eq!(diags[0].column, 5);
    }

    #[test]
    fn test_parse_warning_without_code() {
        let out = "warning: unused variable: `x`\n --> src/lib.rs:3:9\n";
        let diags = parse_diagnostics(out);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, Severity::Warning);
        assert_eq!(diags[0].code, None);
        assert_eq!(diags[0].message, "unused variable: `x`");
        assert_eq!(diags[0].file, "src/lib.rs");
        assert_eq!(diags[0].line, 3);
    }

    #[test]
    fn test_parse_multiple_diagnostics() {
        let out = "\
error: cannot find value `foo`
 --> a.rs:1:1
warning: unused
 --> b.rs:2:2
note: this is a note
";
        let diags = parse_diagnostics(out);
        assert_eq!(diags.len(), 3);
        assert_eq!(diags[0].file, "a.rs");
        assert_eq!(diags[0].severity, Severity::Error);
        assert_eq!(diags[1].file, "b.rs");
        assert_eq!(diags[1].severity, Severity::Warning);
        assert_eq!(diags[2].severity, Severity::Note);
        assert_eq!(diags[2].line, 0);
    }

    #[test]
    fn test_parse_no_diagnostics() {
        let out = "   Compiling ruststudio v0.1.0\n    Finished `dev` profile\n";
        let diags = parse_diagnostics(out);
        assert!(diags.is_empty());
    }

    #[test]
    fn test_summary_format() {
        let d = Diagnostic::with_location(
            Severity::Error,
            "mismatched types",
            "src/main.rs",
            10,
            5,
        );
        assert_eq!(d.summary(), "src/main.rs:10 — mismatched types");
        let d2 = Diagnostic::new(Severity::Warning, "no location");
        assert_eq!(d2.summary(), " — no location");
    }
}
