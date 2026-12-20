//! Логика отладчика: состояние приостановки, переменные, точки останова.
//!
//! Собственное отображение интегрируется в `app.rs`; здесь — данные и
//! простая логика (без зависимостей от egui).
//!
//! **Реальная отладка подключена**: сессии ведёт `python3 -m pdb`
//! (протокол — в `src/pdb.rs`), UI управляет запуском, шагами, точками
//! останова и просмотром переменных.

use std::collections::BTreeMap;

/// Реальная отладка доступна в этой версии (реализована на pdb).
pub const AVAILABLE: bool = true;

/// Сообщение, показываемое в UI, если отладка недоступна
/// (запасной вариант — при `AVAILABLE = false`).
pub const UNAVAILABLE_MESSAGE: &str =
    "Отладка недоступна в этой версии — реальный отладчик ещё не подключён";

/// Состояние отладчика.
#[derive(Clone, Debug, PartialEq)]
pub enum DebugState {
    /// Отладчик не запущен.
    Idle,
    /// Запущен и работает.
    Running,
    /// Приостановлен на точке останова/после шага.
    Paused {
        /// Текущая строка (0-based).
        row: usize,
        /// Текущий файл.
        file: String,
    },
    /// Завершён.
    Finished,
}

impl Default for DebugState {
    fn default() -> Self {
        DebugState::Idle
    }
}

/// Одна переменная во время отладки.
#[derive(Clone, Debug, PartialEq)]
pub struct Variable {
    /// Имя.
    pub name: String,
    /// Значение (представлено как строка).
    pub value: String,
    /// Тип.
    pub type_name: String,
}

/// Точка останова.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakpoint {
    /// Путь файла.
    pub file: String,
    /// Строка.
    pub row: usize,
    /// Включён ли.
    pub enabled: bool,
}

/// Состояние отладчика и данные.
#[derive(Clone, Debug, Default)]
pub struct Debugger {
    /// Текущее состояние.
    pub state: DebugState,
    /// Переменные во время приостановки.
    pub variables: BTreeMap<String, Variable>,
    /// Точки останова.
    pub breakpoints: Vec<Breakpoint>,
}

impl Debugger {
    /// Создать отладчик.
    pub fn new() -> Self {
        Debugger::default()
    }

    /// Установить точку останова.
    pub fn set_breakpoint(&mut self, file: String, row: usize) {
        self.breakpoints.retain(|b| !(b.file == file && b.row == row));
        self.breakpoints.push(Breakpoint {
            file,
            row,
            enabled: true,
        });
    }

    /// Переключить точку останова.
    pub fn toggle_breakpoint(&mut self, file: String, row: usize) {
        if let Some(b) = self
            .breakpoints
            .iter_mut()
            .find(|b| b.file == file && b.row == row)
        {
            b.enabled = !b.enabled;
        } else {
            self.set_breakpoint(file, row);
        }
    }

    /// Добавить/обновить переменную.
    pub fn set_variable(&mut self, name: String, value: String, type_name: String) {
        let var = Variable {
            name: name.clone(),
            value,
            type_name,
        };
        self.variables.insert(name, var);
    }
}
