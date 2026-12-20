//! Логика отладчика: состояние приостановки, переменные, перемещения по
//! точкам останова.
//!
//! Собственное отображение интегрируется в `app.rs`; здесь — данные и
//! простая логика (без зависимостей от egui).
//!
//! **Реальная отладка пока не реализована**: этот модуль описывает только
//! UI-состояние (состояния, переменные, точки останова), но не связан
//! с запуском или паузой процесса. Пока реальная отладка не подключена и
//! не проверена, UI-элементы управления отключены (см. `AVAILABLE`).
//! План подключения реального Python-отладчика — в README.

use std::collections::BTreeMap;

/// Реальная отладка доступна ли в этой версии.
///
/// Пока `false`: логика состояния существует, но не подключена к реальному
/// процессу, поэтому UI не должен позволять запускать/штагировать
/// «отладку» — это вводило бы в заблуждение.
pub const AVAILABLE: bool = false;

/// Сообщение, показываемое в UI, пока отладка недоступна.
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
    /// Сообщение об ошибке (если есть).
    pub message: String,
}

impl Debugger {
    /// Создать отладчик.
    pub fn new() -> Self {
        Debugger::default()
    }

    /// Запустить отладчик (F5).
    pub fn start(&mut self) {
        self.state = DebugState::Running;
        self.message.clear();
    }

    /// Прикоснуться (F10 — step over).
    pub fn step_over(&mut self) {
        self.state = DebugState::Running;
    }

    /// Шаг внутрь (F11).
    pub fn step_into(&mut self) {
        self.state = DebugState::Running;
    }

    /// Шаг из функции (Shift+F11).
    pub fn step_out(&mut self) {
        self.state = DebugState::Running;
    }

    /// Продолжить выполнение (F8).
    pub fn continue_run(&mut self) {
        self.state = DebugState::Running;
    }

    /// Остановить отладчик (Shift+F5).
    pub fn stop(&mut self) {
        self.state = DebugState::Finished;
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

    /// Удалить точку останова.
    pub fn remove_breakpoint(&mut self, file: &str, row: usize) {
        self.breakpoints
            .retain(|b| !(b.file == file && b.row == row));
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

    /// Приостановить на строке (вызывается при достижении точки останова).
    pub fn pause_at(&mut self, file: String, row: usize) {
        self.state = DebugState::Paused { row, file };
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

    /// Текущая строка (если приостановлен).
    pub fn current_row(&self) -> Option<usize> {
        match self.state {
            DebugState::Paused { row, .. } => Some(row),
            _ => None,
        }
    }

    /// Является ли отладчик активным.
    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            DebugState::Running | DebugState::Paused { .. }
        )
    }
}
