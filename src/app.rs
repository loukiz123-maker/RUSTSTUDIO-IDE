//! Главное приложение RustStudio на eframe/egui.
//!
//! Собирает все панели: меню, обозреватель файлов, редактор с подсветкой,
//! хлебные крошки, миникарту, панель поиска/замены, панель команд,
//! панель отладки и строку состояния. Горячие клавиши обрабатываются
//! здесь. Запуск программ выполняется асинхронно (см. `start_run`),
//! отладка реализована на pdb (см. `start_debug_session`).

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;
use eframe::Frame;

use crate::debugger::{DebugState, Debugger};
use crate::document::Document;
use crate::editor::{self, EditorState};
use crate::filetree::{filter_files_by_name, FileTree};
use crate::git_status;
use crate::panels::SearchPanel;
use crate::pyintel;
use crate::terminal::Terminal;
use crate::terminal_pty::PtyTerminal;
use crate::theme::Theme;

/// Высота строки в редакторе (шрифт 14pt, моноширинный).
const ROW_HEIGHT: f32 = 18.0;

/// Реальная отладка доступна ли в этой версии.
///
/// Обёртка над константой `debugger::AVAILABLE` (не const, чтобы
/// условия в UI не сводились к недостижимому коду на этапе компиляции).
fn debugger_available() -> bool {
    crate::debugger::AVAILABLE
}

/// Подпись типа Cargo-цели для отображения в диалоге выбора цели.
fn other_kind_label(kind: &crate::cargo_build::TargetKind) -> &'static str {
    match kind {
        crate::cargo_build::TargetKind::Bin => "бинарник",
        crate::cargo_build::TargetKind::Lib => "библиотека",
        crate::cargo_build::TargetKind::Example => "пример",
        crate::cargo_build::TargetKind::Test => "тест",
        crate::cargo_build::TargetKind::Bench => "бенч",
        crate::cargo_build::TargetKind::Other(_) => "цель",
    }
}

/// Вычислить character-index под указателем мыши в тексте TextEdit.
fn char_index_at_pointer(out: &egui::widgets::text_edit::TextEditOutput, mouse: egui::Pos2) -> Option<usize> {
    if out.galley.rows.is_empty() {
        return None;
    }
    let row_h = out
        .galley
        .rows
        .first()
        .map(|r| r.row.height())
        .unwrap_or(ROW_HEIGHT);
    let rel_y = mouse.y - out.galley_pos.y;
    let mut row_idx = (rel_y / row_h).max(0.0) as usize;
    row_idx = row_idx.min(out.galley.rows.len() - 1);
    let placed = &out.galley.rows[row_idx];
    let rel_x = (mouse.x - (out.galley_pos.x + placed.pos.x)).max(0.0);
    let in_row = placed.row.char_at(rel_x);
    let mut char_idx = in_row;
    for r in &out.galley.rows[..row_idx] {
        char_idx += r.row.char_count_including_newline();
    }
    Some(char_idx)
}

/// Состояние приложения.
pub struct RustStudioApp {
    /// Открытые документы.
    documents: Vec<Document>,
    /// Индекс активного документа.
    active: usize,
    /// Дерево файлов проекта.
    file_tree: FileTree,
    /// Корневой каталог проекта.
    root: PathBuf,
    /// Панель поиска/замены.
    search_panel: SearchPanel,
    /// Встроенная панель команд.
    terminal: Terminal,
    /// Полноценный терминал: реальный shell в PTY (Этап 3).
    /// `None`, пока пользователь не включил режим shell.
    pty: Option<PtyTerminal>,
    /// Включен ли режим shell (PTY) в панели терминала.
    pty_mode: bool,
    /// Транскрипт вывода PTY-терминала (накопленный, с лимитом).
    pty_transcript: crate::terminal::OutputBuffer,
    /// Отладчик (реальная сессия pdb, см. `debugger::AVAILABLE`).
    debugger: Debugger,
    /// Открыт диалог «Сохранить как…».
    save_as_dialog: Option<SaveAsDialog>,
    /// Асинхронные запуски программ (терминальная команда `run` и
    /// кнопка «Запустить»).
    runs: Vec<RunJob>,
    /// Активная сессия отладки (pdb).
    debug_job: Option<DebugJob>,
    /// Тема.
    theme: Theme,
    /// Состояние редактора.
    editor_state: EditorState,
    /// История сообщений (строка состояния).
    status_messages: VecDeque<String>,
    /// Показывать ли панель поиска.
    show_search: bool,
    /// Показывать ли терминал.
    show_terminal: bool,
    /// Активная вкладка нижней панели: команды или вывод.
    bottom_tab: BottomTab,
    /// Режим поиска по истории команд терминала (Ctrl+R).
    terminal_search: bool,
    /// Запрос в режиме поиска истории.
    terminal_search_query: String,
    /// Выбранный элемент в результатах поиска истории.
    terminal_search_index: usize,
    /// Блочное выделение строк истории терминала (Alt+перетаскивание).
    terminal_sel: Option<(usize, usize)>,
    /// Якорь перетаскивания для блочного выделения терминала.
    terminal_sel_anchor: Option<usize>,
    /// Показывать ли панель отладки.
    show_debugger: bool,
    /// Состояние автодополнения (пока открыто).
    completion_open: bool,
    /// Выбранный индекс автодополнения.
    completion_selected: usize,
    /// Показывать ли панель символов.
    show_symbols: bool,
    /// Фильтр по названию символа в панели символов.
    symbols_filter: String,
    /// Открыто окно «Перейти к строке».
    show_goto: bool,
    /// Открыто окно быстрого открытия символа (Ctrl+Shift+O).
    show_symbol_picker: bool,
    /// Открыто окно переименовывания символа (F2).
    show_rename: bool,
    /// Ввод нового имени в окне переименовывания.
    rename_value: String,
    /// Индекс вкладки, закрывание которой требует подтверждения.
    pending_close: Option<usize>,
    /// Требуется подтверждение проектной замены «Заменить все по
    /// проекту» (перезаписываются файлы на диске — чтобы не потерять
    /// данные без явного подтверждения).
    confirm_replace_all: bool,
    /// Элемент, удаление которого требует подтверждения (деструктивная
    /// операция — чтобы не потерять пользовательские файлы случайно).
    confirm_delete: Option<PathBuf>,
    /// Включить ли перенос строк в редакторе.
    word_wrap: bool,
    /// Размер шрифта редактора (масштаб Ctrl+= / Ctrl+-).
    font_size: f32,
    /// Масштаб интерфейса (множитель для шрифтов меню, панелей, кнопок).
    /// 1.0 — стандартный размер; применяется к шрифтам всего UI, а не
    /// только редактора (в отличие от `font_size`).
    ui_scale: f32,
    /// Профиль сборки Cargo: «Debug» или «Release».
    build_profile: String,
    /// Выбранный пакет Cargo (настройка; пусто — весь workspace).
    cargo_package: Option<String>,
    /// Выбранный бинарник пакета (настройка; `--bin`).
    cargo_bin: Option<String>,
    /// Выбирать библиотеку пакета (настройка; `--lib`).
    cargo_lib: bool,
    /// Аргументы запуска артефакта (настройка).
    cargo_run_args: String,
    /// Рабочая папка запуска артефакта (настройка; пусто — корень проекта).
    cargo_run_cwd: String,
    /// Разобранный Cargo-workspace (обнаруживается при открытии проекта).
    cargo_workspace: Option<crate::cargo_build::CargoWorkspace>,
    /// Выбранная Cargo-цель (workspace, пакет, бинарник или библиотека).
    cargo_selection: crate::cargo_build::CargoSelection,
    /// Ошибка определения workspace (если `cargo metadata` не сошёлся).
    cargo_detect_error: Option<String>,
    /// Приём результата фонового определения workspace.
    cargo_detect_rx:
        Option<std::sync::mpsc::Receiver<Result<crate::cargo_build::CargoWorkspace, String>>>,
    /// Открыт диалог выбора Cargo-цели.
    show_cargo_target_dialog: bool,
    /// Открыто окно подтверждения очистки target/.
    show_cargo_clean_confirm: bool,
    /// Открыто окно параметров запуска артефакта.
    show_run_settings_dialog: bool,
    /// Выполняется сборка/очистка Cargo (параллельные сборки запрещены).
    cargo_build_active: bool,
    /// Путь к артефакту последней успешной сборки (из сообщений Cargo).
    last_artifact: Option<std::path::PathBuf>,
    /// Требуется запустить артефакт после завершения сборки.
    pending_run_after_build: bool,
    /// Требуется выполнить сборку после завершения очистки (пересборка).
    pending_rebuild_after_clean: bool,
    /// Диагностики последней сборки/проверки (для панели «Проблемы»).
    diagnostics: Vec<crate::diagnostics::Diagnostic>,
    /// Выбранный в обозревателе путь (для удаления/переименования).
    selected_path: Option<std::path::PathBuf>,
    /// Запрос создания/переименования (окно ввода пути).
    explorer_prompt: Option<ExplorerPrompt>,
    /// Результаты последнего поиска (для панели с кликом-переходом).
    search_results: Vec<crate::panels::SearchMatch>,
    /// Строка (0-based) в миникарте, с которой началось перетаскивание —
    /// аккурат для выделения диапазона строк мышью.
    minimap_anchor: Option<usize>,
    /// Поиск по всему проекту (в противном случае — по активному файлу).
    search_project_mode: bool,
    /// Открыто окно быстрого открытия файлов (Ctrl+P).
    show_quick_open: bool,
    /// История открытых файлов (для быстрого открытия).
    recent_files: Vec<PathBuf>,
    /// История открытых проектов (корневых каталогов) — для стартового
    /// экрана и меню «Открыть проект».
    recent_projects: Vec<PathBuf>,
    /// Диалог «Открыть проект» (встроенный выбор каталога).
    open_project_dialog: Option<OpenProjectDialog>,
    /// Открыто окно выбора профиля сборки (Debug / Release).
    show_profile_dialog: bool,
    /// История навигации по открытым документам (для Alt+←/→).
    /// Хранит пути документов — устойчива к смещению индексов при
    /// закрытии вкладок.
    nav_history: Vec<PathBuf>,
    /// Позиция в истории навигации (len — «за будущим концом»).
    nav_pos: usize,
    /// Текущий запрос в окне быстрого открытия.
    quick_open_query: String,
    /// Номер страницы в окне быстрого открытия.
    quick_open_page: usize,
    /// Выбранная строка в окне быстрого открытия.
    quick_open_index: usize,
    /// Открыта палитра команд (Ctrl+Shift+P).
    show_palette: bool,
    /// Запрос в палитре команд.
    palette_query: String,
    /// Выбранная команда в палитре.
    palette_index: usize,
    /// Закладки строк (файл, строка, подпись).
    bookmarks: Vec<Bookmark>,
    /// Показ панели закладок.
    show_bookmarks: bool,
    /// Фильтр закладок (поиск по тексту).
    bookmarks_filter: String,
    /// Показ панели задач (TODO/FIXME в открытых файлах).
    show_tasks: bool,
    /// Фильтр задач (поиск по тексту задач).
    tasks_filter: String,
    /// Путь для окна «Свойства» (если открыто).
    properties_path: Option<PathBuf>,
    /// Включено автосохранение несохранённых файлов.
    autosave: bool,
    /// Включены авто-отступы при вводе новой строки.
    auto_indent: bool,
    /// Включена подсветка парных скобок.
    bracket_highlight: bool,
    /// Включена подсветка всех совпадений слова под курсором.
    word_highlight_enabled: bool,
    /// Включена подсветка пробелов в конце строки (trailing whitespace).
    trailing_ws_highlight: bool,
    /// Отображается ли миникарта (справа от редактора).
    show_minimap: bool,
    /// Отображается ли левая панель-обозреватель.
    show_explorer: bool,
    /// Подсвечивается ли строка курсора в редакторе и миникарте.
    cursor_line_highlight: bool,
    /// Отображаются ли хлебные крошки над редактором.
    show_breadcrumbs: bool,
    /// Открыто ли окно «Свойства» (только при активном пути).
    show_properties: bool,
    /// Включено автозакрытие скобок при вводе открывающих символов.
    auto_close_brackets: bool,
    /// Синхронная прокрутка панели сплита с основной панелью.
    sync_split_scroll: bool,
    /// Отображаются ли Git-статусы файлов в обозревателе.
    show_git_status: bool,
    /// Подсвечивается ли диапазон выделения в миникарте.
    minimap_selection_highlight: bool,
    /// Подсвечивается ли полоса видимого диапазона в миникарте.
    minimap_viewport_highlight: bool,
    /// Отображаются ли скрытые файлы (начиная с «.») в обозревателе.
    show_hidden: bool,
    /// Форматировать документ перед сохранением.
    format_on_save: bool,
    /// Авто-прокрутка терминала к новым строкам.
    terminal_autoscroll: bool,
    /// Отображаются ли номера строк в гуттере.
    show_line_numbers: bool,
    /// Подсветка синтаксиса в редакторе.
    syntax_highlight: bool,
    /// Отображаются ли маркеры своппа в гуттере.
    show_fold_markers: bool,
    /// Отображаются ли маркеры закладок в гуттере.
    show_bookmark_markers: bool,
    /// Счётчик кадров (для периодической авто-сохранения).
    frame_counter: u64,
    /// Фильтр по имени в обозревателе.
    explorer_filter: String,
    /// Фокус навигации в обозревателе (путь компонент имён, или None).
    explorer_focus: Option<Vec<String>>,
    /// Текущий Git-статус файлов (path -> статус: M/U/A/D/...).
    git_status: std::collections::HashMap<PathBuf, String>,
    /// Включен ли режим разделённого редактора (сплит).
    split_active: bool,
    /// Индекс документа в правой панели сплита.
    split_doc: usize,
    /// Состояние редактора правой панели сплита.
    split_editor_state: EditorState,
    /// Отношение ширины левой панели сплита (0.0..1.0).
    split_ratio: f32,
    /// Ориентация сплита: true — вертикальный (панели сверху/снизу),
    /// false — горизонтальный (панели слева/справа, по умолчанию).
    split_vertical: bool,
    /// Токен-runtime для языковых серверов LSP (этап 2 roadmap).
    lsp_rt: tokio::runtime::Runtime,
    /// Запущенные языковые серверы (по типу: rust-analyzer / pyright).
    /// Критикенное состояние — задачи, spawn'нутые на `lsp_rt`,
    /// обращаются к нему через mutex (операции с map быстрые,
    /// поэтому подходит std Mutex).
    lsp_servers: std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<crate::lsp::ServerKind, std::sync::Arc<crate::lsp::LanguageServer>>,
        >,
    >,
    /// Получить результат асинхронного запроса автодополнения.
    lsp_completion_rx:
        Option<std::sync::mpsc::Receiver<Result<Vec<crate::lsp::CompletionItem>, String>>>,
    /// Последние автодополнения от LSP-сервера (для всплывающего окна).
    lsp_completion: Option<Vec<crate::lsp::CompletionItem>>,
    /// Запрос автодополнения ожидает ответа сервера.
    lsp_completion_pending: bool,
    /// Диагностики от языковых серверов (для статус-бара/панели проблем).
    lsp_diagnostics: Vec<crate::lsp::LspDiagnostic>,
    /// Последняя ошибка/состояние сервера (для статус-бара).
    lsp_status_msg: Option<String>,
}

/// Вкладка нижней панели: встроенная панель команд, панель вывода
/// запущенных программ или панель диагностик (проблем).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    /// Встроенная панель команд (история + ввод, не полноценный терминал).
    Commands,
    /// Панель вывода запущенных программ.
    Output,
    /// Панель диагностик (ошибки/предупреждения последней сборки).
    Problems,
}

/// Команда палитры команд (Ctrl+Shift+P).
#[derive(Clone, Copy, PartialEq, Eq)]
enum PaletteCommand {
    OpenFile,
    Save,
    SaveAll,
    SaveAs,
    NewFile,
    NewDir,
    Rename,
    Delete,
    Find,
    Replace,
    GotoLine,
    Symbols,
    QuickOpen,
    ToggleTheme,
    ToggleWrap,
    RefreshTree,
    ClearTerminal,
    ToggleSplit,
    ToggleTasks,
    FormatDocument,
}

impl PaletteCommand {
    /// Человекочитаемое имя команды.
    fn label(self) -> &'static str {
        match self {
            PaletteCommand::OpenFile => "Открыть файл (Ctrl+P)",
            PaletteCommand::Save => "Сохранить файл (Ctrl+S)",
            PaletteCommand::SaveAll => "Сохранить все файлы (Ctrl+Alt+S)",
            PaletteCommand::SaveAs => "Сохранить файл как… (Ctrl+Shift+S)",
            PaletteCommand::NewFile => "Создать новый файл",
            PaletteCommand::NewDir => "Создать новый каталог",
            PaletteCommand::Rename => "Переименовать выбранный элемент",
            PaletteCommand::Delete => "Удалить выбранный элемент",
            PaletteCommand::Find => "Поиск (Ctrl+F)",
            PaletteCommand::Replace => "Замена (Ctrl+H)",
            PaletteCommand::GotoLine => "Перейти к строке (Ctrl+G)",
            PaletteCommand::Symbols => "Панель символов",
            PaletteCommand::QuickOpen => "Быстрое открытие файла (Ctrl+P)",
            PaletteCommand::ToggleTheme => "Переключить тему",
            PaletteCommand::ToggleWrap => "Перенести строки / не переносить",
            PaletteCommand::RefreshTree => "Обновить обозреватель",
            PaletteCommand::ClearTerminal => "Очистить историю команд",
            PaletteCommand::ToggleSplit => "Переключить сплит-редактор",
            PaletteCommand::ToggleTasks => "Переключить панель задач",
            PaletteCommand::FormatDocument => "Форматировать документ (Ctrl+Shift+F)",
        }
    }
}

/// Действие контекстного меню обозревателя.
#[derive(Clone, Copy)]
enum ExplorerMenuAction {
    Open,
    CopyPath,
    Rename,
    Delete,
    Properties,
    OpenInTerminal,
}

/// Действие навигации стрелками в обозревателе.
#[derive(Clone, Copy)]
enum ExplorerNavAction {
    Activate,
    Collapse,
    Expand,
}

/// Действие контекстного меню редактора.
#[derive(Clone, Copy)]
enum EditorMenuAction {
    Undo,
    Redo,
    Copy,
    Cut,
    SelectAll,
}

/// Закладка (маркер) строки в файле.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    /// Путь файла.
    pub path: PathBuf,
    /// Номер строки (начиная с 1).
    pub row: usize,
    /// Пользовательская подпись (может быть пустой).
    pub label: String,
}

/// Сохранённые настройки приложения (в ~/.ruststudio/settings.json).
#[derive(Clone)]
/// Настройки приложения: сохраняются в `~/.ruststudio/settings.json`.
///
/// Производится serde-сериализация: все поля имеют дефолты
/// (`#[serde(default)]`), поэтому старый формат файла настроек
/// (без новых полей) читается без потери данных — это миграция
/// без разрушения существующих установок.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Если `true` — светлая тема.
    pub light_theme: bool,
    /// Размер шрифта редактора.
    pub font_size: f32,
    /// Масштаб интерфейса (шрифты меню, панелей, кнопок).
    pub ui_scale: f32,
    /// Перенос строк.
    pub word_wrap: bool,
    /// Недавние проекты (корневые каталоги) для стартового экрана.
    pub recent_projects: Vec<String>,
    /// Показывать панель-обозреватель.
    pub show_explorer: bool,
    /// Показывать миникарту.
    pub show_minimap: bool,
    /// Показывать панель символов.
    pub show_symbols: bool,
    /// Показывать панель закладок.
    pub show_bookmarks: bool,
    /// Показывать панель задач (TODO/FIXME).
    pub show_tasks: bool,
    /// Показывать панель команд/вывода.
    pub show_terminal: bool,
    /// Показывать панель отладки.
    pub show_debugger: bool,
    /// Показывать хлебные крошки.
    pub show_breadcrumbs: bool,
    /// Показывать панель поиска.
    pub show_search: bool,
    /// Показывать Git-статусы в обозревателе.
    pub show_git_status: bool,
    /// Синхронная прокрутка сплита.
    pub sync_split_scroll: bool,
    /// Режим сплита включён.
    pub split_active: bool,
    /// Отношение ширины левой панели сплита.
    pub split_ratio: f32,
    /// Ориентация сплита: true — вертикальный.
    pub split_vertical: bool,
    /// Автосохранение.
    pub autosave: bool,
    /// Авто-отступы.
    pub auto_indent: bool,
    /// Автозакрытие скобок.
    pub auto_close_brackets: bool,
    /// Подсветка парных скобок.
    pub bracket_highlight: bool,
    /// Подсветка слова под курсором.
    pub word_highlight_enabled: bool,
    /// Подсветка пробелов в конце строки.
    pub trailing_ws_highlight: bool,
    /// Подсветка синтаксиса.
    pub syntax_highlight: bool,
    /// Подсветка строки курсора.
    pub cursor_line_highlight: bool,
    /// Номерация строк.
    pub show_line_numbers: bool,
    /// Маркеры свопов.
    pub show_fold_markers: bool,
    /// Маркеры закладок.
    pub show_bookmark_markers: bool,
    /// Показывать скрытые файлы.
    pub show_hidden: bool,
    /// Форматирование при сохранении.
    pub format_on_save: bool,
    /// Автоскролл терминала.
    pub terminal_autoscroll: bool,
    /// Подсветка выделения в миникарте.
    pub minimap_selection_highlight: bool,
    /// Подсветка видимого диапазона в миникарте.
    pub minimap_viewport_highlight: bool,
    /// Профиль сборки Cargo: «Debug» или «Release».
    pub build_profile: String,
    /// Выбранный пакет Cargo (пусто — весь workspace).
    pub cargo_package: Option<String>,
    /// Выбранный бинарник пакета (`--bin`), пусто — без уточнения.
    pub cargo_bin: Option<String>,
    /// Выбирать библиотеку пакета (`--lib`).
    pub cargo_lib: bool,
    /// Аргументы запуска артефакта (разделены пробелами, кавычки поддержаны).
    pub cargo_run_args: String,
    /// Рабочая папка запуска артефакта (пусто — корень проекта).
    pub cargo_run_cwd: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            light_theme: false,
            font_size: 14.0,
            ui_scale: 1.0,
            word_wrap: false,
            recent_projects: Vec::new(),
            show_explorer: true,
            show_minimap: true,
            show_symbols: true,
            show_bookmarks: false,
            show_tasks: true,
            show_terminal: false,
            show_debugger: false,
            show_breadcrumbs: true,
            show_search: false,
            show_git_status: true,
            sync_split_scroll: true,
            split_active: false,
            split_ratio: 0.5,
            split_vertical: false,
            autosave: false,
            auto_indent: true,
            auto_close_brackets: true,
            bracket_highlight: true,
            word_highlight_enabled: true,
            trailing_ws_highlight: true,
            syntax_highlight: true,
            cursor_line_highlight: true,
            show_line_numbers: true,
            show_fold_markers: true,
            show_bookmark_markers: true,
            show_hidden: false,
            format_on_save: false,
            terminal_autoscroll: true,
            minimap_selection_highlight: true,
            minimap_viewport_highlight: true,
            build_profile: "Debug".to_string(),
            cargo_package: None,
            cargo_bin: None,
            cargo_lib: false,
            cargo_run_args: String::new(),
            cargo_run_cwd: String::new(),
        }
    }
}

/// Запрос операции над файлом/каталогом в обозревателе.
#[derive(Clone)]
pub struct ExplorerPrompt {
    /// Заголовок окна.
    pub title: String,
    /// Предварительно заполненное значение.
    pub initial: String,
    /// Базовый каталог (для создания) или родительский каталог.
    pub base: std::path::PathBuf,
    /// Вид операции.
    pub action: ExplorerAction,
}

/// Вид операции обозревателя.
#[derive(Clone)]
pub enum ExplorerAction {
    /// Создать файл.
    NewFile,
    /// Создать каталог.
    NewDir,
    /// Переименовать.
    Rename,
}

/// Состояние диалога «Сохранить как…».
#[derive(Clone)]
pub struct SaveAsDialog {
    /// Каталог, в котором сейчас выбирается место сохранения.
    pub dir: PathBuf,
    /// Введённое имя файла.
    pub name: String,
    /// Сообщение (ошибка или подсказка).
    pub status: String,
    /// Требуется ли подтверждение перезаписи существующего файла.
    pub confirming: bool,
}

/// Диалог «Открыть проект» — встроенный выбор каталога (без внешних
/// диалогов файлов): ввод пути, обход каталогов и создание каталога
/// для нового проекта.
pub struct OpenProjectDialog {
    /// Введённый путь (может быть несуществующим — при создании).
    pub path: String,
    /// Создавать каталог, если он не существует (режим «новый проект»).
    pub create: bool,
    /// Сообщение (ошибка или подсказка).
    pub status: String,
}

/// Асинхронный запуск программы.
///
/// Процесс живёт в рабочем потоке; его вывод поступает по каналу и
/// накапливается в буфере с лимитом. Управление процессом (останов)
/// доступно из UI через [`RustStudioApp::stop_run`].
pub struct RunJob {
    /// Текст команды для отображения (например, `run demo/main.py`).
    pub command_line: String,
    /// Процесс (запуск и останов — из UI-потока).
    pub child: std::process::Child,
    /// Приём вывода (stdout+stderr) от воркер-потоков процесса.
    pub rx: std::sync::mpsc::Receiver<String>,
    /// Буфер вывода с лимитом.
    pub output: crate::terminal::OutputBuffer,
    /// Код возврата (None, пока процесс ещё идёт).
    pub exit_code: Option<i32>,
    /// Завершился ли процесс.
    pub finished: bool,
    /// Остановлен ли процесс кнопкой «Стоп».
    pub stopped: bool,
    /// Обработаны ли вывод и последствия для Cargo (диагностики,
    /// артефакты, цепочки) — чтобы завершенный cargo-запуск
    /// обрабатывался один раз, а не каждый кадр.
    pub cargo_handled: bool,
}

/// Сессия отладки Python (`python3 -m pdb`).
///
/// Процесс отладчика живёт в рабочем потоке: вывод поступает в UI по
/// каналу, команды (шаги, точки останова, переменные) отправляются
/// через stdin. Приглашение `(Pdb)` в выводе означает приостановку —
/// тогда фиксируется строка и запрашиваются переменные.
pub struct DebugJob {
    /// Процесс `python3 -m pdb <файл>`.
    pub child: std::process::Child,
    /// stdin процесса для отправки команд pdb.
    pub stdin: Option<std::process::ChildStdin>,
    /// Приём вывода (stdout+stderr) от воркер-потоков процесса.
    pub rx: std::sync::mpsc::Receiver<String>,
    /// Буфер вывода с лимитом.
    pub output: crate::terminal::OutputBuffer,
    /// Ждём ли приостановку (отправлена команда выполнения/шага).
    pub awaiting_pause: bool,
    /// С какого объёма вывода сканировать новое приглашение.
    pub scan_from: usize,
    /// До какого объёма вывода уже собраны переменные (для `p locals()`).
    pub locals_scanned: usize,
    /// Завершилась ли сессия.
    pub finished: bool,
    /// Код возврата процесса.
    pub exit_code: Option<i32>,
}

impl RustStudioApp {
    /// Создать приложение.
    pub fn new(root: impl Into<PathBuf>, files: Vec<PathBuf>) -> Self {
        let root = root.into();
        let settings = Self::load_settings();
        let theme = if settings.light_theme {
            crate::theme::light_theme()
        } else {
            Theme::default()
        };
        let mut app = RustStudioApp {
            documents: Vec::new(),
            active: 0,
            file_tree: FileTree::build(&root),
            root,
            search_panel: SearchPanel::new(),
            terminal: Terminal::new(),
            pty: None,
            pty_mode: false,
            pty_transcript: crate::terminal::OutputBuffer::new(),
            debugger: Debugger::new(),
            save_as_dialog: None,
            runs: Vec::new(),
            debug_job: None,
            theme,
            editor_state: EditorState::default(),
            status_messages: VecDeque::new(),
            show_search: settings.show_search,
            show_terminal: settings.show_terminal,
            bottom_tab: BottomTab::Commands,
            terminal_search: false,
            terminal_search_query: String::new(),
            terminal_search_index: 0,
            terminal_sel: None,
            terminal_sel_anchor: None,
            show_debugger: settings.show_debugger,
            completion_open: false,
            completion_selected: 0,
            show_symbols: settings.show_symbols,
            symbols_filter: String::new(),
            show_goto: false,
            show_symbol_picker: false,
            show_rename: false,
            rename_value: String::new(),
            pending_close: None,
            confirm_replace_all: false,
            confirm_delete: None,
            word_wrap: settings.word_wrap,
            font_size: settings.font_size,
            ui_scale: settings.ui_scale.clamp(0.8, 1.6),
            selected_path: None,
            explorer_prompt: None,
            search_results: Vec::new(),
            minimap_anchor: None,
            search_project_mode: false,
            show_quick_open: false,
            recent_files: Vec::new(),
            nav_history: Vec::new(),
            nav_pos: 0,
            quick_open_query: String::new(),
            quick_open_page: 0,
            quick_open_index: 0,
            show_palette: false,
            palette_query: String::new(),
            palette_index: 0,
            bookmarks: Vec::new(),
            show_bookmarks: settings.show_bookmarks,
            bookmarks_filter: String::new(),
            show_tasks: settings.show_tasks,
            tasks_filter: String::new(),
            properties_path: None,
            autosave: settings.autosave,
            auto_indent: settings.auto_indent,
            bracket_highlight: settings.bracket_highlight,
            word_highlight_enabled: settings.word_highlight_enabled,
            trailing_ws_highlight: settings.trailing_ws_highlight,
            show_minimap: settings.show_minimap,
            show_explorer: settings.show_explorer,
            open_project_dialog: None,
            show_profile_dialog: false,
            recent_projects: settings
                .recent_projects
                .iter()
                .map(|s| PathBuf::from(s))
                .collect(),
            cursor_line_highlight: settings.cursor_line_highlight,
            show_breadcrumbs: settings.show_breadcrumbs,
            show_properties: false,
            auto_close_brackets: settings.auto_close_brackets,
            sync_split_scroll: settings.sync_split_scroll,
            show_git_status: settings.show_git_status,
            minimap_selection_highlight: settings.minimap_selection_highlight,
            minimap_viewport_highlight: settings.minimap_viewport_highlight,
            build_profile: settings.build_profile.clone(),
            cargo_package: settings.cargo_package.clone(),
            cargo_bin: settings.cargo_bin.clone(),
            cargo_lib: settings.cargo_lib,
            cargo_run_args: settings.cargo_run_args.clone(),
            cargo_run_cwd: settings.cargo_run_cwd.clone(),
            cargo_workspace: None,
            cargo_selection: crate::cargo_build::CargoSelection::Workspace,
            cargo_detect_error: None,
            cargo_detect_rx: None,
            show_cargo_target_dialog: false,
            show_cargo_clean_confirm: false,
            show_run_settings_dialog: false,
            cargo_build_active: false,
            last_artifact: None,
            pending_run_after_build: false,
            pending_rebuild_after_clean: false,
            diagnostics: Vec::new(),
            show_hidden: settings.show_hidden,
            format_on_save: settings.format_on_save,
            terminal_autoscroll: settings.terminal_autoscroll,
            show_line_numbers: settings.show_line_numbers,
            syntax_highlight: settings.syntax_highlight,
            show_fold_markers: settings.show_fold_markers,
            show_bookmark_markers: settings.show_bookmark_markers,
            frame_counter: 0,
            explorer_filter: String::new(),
            explorer_focus: None,
            git_status: std::collections::HashMap::new(),
            split_active: settings.split_active,
            split_doc: 0,
            split_editor_state: EditorState::default(),
            split_ratio: settings.split_ratio,
            split_vertical: settings.split_vertical,
            // LSP-этап: runtime для языковых серверов. Создаётся один раз
            // при старте приложения; серверы запускаются в нём лениво.
            lsp_rt: tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("не удалось создать runtime языковых серверов"),
            lsp_servers: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            lsp_completion_rx: None,
            lsp_completion: None,
            lsp_completion_pending: false,
            lsp_diagnostics: Vec::new(),
            lsp_status_msg: None,
        };
        // Открыть переданные файлы.
        for file in files {
            if let Err(e) = app.open_file(&file) {
                app.push_status(format!("Ошибка открытия {}: {e}", file.display()));
            }
        }
        if app.documents.is_empty() {
            app.documents.push(Document::from_text(String::new()));
        }
        app.editor_state = editor::editor_state_for(&app.documents[app.active]);
        // Если сплит включён в сохранённых настройках — возвращаем
        // правую панель на активный документ и подготовить её состояние.
        if app.split_active {
            app.split_doc = app.active;
            app.split_editor_state =
                editor::editor_state_for(&app.documents[app.split_doc]);
        }
        // Рабочий каталог терминала — корень проекта.
        app.terminal.cwd = app.root.clone();
        // Загрузить Git-статусы (если корень — Git-каталог).
        app.refresh_git_status();
        app
    }

    /// Добавить сообщение в строку состояния.
    fn push_status(&mut self, msg: String) {
        self.status_messages.push_back(msg);
        while self.status_messages.len() > 5 {
            self.status_messages.pop_front();
        }
    }

    /// Привести состояние в безопасное, чтобы приложение не падало на
    /// стадии отрисовки. Гарантирует:
    /// - хотя бы один документ (пустой, если все закрыты);
    /// - `active` и `split_doc` в пределах числа документов.
    fn ensure_valid_state(&mut self) {
        if self.documents.is_empty() {
            self.documents.push(Document::from_text(String::new()));
            self.active = 0;
        }
        if self.active >= self.documents.len() {
            self.active = self.documents.len() - 1;
        }
        if self.split_active && self.split_doc >= self.documents.len() {
            self.split_doc = self.active;
        }
    }

    /// Путь к файлу настроек.
    fn settings_path() -> PathBuf {
        let base = std::env::var("HOME")
            .map(|h| PathBuf::from(h))
            .unwrap_or_else(|_| PathBuf::from("."));
        base.join(".ruststudio").join("settings.json")
    }

    /// Загружать настройки из ~/.ruststudio/settings.json.
    ///
    /// serde-десериализация с дефолтами: файл старого формата (без
    /// новых полей Cargo) читается без потери данных — миграция
    /// прозрачна. Профиль сборки валидируется (только Debug/Release).
    fn load_settings() -> Settings {
        let mut s = Settings::default();
        match std::fs::read_to_string(Self::settings_path()) {
            Ok(text) => {
                if let Ok(parsed) = serde_json::from_str::<Settings>(&text) {
                    s = parsed;
                }
                // Профиль сборки — только Debug/Release, иначе дефолт.
                s.build_profile = if s.build_profile == "Release" {
                    "Release".to_string()
                } else {
                    "Debug".to_string()
                };
            }
            Err(_) => {}
        }
        s
    }

    /// Сохранить настройки в ~/.ruststudio/settings.json.
    fn save_settings(&self, s: &Settings) {
        if let Ok(json) = serde_json::to_string_pretty(s) {
            if let Some(parent) = Self::settings_path().parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(Self::settings_path(), json);
        }
    }

    /// Сохранить текущие настройки (тема, шрифт, масштаб, перенос и
    /// все переключатели панелей/редакторских опций).
    fn persist_settings(&self) {
        self.save_settings(&Settings {
            light_theme: self.theme == crate::theme::light_theme(),
            font_size: self.font_size,
            ui_scale: self.ui_scale,
            word_wrap: self.word_wrap,
            recent_projects: self.recent_projects.iter().map(|p| p.display().to_string()).collect(),
            show_explorer: self.show_explorer,
            show_minimap: self.show_minimap,
            show_symbols: self.show_symbols,
            show_bookmarks: self.show_bookmarks,
            show_tasks: self.show_tasks,
            show_terminal: self.show_terminal,
            show_debugger: self.show_debugger,
            show_breadcrumbs: self.show_breadcrumbs,
            show_search: self.show_search,
            show_git_status: self.show_git_status,
            sync_split_scroll: self.sync_split_scroll,
            split_active: self.split_active,
            split_ratio: self.split_ratio,
            split_vertical: self.split_vertical,
            autosave: self.autosave,
            auto_indent: self.auto_indent,
            auto_close_brackets: self.auto_close_brackets,
            bracket_highlight: self.bracket_highlight,
            word_highlight_enabled: self.word_highlight_enabled,
            trailing_ws_highlight: self.trailing_ws_highlight,
            syntax_highlight: self.syntax_highlight,
            cursor_line_highlight: self.cursor_line_highlight,
            show_line_numbers: self.show_line_numbers,
            show_fold_markers: self.show_fold_markers,
            show_bookmark_markers: self.show_bookmark_markers,
            show_hidden: self.show_hidden,
            format_on_save: self.format_on_save,
            terminal_autoscroll: self.terminal_autoscroll,
            minimap_selection_highlight: self.minimap_selection_highlight,
            minimap_viewport_highlight: self.minimap_viewport_highlight,
            build_profile: self.build_profile.clone(),
            cargo_package: self.cargo_package.clone(),
            cargo_bin: self.cargo_bin.clone(),
            cargo_lib: self.cargo_lib,
            cargo_run_args: self.cargo_run_args.clone(),
            cargo_run_cwd: self.cargo_run_cwd.clone(),
        });
    }

    /// Список команд палитры (с учётом фильтра запроса).
    fn palette_commands(&self, query: &str) -> Vec<PaletteCommand> {
        let all = [
            PaletteCommand::OpenFile,
            PaletteCommand::Save,
            PaletteCommand::SaveAll,
            PaletteCommand::SaveAs,
            PaletteCommand::NewFile,
            PaletteCommand::NewDir,
            PaletteCommand::Rename,
            PaletteCommand::Delete,
            PaletteCommand::Find,
            PaletteCommand::Replace,
            PaletteCommand::GotoLine,
            PaletteCommand::Symbols,
            PaletteCommand::QuickOpen,
            PaletteCommand::ToggleTheme,
            PaletteCommand::ToggleWrap,
            PaletteCommand::RefreshTree,
            PaletteCommand::ClearTerminal,
            PaletteCommand::ToggleSplit,
            PaletteCommand::ToggleTasks,
            PaletteCommand::FormatDocument,
        ];
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            all.to_vec()
        } else {
            all.into_iter()
                .filter(|c| c.label().to_lowercase().contains(&q))
                .collect()
        }
    }

    /// Выполнить выбранную команду палитры.
    fn run_palette_command(&mut self, cmd: PaletteCommand) {
        match cmd {
            PaletteCommand::OpenFile | PaletteCommand::QuickOpen => {
                self.show_quick_open = true;
                self.quick_open_page = 0;
                self.quick_open_index = 0;
                self.quick_open_query.clear();
            }
            PaletteCommand::Save => self.save_active(),
            PaletteCommand::SaveAll => self.save_all(),
            PaletteCommand::SaveAs => self.start_save_as_dialog(),
            PaletteCommand::NewFile => self.start_new_file(),
            PaletteCommand::NewDir => self.start_new_dir(),
            PaletteCommand::Rename => self.start_rename(),
            PaletteCommand::Delete => self.delete_selected(),
            PaletteCommand::Find | PaletteCommand::Replace => self.show_search = true,
            PaletteCommand::GotoLine => self.show_goto = true,
            PaletteCommand::Symbols => {
                self.show_symbols = !self.show_symbols;
                self.persist_settings();
            }
            PaletteCommand::ToggleTheme => {
                self.theme = if self.theme == Theme::default() {
                    crate::theme::light_theme()
                } else {
                    Theme::default()
                };
                self.persist_settings();
            }
            PaletteCommand::ToggleWrap => {
                self.word_wrap = !self.word_wrap;
                self.persist_settings();
                self.push_status(format!("Перенос строк: {}", self.word_wrap));
            }
            PaletteCommand::RefreshTree => self.refresh_tree(),
            PaletteCommand::ClearTerminal => {
                self.terminal.clear();
            }
            PaletteCommand::ToggleSplit => {
                self.toggle_split();
                self.persist_settings();
            }
            PaletteCommand::ToggleTasks => {
                self.show_tasks = !self.show_tasks;
                self.persist_settings();
            }
            PaletteCommand::FormatDocument => {
                if let Some(doc) = self.active_doc_mut() {
                    editor::format_document(doc);
                    doc.mark_dirty();
                    self.push_status("Документ отформатирован".to_string());
                }
            }
        }
    }

    /// Переключить сплит-редактор. Если включено — назначает активный
    /// документ правой панелью; если выключено — сбрасывает состояние.
    fn toggle_split(&mut self) {
        if self.split_active {
            self.split_active = false;
            self.push_status("Сплит-редактор выключен".to_string());
        } else {
            self.split_active = true;
            self.split_doc = self.active;
            self.split_editor_state =
                editor::editor_state_for(&self.documents[self.split_doc]);
            self.push_status("Сплит-редактор включён".to_string());
        }
    }

    /// Переключить ориентацию сплита: горизонтальная (по умолчанию)
    /// ↔ вертикальная (панели сверху/снизу).
    fn toggle_split_orientation(&mut self) {
        if !self.split_active {
            self.push_status("Сначала включите сплит-редактор".to_string());
            return;
        }
        self.split_vertical = !self.split_vertical;
        self.split_ratio = 0.5;
        self.push_status(
            if self.split_vertical {
                "Сплит-редактор: вертикальный"
            } else {
                "Сплит-редактор: горизонтальный"
            }
            .to_string(),
        );
    }

    /// Навигация по истории открытых документов (Alt+←/→).
    /// `delta` — -1 для назад, 1 для вперёд. История хранит пути
    /// документов, поэтому устойчива к смещению индексов вкладок.
    fn navigate_history(&mut self, delta: i64) {
        if self.nav_history.is_empty() {
            return;
        }
        let current_path = self.documents[self.active]
            .path()
            .map(|p| p.to_path_buf());
        let base_pos = match current_path.as_ref().and_then(|p| self.nav_history.iter().position(|x| x == p)) {
            Some(p) => p,
            None => {
                // Текущий документ не в истории — начинаем с него.
                if let Some(p) = current_path {
                    self.nav_history.retain(|x| x != &p);
                    self.nav_history.push(p);
                    self.nav_pos = self.nav_history.len();
                }
                return;
            }
        };
        let n = self.nav_history.len();
        let new_pos = (base_pos as i64 + delta).rem_euclid(n as i64) as usize;
        self.nav_pos = new_pos + 1;
        if let Some(new_path) = self.nav_history.get(new_pos) {
            if let Some(idx) = self
                .documents
                .iter()
                .position(|d| d.path() == Some(new_path))
            {
                self.active = idx;
                self.editor_state = editor::editor_state_for(&self.documents[self.active]);
            }
        }
    }

    /// Переподготовить закладки при закрытии/переходе — удалить дубли.
    fn normalize_bookmarks(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.bookmarks
            .retain(|b| seen.insert((b.path.clone(), b.row)));
    }

    /// Переключить закладку на строку активного файла.
    fn toggle_bookmark_at_cursor(&mut self) {
        let (path, row) = match self.active_doc() {
            Some(doc) => match doc.path() {
                Some(p) => (p.to_path_buf(), doc.row_of_cursor()),
                None => return,
            },
            None => return,
        };
        if let Some(pos) = self
            .bookmarks
            .iter()
            .position(|b| b.path == path && b.row == row)
        {
            self.bookmarks.remove(pos);
        } else {
            self.bookmarks.push(Bookmark {
                path: path.clone(),
                row,
                label: String::new(),
            });
        }
        self.push_status(format!("Закладка: {}:{}", short_path(&self.root, &path), row));
    }

    /// Перейти к следующей / предыдущей закладке (`forward` = наперёд).
    fn jump_bookmark(&mut self, forward: bool) {
        if self.bookmarks.is_empty() {
            return;
        }
        let current = match self.active_doc() {
            Some(doc) => match doc.path() {
                Some(p) => Some((p.to_path_buf(), doc.row_of_cursor())),
                None => None,
            },
            None => None,
        };
        let pos = current.and_then(|c| {
            self.bookmarks
                .iter()
                .position(|b| b.path == c.0 && b.row == c.1)
        });
        let next = match pos {
            Some(i) if forward => (i + 1) % self.bookmarks.len(),
            Some(i) if !forward => i.checked_sub(1).unwrap_or(self.bookmarks.len() - 1),
            Some(_) => 0,
            None => self.bookmarks.len() - 1,
        };
        let bm = self.bookmarks[next].clone();
        if let Err(e) = self.open_file(&bm.path) {
            self.push_status(format!("Ошибка открытия: {e}"));
            return;
        }
        if let Some(doc) = self.active_doc_mut() {
            editor::set_single_cursor(doc, doc.rowcol_to_index(bm.row.saturating_sub(1), 0));
        }
        self.editor_state = editor::editor_state_for(&self.documents[self.active]);
        self.editor_state.scroll_row = 0;
        self.editor_state.scroll_col = 0;
        self.push_status(format!(
            "Закладка {}:{}",
            short_path(&self.root, &bm.path),
            bm.row
        ));
    }

    /// Удалить закладку в строке под курсором (Alt+B при наличии).
    fn remove_bookmark_at_cursor(&mut self) {
        let current = match self.active_doc() {
            Some(doc) => match doc.path() {
                Some(p) => Some((p.to_path_buf(), doc.row_of_cursor())),
                None => None,
            },
            None => None,
        };
        if let Some((path, row)) = current {
            if let Some(pos) = self
                .bookmarks
                .iter()
                .position(|b| b.path == path && b.row == row)
            {
                self.bookmarks.remove(pos);
            }
        }
    }

    /// Открыть файл.
    pub fn open_file(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        let text = std::fs::read_to_string(path)?;
        if let Some(existing) = self
            .documents
            .iter_mut()
            .find(|d| d.path() == Some(path))
        {
            *existing = Document::from_file(path.to_path_buf(), text);
            existing.ensure_highlight();
            self.active = self
                .documents
                .iter()
                .position(|d| d.path() == Some(path))
                .unwrap_or(0);
        } else {
            let mut doc = Document::from_file(path.to_path_buf(), text);
            doc.set_folds(pyintel::fold_blocks_to_ranges(&pyintel::fold_ranges(doc.text())));
            doc.ensure_highlight();
            self.active = self.documents.len();
            self.documents.push(doc);
        }
        self.editor_state = editor::editor_state_for(&self.documents[self.active]);
        // LSP: уведомить языковой сервер об открытии документа
        // (этап 2 roadmap — rust-analyzer для .rs, pyright для .py).
        self.lsp_notify_open(path);
        // История навигации: путь текущей вкладки вписывается в историю,
        // позиция в истории ставится на неё (дубликаты убираются).
        if let Some(pos) = self.nav_history.iter().position(|p| p == path) {
            self.nav_history.truncate(pos);
        }
        self.nav_history.push(path.to_path_buf());
        self.nav_pos = self.nav_history.len();
        // История открытых файлов (в начало, без дубликатов, кап 20).
        if let Some(pos) = self.recent_files.iter().position(|p| p == path) {
            self.recent_files.remove(pos);
        }
        self.recent_files.insert(0, path.to_path_buf());
        self.recent_files.truncate(20);
        // Развёртываем каталоги по пути файла в обозревателе.
        let dirs: Vec<String> = path
            .parent()
            .and_then(|p| p.strip_prefix(&self.root).ok())
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        self.file_tree.expand_path(&dirs);
        Ok(())
    }

    /// Отменить последнее изменение в активном документе.
    fn edit_undo(&mut self) {
        if let Some(doc) = self.documents.get_mut(self.active) {
            if !doc.undo() {
                self.push_status("Отменить: нет операций".to_string());
            }
        }
    }

    /// Повторить отменённое изменение в активном документе.
    fn edit_redo(&mut self) {
        if let Some(doc) = self.documents.get_mut(self.active) {
            if !doc.redo() {
                self.push_status("Повторить: нет операций".to_string());
            }
        }
    }

    /// Скопировать выделение активного документа в буфер обмена.
    fn edit_copy(&mut self, ui: &egui::Ui) {
        let Some(doc) = self.documents.get(self.active) else {
            return;
        };
        let Some(sel) = doc.selections().first().filter(|s| s.len() > 0) else {
            return;
        };
        if let Some(text) = doc.text().get(sel.start()..sel.end()) {
            ui.ctx().copy_text(text.to_string());
            self.push_status("Скопировано в буфер обмена".to_string());
        }
    }

    /// Вырезать выделение активного документа в буфер обмена.
    fn edit_cut(&mut self, ui: &egui::Ui) {
        let Some(doc) = self.documents.get(self.active) else {
            return;
        };
        let Some(sel) = doc.selections().first().filter(|s| s.len() > 0) else {
            return;
        };
        let range = (sel.start(), sel.end());
        if let Some(text) = doc.text().get(range.0..range.1) {
            ui.ctx().copy_text(text.to_string());
        }
        if let Some(doc) = self.documents.get_mut(self.active) {
            doc.delete_range(range.0, range.1);
        }
        self.push_status("Вырезано в буфер обмена".to_string());
    }

    /// Выделить весь активный документ.
    fn edit_select_all(&mut self) {
        if let Some(doc) = self.documents.get_mut(self.active) {
            let len = doc.len_end();
            doc.set_selections(vec![crate::document::Selection::new(0, len)]);
        }
    }

    /// Остановить все запущенные программы и сессию отладки.
    fn stop_all_runs(&mut self) {
        let indices: Vec<usize> = self
            .runs
            .iter()
            .enumerate()
            .filter(|(_, j)| !j.finished)
            .map(|(i, _)| i)
            .collect();
        for i in indices {
            self.stop_run(i);
        }
        if self.debug_job.as_ref().map(|j| !j.finished).unwrap_or(false) {
            self.stop_debug();
        }
    }

    /// Переключить точку останова в строке курсора активного файла.
    fn toggle_breakpoint_at_cursor(&mut self) {
        let Some(info) = self.active_doc().and_then(|doc| {
            let path = doc.path()?;
            let row = doc
                .selections()
                .first()
                .map(|s| doc.char_index_to_rowcol_pub(s.start()).0)?;
            Some((path.display().to_string(), row))
        }) else {
            self.push_status("Точку останова можно задать в открытом файле с путём".to_string());
            return;
        };
        let (file, row) = info;
        self.debugger.toggle_breakpoint(file, row);
    }

    /// Открыть проект: переключить корень на выбранный каталог и
    /// перезагрузить обозреватель, Git-статусы и рабочий каталог терминала.
    /// Закрытые вкладки и запуски сбрасываются — пользовательские файлы
    /// на диске не трогаются.
    fn open_project_dir(&mut self, dir: std::path::PathBuf) {
        if !self.recent_projects.contains(&dir) {
            self.recent_projects.push(dir.clone());
            self.recent_projects.truncate(10);
        }
        self.root = dir.clone();
        self.documents.clear();
        self.active = 0;
        self.editor_state = EditorState::default();
        self.split_editor_state = EditorState::default();
        self.split_active = false;
        self.file_tree = FileTree::build(&dir);
        self.terminal.cwd = dir.clone();
        self.refresh_git_status();
        self.persist_settings();
        self.push_status(format!("Проект открыт: {}", dir.display()));
        // Cargo-проект: определить workspace (cargo metadata) — без
        // запуска сборки. Результат приходит фоново.
        self.cargo_workspace = None;
        self.cargo_detect_error = None;
        self.detect_cargo_workspace();
    }

    /// Закрыть проект: вернуться к пустому рабочему состоянию.
    ///
    /// Сохранённые вкладки закрываются (с подтверждением для dirty),
    /// обозреватель и диагностики сбрасываются, корень остаётся
    /// текущим каталогом. Не удаляет файлы.
    fn close_project(&mut self) {
        // Закрываем все вкладки, предложив сохранить dirty.
        let dirty = self.documents.iter().any(|d| d.is_dirty());
        if dirty {
            self.push_status(
                "Есть несохранённые вкладки — сначала сохраните их (Закрыть проект прервано)"
                    .to_string(),
            );
            return;
        }
        self.documents.clear();
        self.active = 0;
        self.documents.push(Document::from_text(String::new()));
        self.editor_state = EditorState::default();
        self.split_active = false;
        self.split_editor_state = EditorState::default();
        self.diagnostics.clear();
        self.file_tree = FileTree::build(&self.root);
        self.refresh_git_status();
        self.persist_settings();
        self.push_status("Проект закрыт — пустое рабочее состояние".to_string());
    }

    /// Свойства проекта: краткая информация о корне и его типе.
    fn show_project_properties(&mut self) {
        let cargo = self.is_cargo_project();
        let git = self.is_git_repo();
        let file_count = self.file_tree.count_files();
        self.push_status(format!(
            "Проект: {} | Cargo: {} | Git: {} | Файлов: {}",
            self.root.display(),
            if cargo { "да" } else { "нет" },
            if git { "да" } else { "нет" },
            file_count
        ));
    }

    /// Сбросить расположение панелей к значениям по умолчанию.
    fn reset_layout(&mut self) {
        self.show_explorer = true;
        self.show_minimap = true;
        self.show_symbols = true;
        self.show_bookmarks = false;
        self.show_tasks = true;
        self.show_terminal = false;
        self.show_debugger = false;
        self.show_breadcrumbs = true;
        self.show_search = false;
        self.split_active = false;
        self.sync_split_scroll = true;
        self.word_wrap = false;
        self.persist_settings();
        self.push_status("Расположение сброшено к значениям по умолчанию".to_string());
    }

    /// Проверить, доступен ли `python3` в PATH (без блокирования UI).
    fn python3_available() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Проверить наличие интерпретора/компилятора/Git в среде и
    /// вывести результат в строку состояния (без блокирования UI).
    fn check_environment(&mut self) {
        let mut report = String::from("Среда: ");
        let mut any = false;
        for (name, cmd) in [("python3", "python3"), ("rustc", "rustc"), ("git", "git")] {
            let ok = std::process::Command::new(cmd)
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok {
                any = true;
                report.push_str(&format!("{name} ✓ "));
            } else {
                report.push_str(&format!("{name} ✗ "));
            }
        }
        if !any {
            report.push_str("(ни один инструмент не найден)");
        }
        self.push_status(report);
    }

    /// Сохранить активный документ.
    fn save_active(&mut self) {
        if let Some(doc) = self.documents.get_mut(self.active) {
            // Форматирование перед сохранением (если включено).
            if self.format_on_save {
                editor::format_document(doc);
                doc.mark_dirty();
            }
            if let Err(e) = doc.save() {
                self.push_status(format!("Ошибка сохранения: {e}"));
            } else {
                self.push_status("Сохранено".to_string());
            }
        }
    }

    /// Сохранить все открытые документы.
    fn save_all(&mut self) {
        let mut saved = 0;
        let mut failed = 0;
        for doc in self.documents.iter_mut() {
            // Форматирование перед сохранением (если включено).
            if self.format_on_save {
                editor::format_document(doc);
                doc.mark_dirty();
            }
            match doc.save() {
                Ok(()) => saved += 1,
                Err(_) => failed += 1,
            }
        }
        if failed > 0 {
            self.push_status(format!("Сохранено: {saved}, ошибок: {failed}"));
        } else {
            self.push_status(format!("Сохранено: {saved} документов"));
        }
    }

    /// Проверить, доступен ли `cargo` в PATH.
    fn cargo_available() -> bool {
        std::process::Command::new("cargo")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Является ли корень проектом Cargo (есть Cargo.toml).
    pub fn is_cargo_project(&self) -> bool {
        self.root.join("Cargo.toml").is_file()
    }

    /// Является ли корень Git-репозиторием (есть .git).
    pub fn is_git_repo(&self) -> bool {
        self.root.join(".git").exists()
    }

    /// Запушить процесс с перехваченным stdout/stderr в рабочем потоке.
    ///
    /// Возвращает процесс и канал, по которому поступает вывод
    /// (stdout+stderr). Используется для асинхронных сборок/запусков,
    /// чтобы не блокировать интерфейс.
    fn spawn_piped_process(
        program: &str,
        args: &[String],
        cwd: Option<&std::path::Path>,
    ) -> std::io::Result<(std::process::Child, std::sync::mpsc::Receiver<String>)> {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        if let Some(c) = cwd {
            cmd.current_dir(c);
        }
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        let mut pipe_tx = tx.clone();
        if let Some(mut out) = child.stdout.take() {
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match std::io::Read::read(&mut out, &mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                            if pipe_tx.send(chunk).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }
        if let Some(mut err) = child.stderr.take() {
            let err_tx = tx;
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match std::io::Read::read(&mut err, &mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                            if err_tx.send(chunk).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }
        Ok((child, rx))
    }

    /// Асинхронно запустить процесс и добавить его в список запусков.
    ///
    /// Аргументы передаются как массив (без shell), поэтому пути с
    /// пробелами и unicode обрабатываются безопасно.
    fn start_process(
        &mut self,
        display: String,
        program: &str,
        args: &[String],
        cwd: Option<&std::path::Path>,
    ) {
        let display_for_status = display.clone();
        match Self::spawn_piped_process(program, args, cwd) {
            Ok((child, rx)) => {
                self.runs.push(RunJob {
                    command_line: display.clone(),
                    child,
                    rx,
                    output: crate::terminal::OutputBuffer::new(),
                    exit_code: None,
                    finished: false,
                    stopped: false,
                    cargo_handled: false,
                });
                self.show_terminal = true;
                self.bottom_tab = BottomTab::Output;
                self.push_status(format!("Запущено: {display_for_status}"));
            }
            Err(e) => {
                let msg = format!("$ {display}\nзапуск не выполнен: {e}");
                self.terminal.push_command(display.clone(), msg, Some(1));
                self.show_terminal = true;
                self.push_status(format!("Ошибка запуска «{display_for_status}»: {e}"));
            }
        }
    }

    /// Запустить команду Cargo в корне проекта.
    ///
    /// Аргументы передаются как массив (без shell) — безопасно для
    /// путей и unicode. Профиль сборки и цель берутся из настроек.
    /// Параллельные сборки одного workspace запрещены: сборка
    /// блокируется, пока не завершится текущая.
    ///
    /// Возвращает `true`, если процесс был запущен.
    fn run_cargo(&mut self, args: &[String], action: &str) -> bool {
        if !Self::cargo_available() {
            self.push_status(
                "cargo не найден в PATH — установите Rust (rustup/cargo) для сборки"
                    .to_string(),
            );
            return false;
        }
        if !self.is_cargo_project() {
            self.push_status(
                "В каталоге проекта нет Cargo.toml — сборка Cargo недоступна"
                    .to_string(),
            );
            return false;
        }
        if self.cargo_build_active {
            self.push_status(
                "Сборка/очистка Cargo уже выполняется — дождитесь завершения".to_string(),
            );
            return false;
        }
        let display = format!("cargo {}", args.join(" "));
        let cwd = self.root.clone();
        self.cargo_build_active = true;
        self.start_process(display.clone(), "cargo", args, Some(cwd.as_path()));
        self.push_status(format!("{action}: cargo {}", args.join(" ")));
        true
    }

    /// Сбросить цепочки фоновых действий (запуск артефакта после
    /// сборки, пересборка после очистки). Вызывается в явных
    /// действиях пользователя, чтобы старые цепочки не сработали на
    /// новой команде. Цепочки, запущенные самим `finish_cargo_job`,
    /// сбрасывать не нужно.
    fn reset_cargo_chains(&mut self) {
        self.pending_run_after_build = false;
        self.pending_rebuild_after_clean = false;
    }

    /// Текущая Cargo-цель из настроек (workspace, если не задана).
    fn cargo_selection(&self) -> crate::cargo_build::CargoSelection {
        crate::cargo_build::selection_from(
            &self.cargo_package,
            &self.cargo_bin,
            self.cargo_lib,
            self.cargo_workspace
                .as_ref()
                .unwrap_or(&crate::cargo_build::CargoWorkspace {
                    root: self.root.clone(),
                    packages: Vec::new(),
                }),
        )
    }

    /// Установить Cargo-цель и сохранить в настройки.
    fn set_cargo_selection(&mut self, selection: crate::cargo_build::CargoSelection) {
        self.cargo_selection = selection.clone();
        match &selection {
            crate::cargo_build::CargoSelection::Workspace => {
                self.cargo_package = None;
                self.cargo_bin = None;
                self.cargo_lib = false;
            }
            crate::cargo_build::CargoSelection::Package { package } => {
                self.cargo_package = Some(package.clone());
                self.cargo_bin = None;
                self.cargo_lib = false;
            }
            crate::cargo_build::CargoSelection::Bin { package, name } => {
                self.cargo_package = Some(package.clone());
                self.cargo_bin = Some(name.clone());
                self.cargo_lib = false;
            }
            crate::cargo_build::CargoSelection::Lib { package } => {
                self.cargo_package = Some(package.clone());
                self.cargo_bin = None;
                self.cargo_lib = true;
            }
        }
        self.persist_settings();
        self.push_status(format!(
            "Cargo-цель: {}",
            crate::cargo_build::selection_label(&selection)
        ));
    }

    /// Запустить фоновое определение Cargo-workspace.
    ///
    /// `cargo metadata --format-version 1 --no-deps` выполняется в
    /// рабочем потоке (без блокировки UI); результат приходит по
    /// каналу и фиксируется в `cargo_workspace`. При ошибке —
    /// понятное сообщение в статус, без предположений.
    fn detect_cargo_workspace(&mut self) {
        if !Self::cargo_available() {
            self.cargo_detect_error = Some(
                "cargo не найден в PATH — установите Rust (rustup/cargo) для сборки"
                    .to_string(),
            );
            return;
        }
        if !self.is_cargo_project() {
            self.cargo_detect_error =
                Some("В каталоге проекта нет Cargo.toml — не Cargo-проект".to_string());
            return;
        }
        let root = self.root.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = crate::cargo_build::discover_workspace(&root);
            let _ = tx.send(result);
        });
        self.cargo_detect_rx = Some(rx);
    }

    /// Собрать аргументы действия Cargo (профиль + цель).
    fn cargo_action_args(
        &self,
        action: crate::cargo_build::CargoAction,
    ) -> Vec<String> {
        crate::cargo_build::build_args(action, &self.build_profile, &self.cargo_selection())
    }

    /// Аргументы сборки с JSON-сообщениями (для извлечения пути
    /// артефакта). Диагностики рендерятся в plain-текст, поэтому
    /// парсер диагностик продолжает работать.
    fn cargo_build_args(&self) -> Vec<String> {
        let mut args = self
            .cargo_action_args(crate::cargo_build::CargoAction::Build);
        args.push("--message-format".to_string());
        args.push("json-render-diagnostics".to_string());
        args
    }

    /// Сборка проекта (cargo build --profile, с учётом выбранной цели).
    fn cargo_build(&mut self) {
        self.reset_cargo_chains();
        let args = self.cargo_build_args();
        self.run_cargo(&args, "Сборка");
    }

    /// Пересборка: сначала очистка target/, потом сборка.
    ///
    /// Очистка выполняется через подтверждение (как при «Очистить»),
    /// после успешного завершения запускается сборка.
    fn cargo_rebuild(&mut self) {
        if !Self::cargo_available() || !self.is_cargo_project() {
            self.cargo_build();
            return;
        }
        // Сбросить цепочку запуска, оставить/установить цепочку пересборки.
        self.pending_run_after_build = false;
        self.pending_rebuild_after_clean = true;
        self.show_cargo_clean_confirm = true;
    }

    /// Проверка (cargo check — отдельное явное действие).
    fn cargo_check(&mut self) {
        self.reset_cargo_chains();
        let args = self.cargo_action_args(crate::cargo_build::CargoAction::Check);
        self.run_cargo(&args, "Проверка");
    }

    /// Тесты (cargo test — отдельное явное действие).
    fn cargo_test(&mut self) {
        self.reset_cargo_chains();
        let args = self.cargo_action_args(crate::cargo_build::CargoAction::Test);
        self.run_cargo(&args, "Тесты");
    }

    /// Запуск через Cargo (cargo run — явное действие).
    fn cargo_run(&mut self) {
        self.reset_cargo_chains();
        let args = self.cargo_action_args(crate::cargo_build::CargoAction::Run);
        self.run_cargo(&args, "Запуск");
    }

    /// Очистка (cargo clean) — с подтверждением.
    ///
    /// Показывает, что будет очищено (только `target/` выбранного
    /// workspace), и требует подтверждения. Исходники и данные
    /// пользователя не трогаются.
    fn cargo_clean(&mut self) {
        if !Self::cargo_available() {
            self.push_status(
                "cargo не найден в PATH — установите Rust (rustup/cargo) для очистки"
                    .to_string(),
            );
            return;
        }
        if !self.is_cargo_project() {
            self.push_status(
                "В каталоге проекта нет Cargo.toml — очистка Cargo недоступна"
                    .to_string(),
            );
            return;
        }
        // Самостоятельная очистка: сбрасываем цепочки (запуск артефакта
        // после сборки не должен сработать после очистки).
        self.reset_cargo_chains();
        self.show_cargo_clean_confirm = true;
    }

    /// Собрать и запустить: сборка, затем запуск артефакта.
    ///
    /// После успешной сборки путь к артефакту берётся из сообщений
    /// Cargo (не предполагается `target/debug/<имя>`), запуск — с
    /// настраиваемыми аргументами и рабочей папкой из настроек.
    fn cargo_build_and_run(&mut self) {
        let args = self.cargo_build_args();
        // Флаг ставится только если сборка реально началась — иначе
        // он сработал бы на следующей случайной сборке.
        if self.run_cargo(&args, "Сборка и запуск") {
            self.pending_run_after_build = true;
        }
    }

    /// Запустить собранный артефакт (после успешной сборки).
    ///
    /// Путь к артефакту — из сообщений Cargo. Аргументы и рабочая
    /// папка — из настроек. Без shell: отдельные аргументы.
    /// Перед запуском показывается конфигурация: профиль, корень
    /// проекта, выбранная Cargo-цель и команда.
    fn run_last_artifact(&mut self) {
        let Some(artifact) = self.last_artifact.clone() else {
            self.push_status("Сначала выполните сборку (Сборка → Собрать)".to_string());
            return;
        };
        let args = crate::cargo_build::split_run_args(&self.cargo_run_args);
        let cwd = if self.cargo_run_cwd.trim().is_empty() {
            self.root.clone()
        } else {
            std::path::PathBuf::from(&self.cargo_run_cwd)
        };
        let display = format!(
            "{} {}",
            artifact.display(),
            args.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(" ")
        );
        // Показать конфигурацию перед запуском.
        self.push_status(format!(
            "Запуск артефакта — профиль: {}, корень: {}, цель: {}, команда: {}",
            self.build_profile,
            self.root.display(),
            crate::cargo_build::selection_label(&self.cargo_selection),
            display
        ));
        let program = artifact.to_string_lossy().into_owned();
        self.start_process(display, &program, &args, Some(cwd.as_path()));
    }

    /// Завершить сборку/очистку: сбросить флаг активности и, при
    /// необходимости, запустить следующее действие (пересборка или
    /// запуск артефакта).
    fn finish_cargo_job(&mut self, exit_code: Option<i32>) {
        self.cargo_build_active = false;
        if exit_code != Some(0) {
            self.pending_run_after_build = false;
            self.pending_rebuild_after_clean = false;
            return;
        }
        if self.pending_rebuild_after_clean {
            self.pending_rebuild_after_clean = false;
            let args = self.cargo_action_args(crate::cargo_build::CargoAction::Build);
            self.run_cargo(&args, "Пересборка");
            return;
        }
        if self.pending_run_after_build {
            self.pending_run_after_build = false;
            self.run_last_artifact();
        }
    }

    /// Сохранить разобранные диагностики из вывода процесса.
    fn store_diagnostics(&mut self, output: &str) {
        self.diagnostics = crate::diagnostics::parse_diagnostics(output);
    }

    /// Открыть файл диагностики и перейти к её строке и колонке.
    fn jump_to_diagnostic(&mut self, idx: usize) {
        let Some(diag) = self.diagnostics.get(idx).cloned() else {
            return;
        };
        if diag.file.is_empty() || diag.line == 0 {
            self.push_status(format!("Диагностика: {}", diag.message));
            return;
        }
        // Путь может быть относительным к корню проекта.
        let path = std::path::PathBuf::from(&diag.file);
        let full = if path.is_absolute() {
            path
        } else {
            self.root.join(&path)
        };
        let open_result = self.open_file(&full);
        if let Err(_e) = open_result {
            if let Err(e2) = self.open_file(std::path::Path::new(&diag.file)) {
                self.push_status(format!("Не удалось открыть файл диагностики: {e2}"));
                return;
            }
        }
        self.jump_to_row(diag.line.saturating_sub(1), diag.column);
    }

    /// Запустить активный файл асинхронно (python3 для .py, прямой
    /// запуск для остальных) — без блокировки интерфейса. Вывод поступает
    /// поступенно в панель команд, процесс можно остановить кнопкой «Стоп».
    fn run_active_file(&mut self) {
        let Some(doc) = self.documents.get(self.active) else {
            self.push_status("Нет открытого файла для запуска".to_string());
            return;
        };
        let Some(path) = doc.path() else {
            self.push_status("Файл не привязан к пути — сохраните его для запуска".to_string());
            return;
        };
        // Чёткое сообщение, если интерпретатор для языка файла не установлен.
        if crate::terminal::interpreter_for(&path).is_some()
            && !Self::python3_available()
        {
            self.push_status(
                "Не установлен интерпретатор Python (python3) — установите его (например, sudo pacman -S python) и повторите запуск"
                    .to_string(),
            );
            return;
        }
        let path = path.to_path_buf();
        self.start_run(path);
    }

    /// Запустить программу в рабочем потоке.
    ///
    /// Процесс запускается вне UI-потока: stdout/stderr перехватываются
    /// потоковыми чтениями и отправляются в UI по каналу, где они
    /// накапливаются в буфере с лимитом ([`crate::terminal::MAX_RUN_OUTPUT_CHARS`]).
    /// При ошибке запуска (не найден интерпретор/исполняемый файл) вывод
    /// фиксируется в истории команд с кодом возврата 1.
    fn start_run(&mut self, path: PathBuf) {
        let display = format!("run {}", path.display());
        let path_display = path.display().to_string();
        // Рабочие потоки читают вывод процесса и отправляют куски в UI.
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let spawn_result = std::thread::spawn(move || -> std::io::Result<std::process::Child> {
            let mut cmd = match crate::terminal::interpreter_for(&path) {
                Some(interp) => {
                    let mut c = std::process::Command::new(interp);
                    c.arg(&path);
                    c
                }
                None => std::process::Command::new(&path),
            };
            cmd.stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = cmd.spawn()?;
            let mut pipe_tx = tx.clone();
            if let Some(mut out) = child.stdout.take() {
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    loop {
                        match std::io::Read::read(&mut out, &mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                                if pipe_tx.send(chunk).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            if let Some(mut err) = child.stderr.take() {
                let err_tx = tx;
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    loop {
                        match std::io::Read::read(&mut err, &mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                                if err_tx.send(chunk).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            Ok(child)
        })
        .join();

        match spawn_result {
            Ok(Ok(child)) => {
                self.runs.push(RunJob {
                    command_line: display.clone(),
                    child,
                    rx,
                    output: crate::terminal::OutputBuffer::new(),
                    exit_code: None,
                    finished: false,
                    stopped: false,
                    cargo_handled: false,
                });
                // Открываем нижнюю панель и переключаемся на вкладку
                // «Вывод», чтобы пользователь сразу видел поступающий вывод.
                self.show_terminal = true;
                self.bottom_tab = BottomTab::Output;
                self.push_status(format!("Запущено «{path_display}»"));
            }
            Ok(Err(e)) => {
                let msg = format!("$ {display}\nзапуск не выполнен: {e}");
                self.terminal.push_command(display.clone(), msg, Some(1));
                self.show_terminal = true;
                self.push_status(format!("Ошибка запуска «{path_display}»: {e}"));
            }
            Err(_) => {
                let msg = format!("$ {display}\nзапуск не выполнен: воркер-поток завершился");
                self.terminal.push_command(display.clone(), msg, Some(1));
                self.show_terminal = true;
                self.push_status(format!("Ошибка запуска «{path_display}»: сбой воркер-потока"));
            }
        }
    }

    /// Собраться с выводом запущенных программ и проверить их завершение.
    ///
    /// Зовётся каждым кадром из UI-потока: забирает куски из канала,
    /// накапливает в буфере и проверяет `try_wait` — при завершении
    /// процесса фиксирует код возврата.
    fn poll_runs(&mut self) {
        // Опрос результата фонового определения Cargo-workspace.
        self.poll_cargo_detect();
        // Завершённые cargo-запуски — это источник диагностик:
        // соберём их вывод, чтобы после цикла разобрать ошибки/предупреждения.
        let mut cargo_finished: Vec<(String, Option<i32>, String)> = Vec::new();
        for job in self.runs.iter_mut() {
            // Собираем всё, что пришло из воркер-потоков.
            loop {
                match job.rx.try_recv() {
                    Ok(chunk) => job.output.push_str(&chunk),
                    Err(_) => break,
                }
            }
            if !job.finished {
                if let Ok(Some(status)) = job.child.try_wait() {
                    job.exit_code = status.code();
                    job.finished = true;
                    // Собираем оставшийся вывод, пока канал не опустеет.
                    loop {
                        match job.rx.try_recv() {
                            Ok(chunk) => job.output.push_str(&chunk),
                            Err(_) => break,
                        }
                    }
                }
            }
            // Если это cargo-запуск и он завершился — фиксируем вывод
            // для парсинга диагностик (без заимствования self).
            // Обрабатываем один раз (флаг cargo_handled), чтобы
            // цепочки/артефакты не срабатывали каждый кадр.
            if job.finished && !job.cargo_handled && job.command_line.starts_with("cargo ") {
                job.cargo_handled = true;
                cargo_finished.push((
                    job.command_line.clone(),
                    job.exit_code,
                    job.output.text().to_string(),
                ));
            }
        }
        // Разбираем диагностики и завершаем cargo-действия вне цикла
        // (нужен &mut self).
        for (command, exit_code, out) in cargo_finished {
            self.store_diagnostics(&out);
            // Сборка: извлекаем путь к артефакту из сообщений Cargo.
            if command.starts_with("cargo build") {
                let artifacts = crate::cargo_build::parse_artifacts(&out);
                if let Some(artifact) = crate::cargo_build::select_artifact(
                    &artifacts,
                    self.cargo_bin.as_deref().unwrap_or(""),
                    &self.root,
                ) {
                    self.last_artifact = Some(artifact.clone());
                    self.push_status(format!("Артефакт: {}", artifact.display()));
                }
            }
            // Завершение сборки/очистки: сброс активности и цепочки
            // (пересборка после очистки, запуск артефакта после сборки).
            if command.starts_with("cargo ") {
                self.finish_cargo_job(exit_code);
            }
        }
    }

    /// Собрать накопившийся вывод PTY-терминала в транскрипт.
    ///
    /// Зовётся каждым кадром: забирает завершённые строки из [`PtyTerminal`]
    /// и накапливает в [`OutputBuffer`] (с лимитом), чтобы панель показывала
    /// поступающий вывод реального shell.
    fn drain_pty(&mut self) {
        let Some(pty) = self.pty.as_mut() else {
            return;
        };
        let out = pty.drain();
        if out.is_empty() {
            return;
        }
        self.pty_transcript.push_str(&out);
        let ends_with_nl = self.pty_transcript.text().ends_with('\n');
        if !ends_with_nl {
            self.pty_transcript.push_str("\n");
        }
    }

    /// Запустить shell в PTY (с полным перехватом на `/bin/sh`).
    fn spawn_pty(&mut self) {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        let mut pty = PtyTerminal::spawn(&shell, &self.root, 100, 30);
        if pty.is_err() {
            // $SHELL недоступен/некорректен — откатываемся к предустановленному.
            pty = PtyTerminal::spawn("/bin/sh", &self.root, 100, 30);
        }
        match pty {
            Ok(pty) => {
                self.pty = Some(pty);
                self.push_status(format!("Терминал: запущен shell «{shell}»"));
            }
            Err(e) => {
                self.pty_mode = false;
                self.push_status(format!("Терминал: не удалось запустить shell: {e}"));
            }
        }
    }

    /// Переключить панель терминала между фиксированной панелю команд и
    /// полноценным shell (PTY). При включении запускает shell, при выключении
    /// завершает его.
    fn set_pty_mode(&mut self, on: bool) {
        if self.pty_mode == on {
            return;
        }
        self.pty_mode = on;
        if on {
            // Перезапускаем shell, если ещё не запущен или уже умер.
            let alive = self
                .pty
                .as_ref()
                .map(|p| p.is_alive())
                .unwrap_or(false);
            if !alive {
                self.spawn_pty();
            }
            self.pty_transcript = crate::terminal::OutputBuffer::new();
            self.push_status("Терминал: режим shell (PTY) включён".to_string());
        } else {
            if let Some(pty) = self.pty.take() {
                pty.kill();
            }
            self.push_status("Терминал: режим команд".to_string());
        }
    }

    /// Опрос результата фонового определения Cargo-workspace.
    fn poll_cargo_detect(&mut self) {
        let Some(rx) = self.cargo_detect_rx.take() else {
            return;
        };
        if let Ok(result) = rx.try_recv() {
            match result {
                Ok(ws) => {
                    self.cargo_workspace = Some(ws.clone());
                    self.cargo_detect_error = None;
                    // Восстановить выбор цели из настроек (или workspace).
                    self.cargo_selection = crate::cargo_build::selection_from(
                        &self.cargo_package,
                        &self.cargo_bin,
                        self.cargo_lib,
                        &ws,
                    );
                    self.push_status(format!(
                        "Cargo-workspace: {} ({} пакетов)",
                        ws.root.display(),
                        ws.packages.len()
                    ));
                }
                Err(e) => {
                    self.cargo_detect_error = Some(e.clone());
                    self.push_status(format!("Ошибка определения Cargo-workspace: {e}"));
                }
            }
        }
    }

    /// Остановить запущенную программу (кнопка «Стоп»): посылает SIGKILL
    /// процессу и ждёт его завершения, чтобы не оставлять висящих процессов.
    fn stop_run(&mut self, idx: usize) {
        if let Some(job) = self.runs.get_mut(idx) {
            if !job.finished {
                let _ = job.child.kill();
                let _ = job.child.wait();
                job.exit_code = Some(-1);
                job.finished = true;
                job.stopped = true;
                // Собираем вывод, который «выпал» до остановки.
                loop {
                    match job.rx.try_recv() {
                        Ok(chunk) => job.output.push_str(&chunk),
                        Err(_) => break,
                    }
                }
                let name = job.command_line.clone();
                self.push_status(format!("Программа «{name}» остановлена"));
            }
        }
    }

    /// Запустить сессию отладки для активного файла: `python3 -m pdb`
    /// в рабочем потоке, точки останова загружаются перед `continue`.
    fn start_debug_session(&mut self) {
        if self.debug_job.as_ref().map(|j| !j.finished).unwrap_or(false) {
            self.push_status("Сначала остановите текущую сессию отладки".to_string());
            return;
        }
        let Some(doc) = self.documents.get(self.active) else {
            self.push_status("Нет открытого файла для отладки".to_string());
            return;
        };
        let Some(path) = doc.path() else {
            self.push_status("Файл не привязан к пути — сохраните его для отладки".to_string());
            return;
        };
        // Отладка опирается на `python3 -m pdb`: без интерпретора сказать
        // чётко, что отладчик недоступен, а не показывать пустой вывод.
        if !Self::python3_available() {
            self.push_status(
                "Не установлен интерпретатор Python (python3) — отладка pdb недоступна: установите Python и повторите"
                    .to_string(),
            );
            return;
        }
        let path = path.to_path_buf();
        // Путь для сообщения в статусной строке — копия, так как `path`
        // перемещается в closure для запуска процесса.
        let path_label = path.display().to_string();
        // Рабочие потоки читают вывод процесса и отправляют куски в UI.
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let spawn_result = std::thread::spawn(move || -> std::io::Result<(std::process::Child, Option<std::process::ChildStdin>)> {
            let mut cmd = std::process::Command::new("python3");
            cmd.arg("-m")
                .arg("pdb")
                .arg(&path)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = cmd.spawn()?;
            let stdin = child.stdin.take();
            let mut pipe_tx = tx.clone();
            if let Some(mut out) = child.stdout.take() {
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    loop {
                        match std::io::Read::read(&mut out, &mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                                if pipe_tx.send(chunk).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            if let Some(mut err) = child.stderr.take() {
                let err_tx = tx;
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    loop {
                        match std::io::Read::read(&mut err, &mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                                if err_tx.send(chunk).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            Ok((child, stdin))
        })
        .join();

        match spawn_result {
            Ok(Ok((child, stdin))) => {
                let mut job = DebugJob {
                    child,
                    stdin,
                    rx,
                    output: crate::terminal::OutputBuffer::new(),
                    awaiting_pause: false,
                    scan_from: 0,
                    locals_scanned: 0,
                    finished: false,
                    exit_code: None,
                };
                // Загружаем точки останова и стартуем выполнение.
                let pairs: Vec<(String, usize)> = self
                    .debugger
                    .breakpoints
                    .iter()
                    .filter(|b| b.enabled)
                    .map(|b| (b.file.clone(), b.row))
                    .collect();
                let mut commands = crate::pdb::breakpoint_commands(&pairs);
                commands.push(crate::pdb::step_command(crate::pdb::StepAction::Continue).to_string());
                send_debug_commands_to_job(&mut job, &commands);
                // Теперь ждём приостановку — сканируем только новый вывод.
                job.awaiting_pause = true;
                job.scan_from = job.output.text().chars().count();
                self.debug_job = Some(job);
                self.debugger.state = DebugState::Running;
                self.show_debugger = true;
                self.push_status(format!("Отладка запущена: {path_label}"));
            }
            Ok(Err(e)) => {
                self.push_status(format!(
                    "Не удалось запустить отладку «{path_label}»: {e}"
                ));
            }
            Err(_) => {
                self.push_status(format!(
                    "Не удалось запустить отладку «{path_label}»: сбой воркер-потока"
                ));
            }
        }
    }


    /// Выполнить действие пошагового выполнения (если есть активная
    /// сессия): отправить команду pdb и перейти в состояние «ожидаем
    /// приостановку», сканирующее только свежий вывод.
    fn debug_step(&mut self, action: crate::pdb::StepAction) {
        let Some(job) = self.debug_job.as_mut() else {
            self.push_status("Сначала запустите отладку (F5)".to_string());
            return;
        };
        if job.finished {
            self.push_status("Сессия отладки уже завершена — запустите новую (F5)".to_string());
            return;
        }
        send_debug_commands_to_job(
            job,
            &[crate::pdb::step_command(action).to_string()],
        );
        job.awaiting_pause = true;
        job.scan_from = job.output.text().chars().count();
        self.debugger.state = DebugState::Running;
    }

    /// Остановить сессию отладки: send `quit`, затем гарантированно
    /// довести процесс до конца.
    fn stop_debug(&mut self) {
        if let Some(job) = self.debug_job.as_mut() {
            if !job.finished {
                send_debug_commands_to_job(
                    job,
                    &[crate::pdb::step_command(crate::pdb::StepAction::Quit).to_string()],
                );
                let _ = job.child.wait();
                // Гарантия: процесс не останется висящим.
                let _ = job.child.kill();
                let _ = job.child.wait();
            }
            job.finished = true;
            job.awaiting_pause = false;
        }
        self.debugger.state = DebugState::Finished;
        self.push_status("Отладка останована".to_string());
    }

    /// Завершить сессию и очистить её вывод.
    fn clear_debug(&mut self) {
        self.stop_debug();
        self.debug_job = None;
        self.debugger.variables.clear();
    }

    /// Собраться с выводом сессии отладки, обработать приглашение pdb.
    ///
    /// Зовётся каждым кадром из UI-потока: соберём куски из канала,
    /// проверим завершение процесса, при приглашении — фиксируем
    /// строку остановки и запрашиваем переменные.
    fn poll_debug(&mut self) {
        let Some(job) = self.debug_job.as_mut() else {
            return;
        };
        // Собираем всё, что пришло из воркер-потоков.
        loop {
            match job.rx.try_recv() {
                Ok(chunk) => job.output.push_str(&chunk),
                Err(_) => break,
            }
        }
        if job.finished {
            return;
        }
        // Процесс завершился.
        if let Ok(Some(status)) = job.child.try_wait() {
            job.exit_code = status.code();
            job.finished = true;
            job.awaiting_pause = false;
            // Собираем оставшийся вывод.
            loop {
                match job.rx.try_recv() {
                    Ok(chunk) => job.output.push_str(&chunk),
                    Err(_) => break,
                }
            }
            if matches!(&self.debugger.state, DebugState::Running) {
                self.debugger.state = DebugState::Finished;
            }
            return;
        }
        // Сборка вывода, действий и статусов: job заимствует
        // `self.debug_job`, поэтому методы `&mut self` вызываются после
        // `drop(job)`.
        let out = job.output.text().to_string();
        // pdb сообщает о завершении программы после `continue` в конце.
        if out.contains("The program finished") {
            send_debug_commands_to_job(
                job,
                &[crate::pdb::step_command(crate::pdb::StepAction::Quit).to_string()],
            );
            job.finished = true;
            job.awaiting_pause = false;
            drop(job);
            self.debugger.state = DebugState::Finished;
            self.push_status("Программа завершилась — отладка завершена".to_string());
            return;
        }
        // Приглашение в свежей части вывода — приостановлены.
        let mut pause_row: Option<usize> = None;
        let mut pause_file = String::new();
        let mut request_locals = false;
        if job.awaiting_pause {
            let from = job.scan_from.min(out.chars().count());
            let fresh: String = out.chars().skip(from).collect();
            if crate::pdb::has_prompt(&fresh) {
                job.awaiting_pause = false;
                let row = crate::pdb::stopped_row(&fresh)
                    .or_else(|| crate::pdb::stopped_row(&out));
                let file = self
                    .documents
                    .get(self.active)
                    .and_then(|d| d.path())
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                pause_row = row;
                pause_file = file;
                // Запрашиваем переменные для окна; их вывод соберём позже.
                job.locals_scanned = out.chars().count();
                request_locals = true;
            }
        }
        // Если приостановлены (сейчас или до этого кадра) — парсим
        // дошедший словарь переменных.
        let was_paused = matches!(&self.debugger.state, DebugState::Paused { .. });
        let mut pending_vars: Vec<(String, String, String)> = Vec::new();
        if was_paused || pause_row.is_some() {
            let out = job.output.text().to_string();
            let from = job.locals_scanned.min(out.chars().count());
            let fresh: String = out.chars().skip(from).collect();
            for (name, value) in crate::pdb::parse_locals(&fresh) {
                let type_name = crate::pdb::value_type(&value).to_string();
                pending_vars.push((name, value, type_name));
            }
        }
        let finished_signal = job.finished;
        let status_pause = pause_row;
        let mut cmds: Vec<String> = Vec::new();
        if request_locals {
            cmds.push(crate::pdb::locals_command());
        }
        send_debug_commands_to_job(job, &cmds);
        drop(job);
        if !finished_signal {
            if let Some(row) = status_pause {
                self.debugger.state = DebugState::Paused { row, file: pause_file };
                self.push_status(format!("Остановлено на строке {row}"));
            }
            for (name, value, type_name) in pending_vars {
                self.debugger.set_variable(name, value, type_name);
            }
        }
    }

    /// Открыть диалог «Сохранить как…» для активного документа.
    ///
    /// Каталог диалога — каталог текущего файла (или корень проекта для
    /// неспамленного документа); имя предзаполнено текущим именем файла.
    fn start_save_as_dialog(&mut self) {
        let doc_path = self.documents.get(self.active).and_then(|d| d.path());
        let dir = match doc_path {
            Some(p) => p
                .parent()
                .map(|d| d.to_path_buf())
                .unwrap_or_else(|| self.root.clone()),
            None => self.root.clone(),
        };
        let name = doc_path
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "новый_файл".to_string());
        self.save_as_dialog = Some(SaveAsDialog {
            dir,
            name,
            status: String::new(),
            confirming: false,
        });
    }

    /// Закрыть диалог «Сохранить как…», не сохраняя ничего.
    fn close_save_as_dialog(&mut self) {
        self.save_as_dialog = None;
    }

    /// Обработать нажатие «Сохранить» в диалоге «Сохранить как…».
    ///
    /// При существующем файле переходит в режим подтверждения
    /// перезаписи. При ошибке проверки ввода документ не трогается —
    /// диалог остаётся открытым с сообщением об ошибке.
    fn submit_save_as(&mut self) {
        let Some(dialog) = self.save_as_dialog.clone() else {
            return;
        };
        if dialog.confirming {
            let target = match crate::document::save_target_path(&dialog.dir, &dialog.name) {
                Ok(p) => p,
                Err(e) => {
                    if let Some(d) = self.save_as_dialog.as_mut() {
                        d.status = e;
                        d.confirming = false;
                    }
                    return;
                }
            };
            self.apply_save_as(target);
            return;
        }
        let target = match crate::document::save_target_path(&dialog.dir, &dialog.name) {
            Ok(p) => p,
            Err(e) => {
                if let Some(d) = self.save_as_dialog.as_mut() {
                    d.status = e;
                }
                return;
            }
        };
        if target.is_dir() {
            if let Some(d) = self.save_as_dialog.as_mut() {
                d.status = "Выберите имя файла, а не каталог".to_string();
            }
            return;
        }
        if target.exists() {
            // Файл есть — явное подтверждение перезаписи.
            if let Some(d) = self.save_as_dialog.as_mut() {
                d.confirming = true;
                d.status = "Файл существует. Перезаписать?".to_string();
            }
            return;
        }
        self.apply_save_as(target);
    }

    /// Сохранить активный документ по новому пути и обновить путь и
    /// название вкладки.
    ///
    /// При ошибке записи (нет прав, диск полон) путь и содержимое
    /// документа не меняются: документ остаётся открытым с изменениями.
    fn apply_save_as(&mut self, path: PathBuf) {
        let Some(doc) = self.documents.get_mut(self.active) else {
            self.close_save_as_dialog();
            return;
        };
        if self.format_on_save {
            editor::format_document(doc);
            doc.mark_dirty();
        }
        match doc.save_as(path.clone()) {
            Ok(()) => {
                self.close_save_as_dialog();
                self.refresh_tree();
                self.push_status(format!("Сохранено как «{}»", path.display()));
            }
            Err(e) => {
                if let Some(d) = self.save_as_dialog.as_mut() {
                    d.status = format!("Ошибка сохранения: {e}");
                }
                self.push_status(format!("Ошибка сохранения как «{}»: {e}", path.display()));
            }
        }
    }

    /// Сохранить только несохранённые документы (для автосохранения).
    fn save_dirty(&mut self) -> usize {
        let mut saved = 0;
        for doc in self.documents.iter_mut() {
            if doc.is_dirty() {
                if doc.save().is_ok() {
                    saved += 1;
                }
            }
        }
        saved
    }

    /// Проверить автосохранение (каждые ~150 кадров).
    fn tick_autosave(&mut self) {
        self.frame_counter = self.frame_counter.saturating_add(1);
        if self.autosave && self.frame_counter % 150 == 0 {
            let saved = self.save_dirty();
            if saved > 0 {
                self.push_status(format!("Автосохранено: {saved} файлов"));
            }
        }
    }

    /// Переименовать символ в активном документе (F2).
    fn rename_symbol(&mut self, new_name: &str) {
        if let Some(doc) = self.documents.get_mut(self.active) {
            if let Some(sel) = doc.selections().first() {
                let start = sel.start();
                let end = sel.end();
                if start < end {
                    let word = doc.text()[start..end].to_string();
                    let count = doc.rename_symbol(&word, new_name);
                    self.push_status(format!("Переименовано: {count} вхождений"));
                }
            }
        }
    }

    /// Извлечь переменную (Ctrl+Alt+E).
    fn extract_variable(&mut self) {
        if let Some(doc) = self.documents.get_mut(self.active) {
            if let Some(sel) = doc.selections().first() {
                if let Ok(var) = doc.extract_variable(sel.start(), sel.end()) {
                    self.push_status(format!("Извлечено в переменную: {var}"));
                }
            }
        }
    }

    /// Активный документ (мут).
    fn active_doc_mut(&mut self) -> Option<&mut Document> {
        self.documents.get_mut(self.active)
    }

    /// Активный документ.
    fn active_doc(&self) -> Option<&Document> {
        self.documents.get(self.active)
    }

    /// Запустить автодополнение в активном документе.
    ///
    /// Для языков с LSP-сервером (Rust, Python) запрос отправляется
    /// в языковой сервер; результат приходит асинхронно
    /// (см. `lsp_poll_completion`). Для остальных языков —
    /// встроенный токенизатор (pyintel).
    fn run_completion(&mut self) {
        // LSP-сервер для активного документа.
        if self.lsp_request_completion() {
            return;
        }
        if let Some(doc) = self.active_doc() {
            let pos = doc
                .selections()
                .first()
                .map(|s| s.start())
                .unwrap_or(0);
            let comps = pyintel::completions_at(doc.text(), pos);
            if !comps.is_empty() {
                self.completion_open = true;
                self.completion_selected = 0;
            }
        }
    }

    /// Применить выбранное автодополнение.
    fn apply_completion(&mut self) {
        if !self.completion_open {
            return;
        }
        let idx = self.completion_selected;
        // Если комплектационные данные пришли от LSP-сервера —
        // используем их; иначе — встроенный токенизатор (pyintel).
        // Захват items завершается до мутационного захвата doc.
        let lsp_items = self.lsp_completion.take();
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        let pos = doc.selections().first().map(|s| s.start()).unwrap_or(0);
        if let Some(items) = lsp_items {
            if let Some(c) = items.get(idx) {
                doc.insert_text(pos, &c.label);
                doc.ensure_highlight();
            }
            self.completion_open = false;
            return;
        }
        let comps = pyintel::completions_at(doc.text(), pos);
        if let Some(c) = comps.get(idx) {
            doc.insert_text(pos, &c.label);
            doc.ensure_highlight();
        }
        self.completion_open = false;
    }

    /// Получить (создав при необходимости) языковой сервер для вида.
    fn lsp_server(&self, kind: crate::lsp::ServerKind) -> std::sync::Arc<crate::lsp::LanguageServer> {
        let mut map = self
            .lsp_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.entry(kind)
            .or_insert_with(|| crate::lsp::LanguageServer::new(kind))
            .clone()
    }

    /// Уведомить языковой сервер об открытии документа (`didOpen`).
    fn lsp_notify_open(&self, path: &std::path::Path) {
        let Some(kind) = crate::lsp::server_kind_for_path(path) else {
            return;
        };
        let server = self.lsp_server(kind);
        let uri = crate::lsp::path_to_uri(path);
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let lang_id = kind.language_id();
        self.lsp_rt.spawn(async move {
            let _ = server.start().await;
            if let Err(e) = server.did_open(&uri, lang_id, &text).await {
                // Ошибки синхронизации не критичны — сервер просто
                // не получит событие; состояние отразится в статусе.
                let _ = e;
            }
        });
    }

    /// Уведомить языковой сервер об изменении документа (`didChange`).
    ///
    /// Вызывается после каждого изменения текста в редакторе.
    /// Использует клонированные Arc/Handle — не требует заимствования
    /// `self` (позволяет вызывать из блока, где активен мутационный
    /// захват `doc`).
    fn lsp_notify_change(&self, path: &std::path::Path, text: &str) {
        lsp_spawn_change(&self.lsp_servers, self.lsp_rt.handle(), path, text);
    }

    /// Уведомить языковой сервер об закрытии документа (`didClose`).
    fn lsp_notify_close(&self, path: &std::path::Path) {
        let Some(kind) = crate::lsp::server_kind_for_path(path) else {
            return;
        };
        let servers = self.lsp_servers.clone();
        let uri = crate::lsp::path_to_uri(path);
        self.lsp_rt.spawn(async move {
            let server = {
                let mut map = servers.lock().unwrap_or_else(|e| e.into_inner());
                map.entry(kind)
                    .or_insert_with(|| crate::lsp::LanguageServer::new(kind))
                    .clone()
            };
            let _ = server.did_close(&uri).await;
        });
    }

    /// Запросить автодополнение от языкового сервера для активного
    /// документа (если язык поддерживается LSP).
    ///
    /// Результат приходит асинхронно в `lsp_completion_rx` и
    /// обрабатывается в `lsp_poll_completion`.
    fn lsp_request_completion(&mut self) -> bool {
        // Сначала собрать данные из документа (заимствование завершается
        // до мутаций self), чтобы избежать конфликта заимствований.
        let Some(doc) = self.active_doc() else {
            return false;
        };
        let Some(path) = doc.path() else {
            return false;
        };
        let Some(kind) = crate::lsp::server_kind_for_path(path) else {
            return false;
        };
        let uri = crate::lsp::path_to_uri(path);
        let pos = doc
            .selections()
            .first()
            .map(|s| s.start())
            .unwrap_or(0);
        let (line, character) = doc.char_index_to_rowcol_pub(pos);
        drop(doc);
        let server = self.lsp_server(kind);
        let (tx, rx) = std::sync::mpsc::channel();
        self.lsp_completion_rx = Some(rx);
        self.lsp_completion_pending = true;
        self.lsp_completion = None;
        self.lsp_rt.spawn(async move {
            let result = server.completion(&uri, line as u32, character as u32).await;
            let _ = tx.send(result);
        });
        true
    }

    /// Обработать пришедший результат автодополнения от LSP-сервера.
    fn lsp_poll_completion(&mut self) {
        if !self.lsp_completion_pending {
            return;
        }
        let Some(rx) = self.lsp_completion_rx.take() else {
            self.lsp_completion_pending = false;
            return;
        };
        match rx.try_recv() {
            Ok(Ok(items)) => {
                self.lsp_completion = Some(items);
                if self.lsp_completion.as_ref().map_or(false, |i| !i.is_empty()) {
                    self.completion_open = true;
                    self.completion_selected = 0;
                } else {
                    self.lsp_completion = None;
                    // Пусто — оставляем встроенное автодополнение.
                }
            }
            Ok(Err(e)) => {
                self.lsp_completion = None;
                self.lsp_status_msg = Some(format!("LSP: {e}"));
            }
            Err(_) => {
                // Пока нет результата — остаётся в ожидании.
                self.lsp_completion_rx = Some(rx);
            }
        }
    }

    /// Обновить диагностики и статус языкового сервера активного документа.
    fn lsp_poll_status(&mut self) {
        let Some(doc) = self.active_doc() else {
            return;
        };
        let Some(path) = doc.path() else {
            return;
        };
        let Some(kind) = crate::lsp::server_kind_for_path(path) else {
            return;
        };
        let server = self.lsp_server(kind);
        // Блокируем runtime на короткое время — только для опроса
        // состояния и диагностик (быстрые операции).
        let result: (crate::lsp::LspStatus, Vec<crate::lsp::LspDiagnostic>) = self
            .lsp_rt
            .block_on(async {
                let status = server.status().await;
                let diags = server.take_diagnostics().await;
                (status, diags)
            });
        match result.0 {
            crate::lsp::LspStatus::Ready => {
                self.lsp_status_msg = Some(format!("LSP: {} готов", kind.label()));
            }
            crate::lsp::LspStatus::Starting => {
                self.lsp_status_msg = Some(format!("LSP: {} запуск…", kind.label()));
            }
            crate::lsp::LspStatus::Error(e) => {
                self.lsp_status_msg = Some(format!("LSP: {} ошибка: {e}", kind.label()));
            }
            crate::lsp::LspStatus::Idle => {}
        }
        if !result.1.is_empty() {
            self.lsp_diagnostics = result.1;
        }
    }

    /// Имя вкладки для документа (без пути).
    fn tab_label(&self, doc: &Document) -> String {
        match doc.path() {
            Some(p) => p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Без имени".to_string()),
            None => "Неспамлен".to_string(),
        }
    }

    /// Ярлык типа файла для вкладки — короткое название расширения
    /// (например, "PY", "RS") с цветом, или None для неизвестного типа.
    fn file_badge(&self, doc: &Document) -> Option<(String, egui::Color32)> {
        let ext = doc.path().and_then(|p| p.extension())?;
        let ext = ext.to_string_lossy().to_uppercase();
        let (label, color) = match ext.as_str() {
            "py" => ("PY", self.theme.accent),
            "rs" => ("RS", self.theme.accent),
            "md" => ("MD", self.theme.warning),
            "json" => ("JS", self.theme.error),
            "toml" => ("TL", self.theme.hint),
            "txt" => ("TX", self.theme.hint),
            "sh" => ("SH", self.theme.warning),
            _ => return None,
        };
        Some((label.to_string(), color))
    }

    /// Запросить закрытие вкладки (проверка на несохранённые изменения).
    fn request_close(&mut self, idx: usize) {
        if self.documents.len() <= 1 {
            self.push_status("Нельзя закрыть последний документ".to_string());
            return;
        }
        if self.documents[idx].is_dirty() {
            self.pending_close = Some(idx);
        } else {
            self.close_document(idx);
        }
    }

    /// Закрыть вкладку (удалить документ из списка открытых).
    fn close_document(&mut self, idx: usize) {
        if self.documents.len() <= 1 {
            return;
        }
        // LSP: уведомить сервер об закрытии документа (до удаления
        // из списка — чтобы получить путь).
        if let Some(doc) = self.documents.get(idx) {
            if let Some(path) = doc.path() {
                self.lsp_notify_close(path);
            }
        }
        self.documents.remove(idx);
        if self.active >= self.documents.len() {
            self.active = self.documents.len() - 1;
        } else if self.active > idx {
            self.active -= 1;
        }
        self.editor_state = editor::editor_state_for(&self.documents[self.active]);
        self.push_status("Вкладка закрыта".to_string());
    }

    /// Закрыть все вкладки (оставить одну).
    fn close_all_tabs(&mut self) {
        if self.documents.len() <= 1 {
            self.push_status("Нет вкладок для закрытия".to_string());
            return;
        }
        self.save_all();
        // Сохраняем все и оставляем первую вкладку.
        self.documents.truncate(1);
        self.active = 0;
        self.editor_state = editor::editor_state_for(&self.documents[0]);
        self.push_status("Все вкладки закрыты".to_string());
    }

    /// Закрыть все вкладки, кроме указанной.
    fn close_other_tabs(&mut self, keep: usize) {
        if self.documents.len() <= 1 {
            self.push_status("Нет других вкладок".to_string());
            return;
        }
        self.save_all();
        let doc = self.documents.remove(keep);
        self.documents.clear();
        self.documents.push(doc);
        self.active = 0;
        self.editor_state = editor::editor_state_for(&self.documents[0]);
        self.push_status("Остальные вкладки закрыты".to_string());
    }

    /// Сохранить документ с заданным индексом.
    fn save_document_index(&mut self, idx: usize) {
        if let Some(doc) = self.documents.get_mut(idx) {
            if let Err(e) = doc.save() {
                self.push_status(format!("Ошибка сохранения: {e}"));
            } else {
                self.push_status("Сохранено".to_string());
            }
        }
    }

    /// Переместить курсор на заданную строку (и колонку) и подправить
    /// прокрутку. Колонка 0 означает начало строки.
    fn jump_to_row(&mut self, row: usize, col: usize) {
        let row = row.min(self.documents[self.active].line_count() - 1);
        let col = col.min(
            self.documents[self.active]
                .rowcol(row)
                .1
                .max(1)
                .saturating_sub(1),
        );
        if let Some(doc) = self.active_doc_mut() {
            let idx = doc.rowcol_to_index(row, col);
            editor::set_single_cursor(doc, idx);
        }
        self.editor_state.scroll_row = row;
        self.editor_state.scroll_col = col;
    }

    /// Панель вкладок открытых документов.
    fn render_tab_bar(&mut self, ui: &mut egui::Ui) {
        if self.documents.is_empty() {
            return;
        }
        let mut activate: Option<usize> = None;
        let mut close_request: Option<usize> = None;
        // Действия меню вкладок (применяются после рендера — без конфликта).
        enum TabAction {
            All,
            Other(usize),
            Duplicate(usize),
        }
        let mut tab_menu_action: Option<TabAction> = None;
        egui::ScrollArea::horizontal().show(ui, |ui| {
            for (i, doc) in self.documents.iter().enumerate() {
                let is_active = i == self.active;
                let name = self.tab_label(doc);
                let label = if doc.is_dirty() {
                    format!("● {name}")
                } else {
                    name
                };
                ui.horizontal(|ui| {
                    // Ярлык типа файла (badge по расширению).
                    if let Some((badge, color)) = self.file_badge(doc) {
                        let bg = color.linear_multiply(0.2);
                        let resp_badge = ui.allocate_rect(
                            egui::Rect::from_min_max(
                                egui::pos2(ui.cursor().min.x, ui.cursor().min.y),
                                egui::pos2(ui.cursor().min.x + 18.0, ui.cursor().min.y + 12.0),
                            ),
                            egui::Sense::hover(),
                        );
                        ui.painter().rect_filled(resp_badge.rect, 2.0, bg);
                        ui.painter().text(
                            resp_badge.rect.center(),
                            egui::Align2::CENTER_CENTER,
                            badge,
                            egui::FontId::new(8.0, egui::text::FontFamily::Monospace),
                            color,
                        );
                        ui.add_space(3.0);
                    }
                    let resp = ui.selectable_label(is_active, label);
                    if resp.clicked() {
                        activate = Some(i);
                    }
                    if resp.clicked_by(egui::PointerButton::Middle) {
                        close_request = Some(i);
                    }
                    if ui.small_button("✕").clicked() {
                        close_request = Some(i);
                    }
                    // Контекстное меню вкладки.
                    let mut menu_action: Option<u8> = None;
                    resp.context_menu(|ui| {
                        if ui.button("Закрыть вкладку").clicked() {
                            menu_action = Some(1);
                        }
                        if ui.button("Закрыть все вкладки").clicked() {
                            menu_action = Some(2);
                        }
                        if ui.button("Закрыть другие вкладки").clicked() {
                            menu_action = Some(3);
                        }
                        if ui.button("Дублировать вкладку").clicked() {
                            menu_action = Some(4);
                        }
                    });
                    if let Some(action) = menu_action {
                        match action {
                            1 => close_request = Some(i),
                            2 => tab_menu_action = Some(TabAction::All),
                            3 => tab_menu_action = Some(TabAction::Other(i)),
                            4 => tab_menu_action = Some(TabAction::Duplicate(i)),
                            _ => {}
                        }
                    }
                });
                ui.add_space(2.0);
            }
        });
        if let Some(i) = activate {
            self.active = i;
            self.editor_state = editor::editor_state_for(&self.documents[i]);
        }
        if let Some(i) = close_request {
            self.request_close(i);
        }
        if let Some(action) = tab_menu_action {
            match action {
                TabAction::All => self.close_all_tabs(),
                TabAction::Other(i) => self.close_other_tabs(i),
                TabAction::Duplicate(i) => self.duplicate_tab(i),
            }
        }
    }

    /// Дублировать вкладку (копия документа с тем же путём/текстом).
    fn duplicate_tab(&mut self, idx: usize) {
        let Some(doc) = self.documents.get(idx).cloned() else {
            return;
        };
        // Копируем документ как новый (независимый, dirty=false).
        let mut copy = doc;
        copy.clear_dirty();
        self.documents.insert(idx + 1, copy);
        self.active = idx + 1;
        self.editor_state = editor::editor_state_for(&self.documents[self.active]);
        self.push_status("Вкладка дублирована".to_string());
    }

    /// Стартовый экран: действия (открыть проект/файл, создать проект)
    /// и список недавних проектов. Показывается, пока нет открытых
    /// документов.
    fn render_startup_screen(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(48.0);
            ui.heading("RustStudio");
            ui.label(
                egui::RichText::new("Нативная IDE на Rust — редактор, запуск, отладка")
                    .small()
                    .color(self.theme.hint),
            );
            ui.add_space(20.0);
            ui.horizontal(|ui| {
                let resp = ui.button("📂 Открыть проект");
                if resp.clicked() {
                    self.open_project_dialog = Some(OpenProjectDialog {
                        path: String::new(),
                        create: false,
                        status: String::new(),
                    });
                }
                let resp = ui.button("📄 Открыть файл");
                if resp.clicked() {
                    self.show_quick_open = true;
                    self.quick_open_page = 0;
                    self.quick_open_index = 0;
                    self.quick_open_query.clear();
                }
                let resp = ui.button("✨ Создать проект");
                if resp.clicked() {
                    self.open_project_dialog = Some(OpenProjectDialog {
                        path: String::new(),
                        create: true,
                        status: String::new(),
                    });
                }
            });
            ui.add_space(24.0);
            // Недавние проекты — клик открывает проект.
            let recent: Vec<PathBuf> = self.recent_projects.clone();
            if !recent.is_empty() {
                ui.heading("Недавние проекты");
                ui.vertical(|ui| {
                    for p in &recent {
                        let resp = ui.selectable_label(false, p.display().to_string());
                        if resp.clicked() {
                            self.open_project_dir(p.clone());
                        }
                    }
                });
            }
            ui.add_space(24.0);
            ui.label(
                egui::RichText::new("Горячие клавиши: Ctrl+S — сохранить, Ctrl+F — поиск, Ctrl+P — открыть файл, F5 — запуск, Ctrl+W — закрыть вкладку")
                    .small()
                    .color(self.theme.hint),
            );
        });
    }

    /// Отрисовать диалог «Открыть проект»: ввод пути, обход каталогов
    /// и создание каталога для нового проекта.
    fn render_open_project_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.open_project_dialog.take() else {
            return;
        };
        let mut confirmed: Option<PathBuf> = None;
        let mut cancelled = false;
        egui::Window::new("Открыть проект")
            .resizable(false)
            .show(ctx, |ui| {
                ui.label("Путь к проекту:");
                ui.add(
                    egui::TextEdit::singleline(&mut dialog.path)
                        .desired_width(340.0)
                        .hint_text("Например: ~/projects/myapp"),
                );
                // Обзор подкаталогов введённого пути.
                let browse = PathBuf::from(&dialog.path);
                let mut entries: Vec<PathBuf> = Vec::new();
                if browse.is_dir() {
                    if let Ok(read) = std::fs::read_dir(&browse) {
                        for e in read.flatten() {
                            if e.path().is_dir() {
                                entries.push(e.path());
                            }
                        }
                    }
                }
                entries.sort();
                if !dialog.status.is_empty() {
                    ui.label(
                        egui::RichText::new(&dialog.status)
                            .small()
                            .color(self.theme.error),
                    );
                }
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .max_height(160.0)
                    .show(ui, |ui| {
                        // Предок — «..».
                        if browse.parent().is_some() {
                            let resp = ui.selectable_label(false, ".. (над текущим каталогом)");
                            if resp.clicked() {
                                if let Some(parent) = browse.parent() {
                                    dialog.path = parent.display().to_string();
                                }
                            }
                        }
                        for e in &entries {
                            let resp = ui.selectable_label(false, e.display().to_string());
                            if resp.clicked() {
                                dialog.path = e.display().to_string();
                            }
                        }
                        if entries.is_empty() && browse.parent().is_none() {
                            ui.label(
                                egui::RichText::new("Подкаталогов нет")
                                    .small()
                                    .color(self.theme.hint),
                            );
                        }
                    });
                ui.add_space(4.0);
                if dialog.create {
                    ui.checkbox(&mut dialog.create, "Создать каталог, если не существует");
                }
                ui.horizontal(|ui| {
                    if ui.button("Открыть").clicked() {
                        let dir = PathBuf::from(&dialog.path);
                        if dialog.create {
                            if let Err(e) = std::fs::create_dir_all(&dir) {
                                dialog.status = format!("Ошибка создания каталога: {e}");
                                return;
                            }
                        }
                        if !dir.is_dir() {
                            dialog.status = "Каталог не найден".to_string();
                            return;
                        }
                        confirmed = Some(dir);
                    }
                    if ui.button("Отмена").clicked() {
                        cancelled = true;
                    }
                });
            });
        if cancelled {
            self.open_project_dialog = None;
        } else if let Some(dir) = confirmed {
            self.open_project_dialog = None;
            self.open_project_dir(dir);
        } else {
            self.open_project_dialog = Some(dialog);
        }
    }
}

/// Отправить список команд в сессию отладки (через stdin процесса).
///
/// Отдельная функция, чтобы избежать конфликта заимствований: `job` —
/// `&mut DebugJob`, а методы `&mut self` нельзя вызывать параллельно.
fn send_debug_commands_to_job(job: &mut DebugJob, commands: &[String]) {
    if let Some(stdin) = job.stdin.as_mut() {
        for cmd in commands {
            let _ = stdin.write_all(cmd.as_bytes());
            let _ = stdin.write_all(b"\n");
        }
        let _ = stdin.flush();
    }
}

impl eframe::App for RustStudioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut Frame) {
        // Гарантируем безопасное состояние перед любым отрисовкой/обращением:
        // индексы в пределах, документов хотя бы один — чтобы приложение
        // не могло упасть из-за ставшего невалидным индекса.
        self.ensure_valid_state();
        // Обрабатываем горячие клавиши.
        self.handle_shortcuts(ctx);
        // Собираем вывод и проверяем завершение запущенных программ.
        self.poll_runs();
        // Собираем вывод PTY-терминала (реального shell) в транскрипт.
        self.drain_pty();
        // Собираем вывод сессии отладки и фиксируем приостановку pdb.
        self.poll_debug();
        // LSP: обработать результат автодополнения и статус сервера.
        self.lsp_poll_completion();
        self.lsp_poll_status();
        // Автосохранение (периодическое).
        self.tick_autosave();

        // Применяем темную тему.
        ctx.set_visuals(egui::Visuals::dark());

        // Масштаб интерфейса: умножаем шрифты всех text-стилей UI на
        // `ui_scale`, чтобы масштабировались меню, кнопки и панели, а не
        // только редактор. Применяем каждый кадр заново от базовых значений,
        // чтобы не накапливалось.
        {
            let scale = self.ui_scale.clamp(0.8, 1.6);
            let base = egui::style::default_text_styles();
            ctx.all_styles_mut(|style| {
                for (ts, font_id) in base.iter() {
                    if let Some(cur) = style.text_styles.get_mut(ts) {
                        cur.size = font_id.size * scale;
                    }
                }
            });
        }

        // ---- Меню (верхняя панель) ----
        // Раскрывается меню и компактная панель инструментов: десятки
        // мелких кнопок заменены на меню «Файл, Правка, Вид, Поиск,
        // Запуск, Отладка, Настройки, Помощь» и четыре основные кнопки
        // на панели (открыть проект, сохранить, запустить, остановить).
        egui::TopBottomPanel::top("menu_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("RustStudio").strong());
                ui.add_space(4.0);

                // ---------------- Файл ----------------
                let _ = ui.menu_button("Файл", |ui| {
                    if ui.button("Открыть проект…").clicked() {
                        self.open_project_dialog = Some(OpenProjectDialog {
                            path: String::new(),
                            create: false,
                            status: String::new(),
                        });
                    }
                    if ui.button("Открыть файл…").clicked() {
                        self.show_quick_open = true;
                        self.quick_open_page = 0;
                        self.quick_open_index = 0;
                        self.quick_open_query.clear();
                    }
                    ui.separator();
                    if ui.button("Новый файл").clicked() {
                        self.start_new_file();
                    }
                    if ui.button("Сохранить").clicked() {
                        self.save_active();
                    }
                    if ui.button("Сохранить как…").clicked() {
                        self.start_save_as_dialog();
                    }
                    if ui.button("Сохранить все").clicked() {
                        self.save_all();
                    }
                    ui.separator();
                    if ui.button("Закрыть вкладку").clicked() {
                        self.request_close(self.active);
                    }
                    if ui.button("Закрыть все вкладки").clicked() {
                        self.close_all_tabs();
                    }
                    if ui.button("Дублировать вкладку").clicked() {
                        self.duplicate_tab(self.active);
                    }
                    ui.separator();
                    if ui.button("Закрыть проект").clicked() {
                        self.close_project();
                    }
                    if ui.button("Выйти").clicked() {
                        // Не теряем несохранённые файлы: при наличии
                        // черных вкладок предложим сначала сохранить.
                        let dirty = self
                            .documents
                            .iter()
                            .any(|d| d.is_dirty());
                        if dirty {
                            self.push_status(
                                "Сначала сохраните несохранённые вкладки — выход прерван"
                                    .to_string(),
                            );
                        } else {
                            std::process::exit(0);
                        }
                    }
                });

                // ---------------- Правка ----------------
                let _ = ui.menu_button("Правка", |ui| {
                    if ui.button("Отменить (Ctrl+Z)").clicked() {
                        self.edit_undo();
                    }
                    if ui.button("Повторить (Ctrl+Y)").clicked() {
                        self.edit_redo();
                    }
                    ui.separator();
                    if ui.button("Копировать (Ctrl+C)").clicked() {
                        self.edit_copy(ui);
                    }
                    if ui.button("Вырезать (Ctrl+X)").clicked() {
                        self.edit_cut(ui);
                    }
                    if ui.button("Выделить всё (Ctrl+A)").clicked() {
                        self.edit_select_all();
                    }
                    ui.separator();
                    if ui.button("Найти (Ctrl+F)").clicked() {
                        self.show_search = !self.show_search;
                        self.persist_settings();
                        self.push_status(format!("Панель поиска: {}", self.show_search));
                    }
                    if ui.button("Заменить (Ctrl+H)").clicked() {
                        self.show_search = true;
                        self.persist_settings();
                    }
                    ui.separator();
                    if ui.button("Перейти к строке (Ctrl+G)").clicked() {
                        self.show_goto = true;
                    }
                    if ui.button("Переименовать (F2)").clicked() {
                        self.show_rename = true;
                    }
                    ui.separator();
                    if ui.button("Строку вверх (Alt+↑)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            if !doc.move_line_up() {
                                self.push_status("Невозможно переместить строку вверх".to_string());
                            }
                        }
                    }
                    if ui.button("Строку вниз (Alt+↓)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            if !doc.move_line_down() {
                                self.push_status("Невозможно переместить строку вниз".to_string());
                            }
                        }
                    }
                    if ui.button("Копировать вверх (Ctrl+Shift+↑)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            if !doc.copy_line_up() {
                                self.push_status("Невозможно скопировать строку вверх".to_string());
                            }
                        }
                    }
                    if ui.button("Копировать вниз (Ctrl+Shift+↓)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            if !doc.copy_line_down() {
                                self.push_status("Невозможно скопировать строку вниз".to_string());
                            }
                        }
                    }
                    if ui.button("Комментарий (Ctrl+/)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            crate::editor::toggle_line_comments(doc);
                        }
                    }
                    if ui.button("Отступить (Ctrl+])").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            crate::editor::indent_lines(doc, 1);
                        }
                    }
                    if ui.button("Отступить назад (Ctrl+[)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            crate::editor::indent_lines(doc, -1);
                        }
                    }
                    if ui.button("Следующее совпадение (Ctrl+Shift+D)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            if !crate::editor::add_next_occurrence(doc) {
                                self.push_status("Нет совпадений слова под курсором".to_string());
                            }
                        }
                    }
                    if ui.button("Свернуть блок (Ctrl+Shift+[)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            if let Some(sel) = doc.selections().first() {
                                crate::editor::toggle_fold_at(doc, sel.start());
                            }
                        }
                    }
                    if ui.button("Свернуть все блоки").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            crate::editor::fold_all(doc);
                        }
                    }
                    ui.separator();
                    if ui.button("Удалить строки (Ctrl+Shift+K)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            crate::editor::delete_lines(doc);
                        }
                    }
                    if ui.button("Дублировать строки (Ctrl+D)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            crate::editor::duplicate_lines(doc);
                        }
                    }
                    if ui.button("Форматировать документ (Ctrl+Shift+F)").clicked() {
                        if let Some(doc) = self.active_doc_mut() {
                            crate::editor::format_document(doc);
                            doc.mark_dirty();
                            self.push_status("Документ отформатирован".to_string());
                        }
                    }
                });

                // ---------------- Вид (отображение редактора) ----------------
                let _ = ui.menu_button("Вид", |ui| {
                    if ui.button("Миникарта").clicked() {
                        self.show_minimap = !self.show_minimap;
                        self.persist_settings();
                        self.push_status(format!("Миникарта: {}", self.show_minimap));
                    }
                    if ui.button("Хлебные крошки").clicked() {
                        self.show_breadcrumbs = !self.show_breadcrumbs;
                        self.persist_settings();
                        self.push_status(format!("Хлебные крошки: {}", self.show_breadcrumbs));
                    }
                    if ui.button("Номерация строк").clicked() {
                        self.show_line_numbers = !self.show_line_numbers;
                        self.persist_settings();
                    }
                    if ui.button("Маркеры свопов").clicked() {
                        self.show_fold_markers = !self.show_fold_markers;
                        self.persist_settings();
                    }
                    if ui.button("Маркеры закладок").clicked() {
                        self.show_bookmark_markers = !self.show_bookmark_markers;
                        self.persist_settings();
                    }
                    ui.separator();
                    if ui.button("Подсветка синтаксиса").clicked() {
                        self.syntax_highlight = !self.syntax_highlight;
                        self.persist_settings();
                    }
                    if ui.button("Подсветка строки курсора").clicked() {
                        self.cursor_line_highlight = !self.cursor_line_highlight;
                        self.persist_settings();
                    }
                    ui.separator();
                    if ui.button("Сплит-редактор").clicked() {
                        self.toggle_split();
                        self.persist_settings();
                    }
                    if ui.button("Ориентация сплита").clicked() {
                        self.toggle_split_orientation();
                        self.persist_settings();
                    }
                    if ui.button("Синхронная прокрутка").clicked() {
                        self.sync_split_scroll = !self.sync_split_scroll;
                        self.persist_settings();
                        self.push_status(format!(
                            "Синхронная прокрутка сплита: {}",
                            self.sync_split_scroll
                        ));
                    }
                    if ui.button("Перенос строк").clicked() {
                        self.word_wrap = !self.word_wrap;
                        self.persist_settings();
                        self.push_status(format!("Перенос строк: {}", self.word_wrap));
                    }
                });

                // ---------------- Проект ----------------
                let _ = ui.menu_button("Проект", |ui| {
                    if ui.button("Открыть проект…").clicked() {
                        self.open_project_dialog = Some(OpenProjectDialog {
                            path: String::new(),
                            create: false,
                            status: String::new(),
                        });
                    }
                    if ui.button("Открыть другой проект…").clicked() {
                        self.open_project_dialog = Some(OpenProjectDialog {
                            path: String::new(),
                            create: false,
                            status: String::new(),
                        });
                    }
                    ui.separator();
                    if ui.button("Обновить обозреватель").clicked() {
                        self.refresh_tree();
                        self.refresh_git_status();
                        self.push_status("Обозреватель обновлён".to_string());
                    }
                    if ui.button("Свойства проекта").clicked() {
                        self.show_project_properties();
                    }
                    if ui.button("Закрыть проект").clicked() {
                        self.close_project();
                    }
                    ui.separator();
                    if ui.button("Профиль сборки…").clicked() {
                        self.show_profile_dialog = true;
                    }
                });

                // ---------------- Сборка ----------------
                let _ = ui.menu_button("Сборка", |ui| {
                    if ui.button("Собрать (Ctrl+Shift+B)").clicked() {
                        self.cargo_build();
                    }
                    if ui.button("Пересобрать").clicked() {
                        self.cargo_rebuild();
                    }
                    if ui.button("Собрать и запустить").clicked() {
                        self.cargo_build_and_run();
                    }
                    ui.separator();
                    if ui.button("Проверка (cargo check)").clicked() {
                        self.cargo_check();
                    }
                    if ui.button("Тесты (cargo test)").clicked() {
                        self.cargo_test();
                    }
                    if ui.button("Запустить (cargo run)").clicked() {
                        self.cargo_run();
                    }
                    if ui.button("Запустить артефакт").clicked() {
                        self.run_last_artifact();
                    }
                    ui.separator();
                    if ui.button("Цели Cargo…").clicked() {
                        self.show_cargo_target_dialog = true;
                        if self.cargo_workspace.is_none() && self.cargo_detect_rx.is_none() {
                            self.detect_cargo_workspace();
                        }
                    }
                    if ui.button("Параметры запуска…").clicked() {
                        self.show_run_settings_dialog = true;
                    }
                    ui.separator();
                    if ui.button("Очистить (cargo clean)").clicked() {
                        self.cargo_clean();
                    }
                    if ui.button("Остановить").clicked() {
                        self.stop_all_runs();
                    }
                    ui.separator();
                    if ui.button("Панель проблем").clicked() {
                        self.show_terminal = true;
                        self.bottom_tab = BottomTab::Problems;
                    }
                    if ui.button("Панель вывода").clicked() {
                        self.show_terminal = true;
                        self.bottom_tab = BottomTab::Output;
                        self.persist_settings();
                    }
                });

                // ---------------- Отладка ----------------
                let _ = ui.menu_button("Отладка", |ui| {
                    if ui.button("Запустить отладку (F5)").clicked() {
                        self.start_debug_session();
                        self.push_status("Запуск отладки".to_string());
                    }
                    if ui.button("Продолжить (F9)").clicked() {
                        self.debug_step(crate::pdb::StepAction::Continue);
                    }
                    if ui.button("Шаг (F10)").clicked() {
                        self.debug_step(crate::pdb::StepAction::Step);
                    }
                    if ui.button("Внутрь (F11)").clicked() {
                        self.debug_step(crate::pdb::StepAction::Next);
                    }
                    if ui.button("Из (Shift+F11)").clicked() {
                        self.debug_step(crate::pdb::StepAction::Return);
                    }
                    if ui.button("Стоп (Shift+F5)").clicked() {
                        self.stop_debug();
                        self.push_status("Остановка отладки".to_string());
                    }
                    ui.separator();
                    if ui.button("Точка останова").clicked() {
                        self.toggle_breakpoint_at_cursor();
                    }
                    if ui.button("Показать панель").clicked() {
                        self.show_debugger = !self.show_debugger;
                        self.persist_settings();
                    }
                });

                // ---------------- Инструменты ----------------
                let _ = ui.menu_button("Инструменты", |ui| {
                    let light = self.theme == crate::theme::light_theme();
                    if ui.button(if light { "Тёмная тема" } else { "Светлая тема" }).clicked() {
                        self.theme = if self.theme == Theme::default() {
                            crate::theme::light_theme()
                        } else {
                            Theme::default()
                        };
                        self.persist_settings();
                        self.push_status("Тема переключена".to_string());
                    }
                    if ui.button("Шрифт: +").clicked() {
                        self.font_size = (self.font_size + 1.0).min(28.0);
                        self.persist_settings();
                        self.push_status(format!("Шрифт: {:.0}", self.font_size));
                    }
                    if ui.button("Шрифт: −").clicked() {
                        self.font_size = (self.font_size - 1.0).max(10.0);
                        self.persist_settings();
                        self.push_status(format!("Шрифт: {:.0}", self.font_size));
                    }
                    if ui.button("Масштаб интерфейса: +").clicked() {
                        self.ui_scale = (self.ui_scale + 0.1).min(1.6);
                        self.persist_settings();
                        self.push_status(format!("Масштаб интерфейса: {:.1}", self.ui_scale));
                    }
                    if ui.button("Масштаб интерфейса: −").clicked() {
                        self.ui_scale = (self.ui_scale - 0.1).max(0.8);
                        self.persist_settings();
                        self.push_status(format!("Масштаб интерфейса: {:.1}", self.ui_scale));
                    }
                    ui.separator();
                    if ui.button("Авто-отступы").clicked() {
                        self.auto_indent = !self.auto_indent;
                        self.persist_settings();
                        self.push_status(format!("Авто-отступы: {}", self.auto_indent));
                    }
                    if ui.button("Автозакрытие скобок").clicked() {
                        self.auto_close_brackets = !self.auto_close_brackets;
                        self.persist_settings();
                        self.push_status(format!(
                            "Автозакрытие скобок: {}",
                            self.auto_close_brackets
                        ));
                    }
                    if ui.button("Подсветка парных скобок").clicked() {
                        self.bracket_highlight = !self.bracket_highlight;
                        self.persist_settings();
                    }
                    if ui.button("Подсветка слова").clicked() {
                        self.word_highlight_enabled = !self.word_highlight_enabled;
                        self.persist_settings();
                    }
                    if ui.button("Подсветка пробелов в строке").clicked() {
                        self.trailing_ws_highlight = !self.trailing_ws_highlight;
                        self.persist_settings();
                    }
                    if ui.button("Форматирование при сохранении").clicked() {
                        self.format_on_save = !self.format_on_save;
                        self.persist_settings();
                    }
                    if ui.button("Автоскролл терминала").clicked() {
                        self.terminal_autoscroll = !self.terminal_autoscroll;
                        self.persist_settings();
                    }
                    if ui.button("Скрытые файлы").clicked() {
                        self.show_hidden = !self.show_hidden;
                        self.refresh_tree();
                        self.persist_settings();
                        self.push_status(format!("Скрытые файлы: {}", self.show_hidden));
                    }
                    ui.separator();
                    if ui.button("Проверка среды").clicked() {
                        self.check_environment();
                    }
                    if ui.button("Палитра команд (Ctrl+Shift+P)").clicked() {
                        self.show_palette = true;
                        self.palette_query.clear();
                        self.palette_index = 0;
                    }
                    if ui.button("Сохранить настройки").clicked() {
                        self.persist_settings();
                        self.push_status("Настройки сохранены".to_string());
                    }
                });

                // ---------------- Окно (панели и расположение) ----------------
                let _ = ui.menu_button("Окно", |ui| {
                    if ui.button("Обозреватель").clicked() {
                        self.show_explorer = !self.show_explorer;
                        self.persist_settings();
                        self.push_status(format!("Обозреватель: {}", self.show_explorer));
                    }
                    if ui.button("Символы").clicked() {
                        self.show_symbols = !self.show_symbols;
                        self.persist_settings();
                    }
                    if ui.button("Закладки").clicked() {
                        self.show_bookmarks = !self.show_bookmarks;
                        self.persist_settings();
                    }
                    if ui.button("Задачи").clicked() {
                        self.show_tasks = !self.show_tasks;
                        self.persist_settings();
                    }
                    if ui.button("Панель команд").clicked() {
                        self.show_terminal = !self.show_terminal;
                        self.persist_settings();
                    }
                    if ui.button("Панель отладки").clicked() {
                        self.show_debugger = !self.show_debugger;
                        self.persist_settings();
                    }
                    if ui.button("Панель поиска").clicked() {
                        self.show_search = !self.show_search;
                        self.persist_settings();
                    }
                    ui.separator();
                    if ui.button("Свернуть панели").clicked() {
                        self.show_explorer = false;
                        self.show_minimap = false;
                        self.show_symbols = false;
                        self.show_bookmarks = false;
                        self.show_tasks = false;
                        self.show_debugger = false;
                        self.show_breadcrumbs = false;
                        self.persist_settings();
                        self.push_status("Панели свернуты — откройте нужную во вкладке Окно".to_string());
                    }
                    if ui.button("Сбросить расположение").clicked() {
                        self.reset_layout();
                    }
                });

                // ---------------- Помощь ----------------
                let _ = ui.menu_button("Помощь", |ui| {
                    if ui.button("О приложении").clicked() {
                        self.push_status(
                            "RustStudio — нативная IDE на Rust (egui). Редактор, подсветка, запуск, отладка pdb."
                                .to_string(),
                        );
                    }
                    if ui.button("Краткая справка").clicked() {
                        self.push_status(
                            "Ctrl+S — сохранить, Ctrl+F — поиск, Ctrl+P — открыть файл, F5 — запуск/отладка, Ctrl+Shift+B — сборка, Ctrl+W — закрыть вкладку"
                                .to_string(),
                        );
                    }
                    if ui.button("Проверка среды").clicked() {
                        self.check_environment();
                    }
                });

                ui.separator();

                // ---------------- Панель инструментов ----------------
                // VS-подобная компактная панель: открыть/сохранить,
                // профиль сборки, сборка, запуск и останов.
                let resp = ui.button("📂 Открыть проект");
                if resp.clicked() {
                    self.open_project_dialog = Some(OpenProjectDialog {
                            path: String::new(),
                            create: false,
                            status: String::new(),
                        });
                }
                resp.on_hover_text("Выбрать каталог проекта (Файл → Открыть проект…)");
                let resp = ui.button("💾 Сохранить");
                if resp.clicked() {
                    self.save_active();
                }
                resp.on_hover_text("Сохранить активный файл (Ctrl+S)");
                // Профиль сборки (Debug / Release) — меню переключения.
                let profile_label = self.build_profile.clone();
                let resp = ui.menu_button(&profile_label, |ui| {
                    if ui.button("Debug").clicked() {
                        self.build_profile = "Debug".to_string();
                        self.persist_settings();
                        self.push_status("Профиль сборки: Debug".to_string());
                    }
                    if ui.button("Release").clicked() {
                        self.build_profile = "Release".to_string();
                        self.persist_settings();
                        self.push_status("Профиль сборки: Release".to_string());
                    }
                });
                resp.response
                    .on_hover_text("Профиль сборки Cargo (Debug / Release)");
                let resp = ui.button("🔨 Сборка");
                if resp.clicked() {
                    self.cargo_build();
                }
                resp.on_hover_text("Сборка проекта (cargo build, Ctrl+Shift+B)");
                let resp = ui.button("▶ Запустить");
                if resp.clicked() {
                    self.run_active_file();
                }
                resp.on_hover_text("Запустить активный файл (F5)");
                let resp = ui.button("⏹ Остановить");
                if resp.clicked() {
                    self.stop_all_runs();
                }
                resp.on_hover_text("Остановить запущенные программы и отладку");
            });
        });

        // ---- Хлебные крошки (кликабельные — клик переходит к строке) ----
        if self.show_breadcrumbs {
            if let Some(doc) = self.active_doc() {
            let crumbs = pyintel::breadcrumbs(doc.text(), self.editor_state.scroll_row);
            if !crumbs.is_empty() {
                let mut jump_row: Option<usize> = None;
                egui::TopBottomPanel::top("breadcrumbs").show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (i, c) in crumbs.iter().enumerate() {
                            if i > 0 {
                                ui.label(" › ");
                            }
                            // Последняя крошка подсвечивается, остальные — кликабельны.
                            let last = i == crumbs.len() - 1;
                            if ui
                                .selectable_label(
                                    last,
                                    format!("{}{}", c.0, if last { " ●" } else { "" }),
                                )
                                .clicked()
                            {
                                jump_row = Some(c.1);
                            }
                        }
                    });
                });
                // Клик — переход к строке крошки.
                if let Some(row) = jump_row {
                    self.jump_to_row(row + 1, 0);
                }
            }
            }
        }

        // ---- Панель поиска/замены ----
        if self.show_search {
            egui::TopBottomPanel::top("search_panel")
                .resizable(true)
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Поиск:");
                        let mut q = self.search_panel.query.clone();
                        if ui
                            .add(egui::TextEdit::singleline(&mut q).desired_width(200.0))
                            .changed()
                        {
                            self.search_panel.query = q;
                        }
                        ui.checkbox(&mut self.search_panel.options.case_insensitive, "Агл");
                        ui.checkbox(&mut self.search_panel.options.use_regex, "Regex");
                        ui.checkbox(&mut self.search_panel.options.whole_word, "Слово");
                        ui.checkbox(&mut self.search_project_mode, "По проекту");
                        if ui.button("Найти").clicked() {
                            self.run_search();
                        }
                        if ui.button("Следующее").clicked() {
                            self.next_match(false);
                        }
                        if ui.button("Предыдущее").clicked() {
                            self.next_match(true);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Замена:");
                        let mut r = self.search_panel.replacement.clone();
                        if ui
                            .add(egui::TextEdit::singleline(&mut r).desired_width(200.0))
                            .changed()
                        {
                            self.search_panel.replacement = r;
                        }
                        if ui.button("Заменить").clicked() {
                            self.run_replace();
                        }
                        if ui.button("Заменить все").clicked() {
                            self.replace_all_project();
                        }
                    });
                    // Подтверждение проектной замены (перезапись файлов).
                    if self.confirm_replace_all {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(
                                    "⚠ Замена по проекту перезапишет файлы на диске"
                                        .to_string(),
                                )
                                .small()
                                .color(self.theme.warning),
                            );
                            if ui.button("Подтвердить замену").clicked() {
                                self.replace_all_project();
                            }
                            if ui.button("Отмена").clicked() {
                                self.confirm_replace_all = false;
                            }
                        });
                    }
                    // Список результатов поиска с кликом-переходом.
                    if !self.search_results.is_empty() {
                        ui.separator();
                        ui.label(format!("Найдено: {}", self.search_results.len()));
                        // Клонируем результаты — клики вызывают &mut self.
                        let results = self.search_results.clone();
                        egui::ScrollArea::vertical()
                            .max_height(180.0)
                            .show(ui, |ui| {
                                for m in &results {
                                    let short = short_path(&self.root, &m.path);
                                    let label = format!("{}:{}  {}", short, m.row, truncate(&m.text, 60));
                                    if ui.selectable_label(false, label).clicked() {
                                        self.jump_to_search_match(m);
                                    }
                                }
                            });
                    }
                });
        }

        // ---- Панель слева: обозреватель файлов ----
        if self.show_explorer {
        egui::SidePanel::left("explorer")
            .resizable(true)
            .default_width(220.0)
            .show(ctx, |ui| {
                ui.heading("Обозреватель");
                ui.horizontal(|ui| {
                    if ui.small_button("＋Ф").clicked() {
                        self.start_new_file();
                    }
                    if ui.small_button("＋Д").clicked() {
                        self.start_new_dir();
                    }
                    if ui.small_button("Переим").clicked() {
                        self.start_rename();
                    }
                    if ui.small_button("🗑").clicked() {
                        self.delete_selected();
                    }
                });
                // Подтверждение удаления (деструктивная операция).
                if let Some(p) = self.confirm_delete.clone() {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(
                                format!("⚠ Удаление «{}»", p.display()),
                            )
                            .small()
                            .color(self.theme.warning),
                        );
                        if ui.button("Подтвердить").clicked() {
                            self.perform_delete(p);
                        }
                        if ui.button("Отмена").clicked() {
                            self.confirm_delete = None;
                        }
                    });
                }
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Фильтр").small().color(self.theme.hint));
                    let mut filter = self.explorer_filter.clone();
                    egui::TextEdit::singleline(&mut filter)
                        .desired_width(140.0)
                        .show(ui);
                    self.explorer_filter = filter;
                });
                egui::ScrollArea::vertical().show(ui, |ui| {
                    self.render_file_tree(ui);
                });
            });
        }

        // ---- Быстрое открытие файлов (Ctrl+P) ----
        if self.show_quick_open {
            // Сначала соберём данные без ссылок на self (чтобы не конфликтовали
            // взаимные захваты приложений в UI-closure).
            let panel_color = self.theme.panel_background;
            let muted_color = self.theme.hint;
            let accent_color = self.theme.accent;
            let text_color = self.theme.text;
            let mut query = self.quick_open_query.clone();
            let page = self.quick_open_page;
            let index = self.quick_open_index;
            let mut all = self.recent_files.clone();
            for p in crate::filetree::list_files(&self.root) {
                if !all.contains(&p) {
                    all.push(p);
                }
            }
            let matches = filter_files_by_name(&all, &query);
            let per_page = 10;
            let start = page * per_page;

            // Утилиты: определение иконки по расширению.
            let icon_for = |p: &PathBuf| -> String {
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match ext.as_str() {
                    "rs" => "🦀",
                    "py" => "🐍",
                    "js" | "ts" => "📜",
                    "json" => "⚙️",
                    "md" => "📝",
                    "toml" => "📋",
                    "txt" => "📄",
                    "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" => "🖼️",
                    _ => "📄",
                }
                .to_string()
            };

            // Результат UI: новая строка запроса и выбранный путь.
            let mut new_query: Option<String> = None;
            let mut new_page: Option<usize> = None;
            let mut new_index: Option<usize> = None;
            let mut chosen: Option<PathBuf> = None;
            let mut close = false;

            egui::TopBottomPanel::top("quick_open")
                .frame(egui::Frame::new().fill(panel_color))
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.heading(" Быстрое открытие  ");
                        ui.label(
                            egui::RichText::new("Ctrl+P — поиск, ↑↓ — выбор, Enter — открыть")
                                .small()
                                .color(muted_color),
                        );
                    });
                    ui.separator();

                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    // Навигация стрелками по списку.
                    let nav = if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                        Some(1)
                    } else if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                        Some(-1)
                    } else {
                        None
                    };
                    if let Some(delta) = nav {
                        if !matches.is_empty() {
                            new_index = Some(((index as i64 + delta).rem_euclid(matches.len() as i64)) as usize);
                        }
                    }
                    egui::TextEdit::singleline(&mut query)
                        .id(egui::Id::new("quick_open_input"))
                        .vertical_align(egui::Align::Center)
                        .show(ui);
                    if enter && index < matches.len() {
                        if let Some(p) = matches.get(index) {
                            chosen = Some(p.clone());
                        }
                    }
                    new_query = Some(query.clone());

                    if start < matches.len() {
                        let end = ((page + 1) * per_page).min(matches.len());
                        for (i, p) in matches.iter().enumerate().skip(start).take(end - start) {
                            let name = p
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let label = format!("{} {}", icon_for(p), name);
                            let active = i == index;
                            ui.set_min_height(ROW_HEIGHT + 4.0);
                            let rich = egui::RichText::new(&label)
                                .monospace()
                                .color(if active { accent_color } else { text_color });
                            let rich = if active { rich.strong() } else { rich };
                            let resp = ui.label(rich);
                            if resp.clicked() {
                                new_query = Some(query.clone());
                                new_index = Some(i);
                                chosen = matches.get(i).cloned();
                            }
                        }

                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(format!("Совпадений: {}", matches.len()))
                                    .small()
                                    .color(muted_color),
                            );
                            ui.add_space(8.0);
                            if ui.small_button("◀").clicked() && page > 0 {
                                new_page = Some(page - 1);
                                new_index = Some(0);
                            }
                            if ui.small_button("▶").clicked()
                                && (page + 1) * per_page < matches.len()
                            {
                                new_page = Some(page + 1);
                                new_index = Some(0);
                            }
                            ui.add_space(8.0);
                            if ui.small_button("✕").clicked() {
                                close = true;
                            }
                        });
                    }
                });

            // Применение результатов.
            if close {
                self.show_quick_open = false;
            }
            if let Some(q) = new_query {
                self.quick_open_query = q;
            }
            if let Some(pg) = new_page {
                self.quick_open_page = pg;
            }
            if let Some(ix) = new_index {
                self.quick_open_index = ix;
            }
            if let Some(p) = chosen {
                self.quick_open_page = 0;
                self.show_quick_open = false;
                let _ = self.open_file(&p);
            }
        }

        // ---- Палитра команд (Ctrl+Shift+P) ----
        if self.show_palette {
            let panel_color = self.theme.panel_background;
            let muted_color = self.theme.hint;
            let accent_color = self.theme.accent;
            let text_color = self.theme.text;
            let mut query = self.palette_query.clone();
            let index = self.palette_index;
            let commands = self.palette_commands(&query);

            let mut new_query: Option<String> = None;
            let mut new_index: Option<usize> = None;
            let mut chosen: Option<usize> = None;
            let mut close = false;

            egui::TopBottomPanel::top("command_palette")
                .frame(egui::Frame::new().fill(panel_color))
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.heading(" Палитра команд  ");
                        ui.label(
                            egui::RichText::new("Ctrl+Shift+P — список действий, Enter — выполнить")
                                .small()
                                .color(muted_color),
                        );
                    });
                    ui.separator();

                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    // Навигация стрелками по списку команд.
                    let nav = if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                        Some(1)
                    } else if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                        Some(-1)
                    } else {
                        None
                    };
                    if let Some(delta) = nav {
                        if !commands.is_empty() {
                            new_index =
                                Some(((index as i64 + delta).rem_euclid(commands.len() as i64)) as usize);
                        }
                    }
                    egui::TextEdit::singleline(&mut query)
                        .id(egui::Id::new("palette_input"))
                        .vertical_align(egui::Align::Center)
                        .show(ui);
                    if enter && index < commands.len() {
                        chosen = Some(index);
                    }
                    new_query = Some(query.clone());

                    if index < commands.len() {
                        for (i, cmd) in commands.iter().enumerate() {
                            let active = i == index;
                            ui.set_min_height(ROW_HEIGHT + 4.0);
                            let resp = ui.label(
                                egui::RichText::new(cmd.label())
                                    .monospace()
                                    .color(if active { accent_color } else { text_color }),
                            );
                            if resp.clicked() {
                                new_index = Some(i);
                                chosen = Some(i);
                            }
                        }

                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(format!("Команд: {}", commands.len()))
                                    .small()
                                    .color(muted_color),
                            );
                            ui.add_space(8.0);
                            if ui.small_button("✕").clicked() {
                                close = true;
                            }
                        });
                    }
                });

            if close {
                self.show_palette = false;
            }
            if let Some(q) = new_query {
                self.palette_query = q;
            }
            if let Some(ix) = new_index {
                self.palette_index = ix;
            }
            if let Some(idx) = chosen {
                self.show_palette = false;
                if let Some(cmd) = commands.get(idx) {
                    self.run_palette_command(*cmd);
                }
            }
        }

        // ---- Центральная панель: вкладки + редактор ----
        egui::CentralPanel::default().show(ctx, |ui| {
            // Стартовый экран показывается, пока нет открытого реального
            // файла: либо документов нет, либо остался только пустой
            // placeholder (без пути) — такой же, как после запуска без
            // файлов. При открытии файла/проекта переходит к редактору.
            let no_real_file = self.documents.is_empty()
                || (self.documents.len() == 1 && self.documents[0].path().is_none());
            if no_real_file {
                // Стартовый экран: действия и список недавних проектов.
                self.render_startup_screen(ui);
                return;
            }
            self.render_tab_bar(ui);
            ui.separator();
            if self.split_active {
                self.render_split_editor(ui);
            } else {
                self.render_editor(ui);
            }
        });

        // ---- Миникарта (справа) ----
        if self.show_minimap {
            if let Some(doc) = self.active_doc() {
            let mm = editor::minimap_data(doc, &self.theme);
            egui::SidePanel::right("minimap")
                .resizable(true)
                .default_width(60.0)
                .show(ctx, |ui| {
                    ui.heading("Миникарта");
                    self.render_minimap(ui, &mm);
                });
        }

        }

        // ---- Панель символов (справа) ----
        if self.show_symbols {
            if let Some(doc) = self.active_doc() {
                let symbols = pyintel::symbols(doc.text());
                egui::SidePanel::right("symbols")
                    .resizable(true)
                    .default_width(220.0)
                    .show(ctx, |ui| {
                        ui.heading("Символы");
                        // Поле фильтра.
                        let filter = std::mem::take(&mut self.symbols_filter);
                        egui::TextEdit::singleline(&mut self.symbols_filter)
                            .hint_text("Фильтр по названию")
                            .show(ui);
                        // Применяем фильтр (case-insensitive, без учёта регистра).
                        let filtered: Vec<_> = symbols
                            .iter()
                            .filter(|s| {
                                filter.is_empty()
                                    || s.name.to_lowercase().contains(&filter.to_lowercase())
                            })
                            .collect();
                        let _ = filter;
                        if filtered.is_empty() && !symbols.is_empty() {
                            ui.label("Символы не найдены");
                        } else if symbols.is_empty() {
                            ui.label("Символы не найдены");
                        }
                        egui::ScrollArea::vertical()
                            .max_height(400.0)
                            .show(ui, |ui| {
                                for s in &filtered {
                                    if ui
                                        .selectable_label(
                                            false,
                                            format!("{} {} (строка {})", s.kind, s.name, s.row),
                                        )
                                        .clicked()
                                    {
                                        self.jump_to_row(s.row, 0);
                                    }
                                }
                            });
                    });
            }
        }

        // ---- Панель закладок (справа) ----
        if self.show_bookmarks {
            let bookmarks = self.bookmarks.clone();
            let root = self.root.clone();
            let hint_color = self.theme.hint;
            let mut clicked_idx: Option<usize> = None;
            let mut nav: Option<bool> = None;
            let mut remove_current = false;
            egui::SidePanel::right("bookmarks")
                .resizable(true)
                .default_width(210.0)
                .show(ctx, |ui| {
                    ui.heading(format!("Закладки ({})", bookmarks.len()));
                    // Фильтр закладок по тексту (без учёта регистра).
                    let filter = self.bookmarks_filter.to_lowercase();
                    ui.horizontal(|ui| {
                        let resp = ui.text_edit_singleline(&mut self.bookmarks_filter);
                        resp.on_hover_text("Поиск по закладкам");
                        if ui.small_button("✕").clicked() {
                            self.bookmarks_filter.clear();
                        }
                    });
                    if bookmarks.is_empty() {
                        ui.label("Закладки отсутствуют");
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new("Ctrl+B — добавить в строке")
                                .small()
                                .color(hint_color),
                        );
                    } else {
                        let visible: Vec<(usize, &Bookmark)> = bookmarks
                            .iter()
                            .enumerate()
                            .filter(|(_, bm)| {
                                filter.is_empty()
                                    || short_path(&root, &bm.path).to_lowercase().contains(&filter)
                                    || bm.label.to_lowercase().contains(&filter)
                            })
                            .map(|(i, bm)| (i, bm))
                            .collect();
                        if visible.is_empty() {
                            ui.label("Закладки не найдены");
                        } else {
                            egui::ScrollArea::vertical()
                                .max_height(400.0)
                                .show(ui, |ui| {
                                    for (i, bm) in visible {
                                        let resp = ui.selectable_label(
                                            false,
                                            format!(
                                                "★ {}:{}  {}",
                                                short_path(&root, &bm.path),
                                                bm.row,
                                                bm.label
                                            ),
                                        );
                                        if resp.clicked() {
                                            clicked_idx = Some(i);
                                        }
                                    }
                                });
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui.small_button("↑").clicked() {
                                nav = Some(false);
                            }
                            if ui.small_button("↓").clicked() {
                                nav = Some(true);
                            }
                            if ui.small_button("✕").clicked() {
                                remove_current = true;
                            }
                        });
                        ui.label(
                            egui::RichText::new("Alt+B / Alt+Shift+B — навигация")
                                .small()
                                .color(hint_color),
                        );
                    }
                });

            // Применение действий после UI (без конфликта заимствования).
            if let Some(dir) = nav {
                self.jump_bookmark(dir);
            }
            if remove_current {
                self.remove_bookmark_at_cursor();
            }
            if let Some(i) = clicked_idx {
                if let Some(bm) = bookmarks.get(i).cloned() {
                    if self.open_file(&bm.path).is_err() {
                        self.push_status("Ошибка открытия закладки".to_string());
                    } else if let Some(doc) = self.active_doc_mut() {
                        editor::set_single_cursor(
                            doc,
                            doc.rowcol_to_index(bm.row.saturating_sub(1), 0),
                        );
                        self.editor_state = editor::editor_state_for(&self.documents[self.active]);
                        self.editor_state.scroll_row = 0;
                        self.editor_state.scroll_col = 0;
                    }
                }
            }
        }

        // ---- Панель задач (TODO/FIXME в открытых файлах) ----
        if self.show_tasks {
            let mut tasks: Vec<(usize, usize, String)> = Vec::new();
            for (i, doc) in self.documents.iter().enumerate() {
                for (row, line) in doc.text().lines().enumerate() {
                    let upper = line.to_uppercase();
                    if upper.contains("TODO") || upper.contains("FIXME") {
                        tasks.push((i, row + 1, line.trim().to_string()));
                    }
                }
            }
            let mut clicked: Option<usize> = None;
            egui::SidePanel::right("tasks")
                .resizable(true)
                .default_width(240.0)
                .show(ctx, |ui| {
                    ui.heading(format!("Задачи ({})", tasks.len()));
                    // Фильтр задач по тексту (без учёта регистра).
                    let filter = self.tasks_filter.to_lowercase();
                    ui.horizontal(|ui| {
                        let resp = ui.text_edit_singleline(&mut self.tasks_filter);
                        resp.on_hover_text("Поиск по задачам");
                        if ui.small_button("✕").clicked() {
                            self.tasks_filter.clear();
                        }
                    });
                    if tasks.is_empty() {
                        ui.label("TODO/FIXME не найдены");
                    } else {
                        let visible: Vec<(usize, &(usize, usize, String))> = tasks
                            .iter()
                            .enumerate()
                            .filter(|(_, (_, _, text))| {
                                filter.is_empty() || text.to_lowercase().contains(&filter)
                            })
                            .map(|(i, t)| (i, t))
                            .collect();
                        if visible.is_empty() {
                            ui.label("Задачи не найдены");
                        } else {
                            egui::ScrollArea::vertical()
                                .max_height(400.0)
                                .show(ui, |ui| {
                                    for (i, (doc_idx, row, text)) in visible {
                                        let doc_path = self.documents[*doc_idx]
                                            .path()
                                            .map(|p| p.to_path_buf())
                                            .unwrap_or_default();
                                        let resp = ui.selectable_label(
                                            false,
                                            format!(
                                                "{}:{} — {}",
                                                short_path(&self.root, &doc_path),
                                                row,
                                                text
                                            ),
                                        );
                                        if resp.clicked() {
                                            // Возврат к индексу в полном списке задач.
                                            clicked = Some(i);
                                        }
                                    }
                                });
                        }
                    }
                });
            if let Some(i) = clicked {
                if let Some((doc_idx, row, _)) = tasks.get(i).cloned() {
                    self.active = doc_idx;
                    if let Some(doc) = self.active_doc_mut() {
                        editor::set_single_cursor(doc, doc.rowcol_to_index(row.saturating_sub(1), 0));
                        self.editor_state = editor::editor_state_for(&self.documents[self.active]);
                        self.editor_state.scroll_row = 0;
                        self.editor_state.scroll_col = 0;
                    }
                }
            }
        }

        // ---- Окно «Свойства」 ----
        if self.show_properties {
            if let Some(path) = self.properties_path.clone() {
            let props = self.collect_properties(&path);
            let mut open = true;
            egui::Window::new("Свойства")
                .resizable(false)
                .show(ctx, |ui| {
                    for (k, v) in &props {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(k).small().color(self.theme.hint));
                            ui.label(egui::RichText::new(v).monospace());
                        });
                    }
                    ui.separator();
                    if ui.button("Закрыть").clicked() {
                        open = false;
                    }
                });
            if !open {
                self.properties_path = None;
            }
            }
        }

        // ---- Подтверждение закрытия вкладки с несохранёнными изменениями ----
        if let Some(idx) = self.pending_close {
            let mut action = 0u8;
            egui::Window::new("Закрыть вкладку")
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label("Документ содержит несохранённые изменения.");
                    ui.horizontal(|ui| {
                        if ui.button("Сохранить и закрыть").clicked() {
                            action = 1;
                        }
                        if ui.button("Не сохранять").clicked() {
                            action = 2;
                        }
                        if ui.button("Отмена").clicked() {
                            action = 3;
                        }
                    });
                });
            match action {
                1 => {
                    self.save_document_index(idx);
                    self.close_document(idx);
                }
                2 => self.close_document(idx),
                _ => {}
            }
            self.pending_close = None;
        }

        // ---- Окно создания/переименования в обозревателе ----
        if let Some(prompt) = self.explorer_prompt.clone() {
            let mut text = prompt.initial.clone();
            let mut confirmed = false;
            egui::Window::new(&prompt.title)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label("Относительно каталога:");
                    ui.label(prompt.base.display().to_string());
                    ui.add(egui::TextEdit::singleline(&mut text).desired_width(280.0));
                    ui.horizontal(|ui| {
                        if ui.button("Подтвердить").clicked() {
                            confirmed = true;
                        }
                        if ui.button("Отмена").clicked() {
                            confirmed = false;
                        }
                    });
                });
            if confirmed {
                self.apply_explorer_prompt(&text, prompt);
            }
            self.explorer_prompt = None;
        }

        // ---- Диалог «Сохранить как…» (Ctrl+Shift+S) ----
        if let Some(dialog) = self.save_as_dialog.clone() {
            let mut name = dialog.name.clone();
            let mut status = dialog.status.clone();
            let mut confirmed = false;
            let mut cancel = false;
            egui::Window::new("Сохранить как…")
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label("Каталог:");
                    ui.monospace(dialog.dir.display().to_string());
                    ui.separator();
                    // Просмотр каталога: клик по каталогу — перейти в него.
                    let has_parent = dialog
                        .dir
                        .parent()
                        .map(|p| !p.as_os_str().is_empty())
                        .unwrap_or(false);
                    if has_parent && ui.selectable_label(false, ".. (вверх)").clicked() {
                        if let Some(parent) = dialog.dir.parent() {
                            if let Some(d) = self.save_as_dialog.as_mut() {
                                d.dir = parent.to_path_buf();
                                d.confirming = false;
                                d.status.clear();
                            }
                        }
                    }
                    egui::ScrollArea::vertical()
                        .max_height(160.0)
                        .show(ui, |ui| {
                            if let Ok(entries) = std::fs::read_dir(&dialog.dir) {
                                let mut dirs: Vec<String> = Vec::new();
                                let mut files: Vec<String> = Vec::new();
                                for entry in entries.flatten() {
                                    let name = entry.file_name().to_string_lossy().into_owned();
                                    if entry.path().is_dir() {
                                        dirs.push(name);
                                    } else {
                                        files.push(name);
                                    }
                                }
                                dirs.sort();
                                files.sort();
                                for name in dirs {
                                    if ui.selectable_label(false, format!("{name}/")).clicked() {
                                        let target = dialog.dir.join(&name);
                                        if let Some(d) = self.save_as_dialog.as_mut() {
                                            d.dir = target;
                                            d.confirming = false;
                                            d.status.clear();
                                        }
                                    }
                                }
                                for name in files {
                                    let _ = ui.selectable_label(false, name);
                                }
                            }
                        });
                    ui.separator();
                    ui.label("Имя файла:");
                    ui.add(
                        egui::TextEdit::singleline(&mut name)
                            .desired_width(280.0),
                    );
                    if !status.is_empty() {
                        ui.label(
                            egui::RichText::new(status.clone())
                                .small()
                                .color(self.theme.error),
                        );
                    }
                    ui.horizontal(|ui| {
                        if dialog.confirming {
                            if ui.button("Да, перезаписать").clicked() {
                                confirmed = true;
                            }
                            if ui.button("Нет").clicked() {
                                cancel = true;
                            }
                        } else {
                            if ui.button("Сохранить").clicked() {
                                confirmed = true;
                            }
                            if ui.button("Отмена").clicked() {
                                cancel = true;
                            }
                        }
                    });
                });
            if confirmed {
                self.submit_save_as();
            }
            if cancel {
                self.close_save_as_dialog();
                self.push_status("Сохранение отменено".to_string());
            }
            // Подсинхронизируем введённое имя обратно в состояние диалога.
            if let Some(d) = self.save_as_dialog.as_mut() {
                d.name = name;
            }
        }

        // ---- Диалог «Открыть проект» ----
        self.render_open_project_dialog(ctx);

        // ---- Окно выбора профиля сборки (Debug / Release) ----
        if self.show_profile_dialog {
            let mut open = self.show_profile_dialog;
            egui::Window::new("Профиль сборки")
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new("Профиль Cargo, который используется для сборки, тестов и запуска.")
                            .small()
                            .color(self.theme.hint),
                    );
                    ui.separator();
                    let profile = self.build_profile.clone();
                    if ui.selectable_label(profile == "Debug", "Debug").clicked() {
                        self.build_profile = "Debug".to_string();
                        self.persist_settings();
                    }
                    if ui.selectable_label(profile == "Release", "Release").clicked() {
                        self.build_profile = "Release".to_string();
                        self.persist_settings();
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Готово").clicked() {
                            open = false;
                        }
                    });
                });
            self.show_profile_dialog = open;
        }

        // ---- Диалог выбора Cargo-цели ----
        if self.show_cargo_target_dialog {
            let mut open = self.show_cargo_target_dialog;
            // Решение о выборе цели собирается в локальную переменную и
            // применяется после рендера (чтобы не держать borrow workspace
            // при вызове set_cargo_selection).
            let mut new_selection: Option<crate::cargo_build::CargoSelection> = None;
            egui::Window::new("Цели Cargo")
                .resizable(false)
                .show(ctx, |ui| {
                    if let Some(err) = &self.cargo_detect_error {
                        ui.label(
                            egui::RichText::new(format!("Ошибка: {err}"))
                                .small()
                                .color(self.theme.error),
                        );
                        ui.separator();
                        if ui.button("Повторить определение").clicked() {
                            self.detect_cargo_workspace();
                        }
                        if ui.button("Закрыть").clicked() {
                            open = false;
                        }
                        return;
                    }
                    let Some(ws) = self.cargo_workspace.as_ref() else {
                        ui.label("Определение workspace…");
                        return;
                    };
                    let header = format!(
                        "Корень workspace: {} ({} пакетов)",
                        ws.root.display(),
                        ws.packages.len()
                    );
                    ui.label(egui::RichText::new(header).small());
                    ui.separator();
                    // Радио-выбор: workspace / пакет / бинарник / библиотека.
                    if ui
                        .selectable_label(
                            self.cargo_selection == crate::cargo_build::CargoSelection::Workspace,
                            "Весь workspace (--workspace)",
                        )
                        .clicked()
                    {
                        new_selection = Some(crate::cargo_build::CargoSelection::Workspace);
                    }
                    for pkg in &ws.packages {
                        if ui
                            .selectable_label(
                                matches!(
                                    &self.cargo_selection,
                                    crate::cargo_build::CargoSelection::Package { package }
                                    if package == &pkg.name
                                ),
                                format!("Пакет: {}", pkg.name),
                            )
                            .clicked()
                        {
                            new_selection = Some(
                                crate::cargo_build::CargoSelection::Package {
                                    package: pkg.name.clone(),
                                },
                            );
                        }
                        for t in &pkg.targets {
                            let label = match &t.kind {
                                crate::cargo_build::TargetKind::Bin => {
                                    format!("  бинарник: {}", t.name)
                                }
                                crate::cargo_build::TargetKind::Lib => {
                                    format!("  библиотека: {}", t.name)
                                }
                                other => format!("  {}: {}", other_kind_label(other), t.name),
                            };
                            let selected = match &self.cargo_selection {
                                crate::cargo_build::CargoSelection::Bin { package, name } => {
                                    package == &pkg.name && name == &t.name
                                             && t.kind == crate::cargo_build::TargetKind::Bin
                                }
                                crate::cargo_build::CargoSelection::Lib { package } => {
                                    package == &pkg.name && t.kind == crate::cargo_build::TargetKind::Lib
                                }
                                _ => false,
                            };
                            if ui.selectable_label(selected, label).clicked() {
                                if t.kind == crate::cargo_build::TargetKind::Bin {
                                    new_selection = Some(crate::cargo_build::CargoSelection::Bin {
                                        package: pkg.name.clone(),
                                        name: t.name.clone(),
                                    });
                                } else if t.kind == crate::cargo_build::TargetKind::Lib {
                                    new_selection = Some(crate::cargo_build::CargoSelection::Lib {
                                        package: pkg.name.clone(),
                                    });
                                }
                            }
                        }
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Готово").clicked() {
                            open = false;
                        }
                    });
                });
            if let Some(sel) = new_selection {
                self.set_cargo_selection(sel);
            }
            self.show_cargo_target_dialog = open;
        }

        // ---- Диалог подтверждения очистки target/ ----
        if self.show_cargo_clean_confirm {
            let mut open = self.show_cargo_clean_confirm;
            egui::Window::new("Очистка Cargo (cargo clean)")
                .resizable(false)
                .show(ctx, |ui| {
                    let target = crate::cargo_build::target_dir(&self.root);
                    ui.label(
                        egui::RichText::new(format!(
                            "Будет очищен каталог: {}",
                            target.display()
                        ))
                        .small(),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Удаляются только файлы сборки (target/). Исходники, проекты и пользовательские данные не трогаются."
                                .to_string(),
                        )
                        .small()
                        .color(self.theme.hint),
                    );
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Очистить").clicked() {
                            let args = self
                                .cargo_action_args(crate::cargo_build::CargoAction::Clean);
                            self.show_cargo_clean_confirm = false;
                            self.run_cargo(&args, "Очистка");
                            open = false;
                        }
                        if ui.button("Отмена").clicked() {
                            self.pending_rebuild_after_clean = false;
                            open = false;
                        }
                    });
                });
            self.show_cargo_clean_confirm = open;
        }

        // ---- Диалог параметров запуска артефакта ----
        if self.show_run_settings_dialog {
            let mut open = self.show_run_settings_dialog;
            // Копии для возврата при «Отмена»: TextEdit редактирует
            // поля напрямую, поэтому без копии Cancel оставит правки.
            let run_args_draft = self.cargo_run_args.clone();
            let run_cwd_draft = self.cargo_run_cwd.clone();
            egui::Window::new("Параметры запуска артефакта")
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(
                            "Сборка Cargo → запуск бинарника. Аргументы и рабочая папка применяются к артефакту, найденному в сообщениях Cargo."
                                .to_string(),
                        )
                        .small(),
                    );
                    ui.label("Аргументы запуска (разделены пробелами, кавычки поддерживаются):");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cargo_run_args)
                            .desired_width(280.0),
                    );
                    ui.label("Рабочая папка (пусто — корень проекта):");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cargo_run_cwd)
                            .desired_width(280.0),
                    );
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Сохранить").clicked() {
                            self.persist_settings();
                            self.push_status("Параметры запуска сохранены".to_string());
                            open = false;
                        }
                        if ui.button("Отмена").clicked() {
                            // Возврат к значениям, которые были при открытии.
                            self.cargo_run_args = run_args_draft.clone();
                            self.cargo_run_cwd = run_cwd_draft.clone();
                            open = false;
                        }
                    });
                });
            self.show_run_settings_dialog = open;
        }

        // ---- Окно «Перейти к строке» (Ctrl+G) ----
        if self.show_goto {
            let mut open = self.show_goto;
            let mut line_text = String::new();
            egui::Window::new("Перейти к строке")
                .resizable(false)
                .show(ctx, |ui| {
                    ui.add(egui::TextEdit::singleline(&mut line_text).desired_width(120.0));
                    ui.horizontal(|ui| {
                        if ui.button("Перейти").clicked() {
                            if let Ok(n) = line_text.trim().parse::<usize>() {
                                if self.documents.get(self.active).is_some() {
                                    self.jump_to_row(n, 0);
                                }
                            }
                            open = false;
                        }
                        if ui.button("Отмена").clicked() {
                            open = false;
                        }
                    });
                });
            self.show_goto = open;
        }

        // ---- Быстрое открытие символа (Ctrl+Shift+O) ----
        if self.show_symbol_picker {
            let mut open = self.show_symbol_picker;
            let symbols = self
                .active_doc()
                .map(|d| pyintel::symbols(d.text()))
                .unwrap_or_default();
            let mut sel = 0usize;
            egui::Window::new("Символы файла")
                .resizable(false)
                .show(ctx, |ui| {
                    if symbols.is_empty() {
                        ui.label("Символы не найдены");
                        return;
                    }
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .show(ui, |ui| {
                            for (i, s) in symbols.iter().enumerate() {
                                if ui
                                    .selectable_label(i == sel, format!("{} {} (строка {})", s.kind, s.name, s.row))
                                    .clicked()
                                {
                                    sel = i;
                                }
                            }
                        });
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Назад").clicked() {
                            sel = sel.saturating_sub(1);
                        }
                        if ui.button("Вперёд").clicked() {
                            if sel + 1 < symbols.len() {
                                sel += 1;
                            }
                        }
                        if ui.button("Перейти").clicked() {
                            if let Some(s) = symbols.get(sel) {
                                self.jump_to_row(s.row, 0);
                            }
                            open = false;
                        }
                        if ui.button("Отмена").clicked() {
                            open = false;
                        }
                    });
                    // Навигация стрелками.
                    let nav = if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                        sel = sel.saturating_sub(1);
                        true
                    } else if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                        if sel + 1 < symbols.len() {
                            sel += 1;
                        }
                        true
                    } else {
                        false
                    };
                    let _ = nav;
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if let Some(s) = symbols.get(sel) {
                            self.jump_to_row(s.row, 0);
                        }
                        open = false;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        open = false;
                    }
                });
            self.show_symbol_picker = open;
        }

        // ---- Переименование символа (F2) ----
        if self.show_rename {
            let mut open = self.show_rename;
            let mut new_name = self.rename_value.clone();
            egui::Window::new("Переименовать символ")
                .resizable(false)
                .show(ctx, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut new_name)
                            .desired_width(240.0),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Переименовать").clicked() {
                            if let Some(doc) = self.active_doc_mut() {
                                if crate::editor::rename_symbol(doc, new_name.trim()) {
                                    self.push_status(format!(
                                        "Символ переименован в «{}»",
                                        new_name.trim()
                                    ));
                                } else {
                                    self.push_status(
                                        "Переименовать нельзя: нет слова под курсором"
                                            .to_string(),
                                    );
                                }
                            }
                            open = false;
                        }
                        if ui.button("Отмена").clicked() {
                            open = false;
                        }
                    });
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if let Some(doc) = self.active_doc_mut() {
                            if crate::editor::rename_symbol(doc, new_name.trim()) {
                                self.push_status(format!(
                                    "Символ переименован в «{}»",
                                    new_name.trim()
                                ));
                            }
                        }
                        open = false;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        open = false;
                    }
                });
            self.show_rename = open;
            self.rename_value = new_name;
        }

        // ---- Автодополнение (окно) ----
        if self.completion_open {
            let mut open = self.completion_open;
            egui::Window::new("Автодополнение")
                .resizable(false)
                .show(ctx, |ui| {
                    let mut sel = self.completion_selected;
                    egui::ScrollArea::vertical()
                        .max_height(200.0)
                        .show(ui, |ui| {
                            // LSP-сервер присылает свои items — они
                            // приоритетнее встроенного токенизатора.
                            if let Some(items) = &self.lsp_completion {
                                for (i, c) in items.iter().enumerate() {
                                    let label = match &c.detail {
                                        Some(d) => format!("{} — {d}", c.label),
                                        None => c.label.clone(),
                                    };
                                    if ui.selectable_label(i == sel, label).clicked() {
                                        sel = i;
                                    }
                                }
                            } else if let Some(doc) = self.active_doc() {
                                let pos = doc
                                    .selections()
                                    .first()
                                    .map(|s| s.start())
                                    .unwrap_or(0);
                                for (i, c) in pyintel::completions_at(doc.text(), pos)
                                    .iter()
                                    .enumerate()
                                {
                                    let label = format!("{} — {}", c.label, c.detail);
                                    if ui.selectable_label(i == sel, label).clicked() {
                                        sel = i;
                                    }
                                }
                            }
                        });
                    ui.horizontal(|ui| {
                        if ui.button("Вставить").clicked() {
                            self.completion_selected = sel;
                            self.apply_completion();
                            open = false;
                        }
                        if ui.button("Закрыть").clicked() {
                            open = false;
                        }
                    });
                });
            self.completion_open = open;
        }

        // ---- Панель команд ----
        if self.show_terminal {
            egui::TopBottomPanel::bottom("terminal")
                .resizable(true)
                .default_height(180.0)
                .show(ctx, |ui| {
                    // Вкладки нижней панели: встроенная панель команд,
                    // панель вывода запущенных программ и панель
                    // диагностик (проблем) — как в IDE.
                    ui.horizontal(|ui| {
                        let cmd_active = self.bottom_tab == BottomTab::Commands;
                        if ui.selectable_label(cmd_active, "Команды").clicked() {
                            self.bottom_tab = BottomTab::Commands;
                        }
                        let out_active = self.bottom_tab == BottomTab::Output;
                        if ui.selectable_label(out_active, "Вывод").clicked() {
                            self.bottom_tab = BottomTab::Output;
                        }
                        let prob_active = self.bottom_tab == BottomTab::Problems;
                        if ui.selectable_label(prob_active, "Проблемы").clicked() {
                            self.bottom_tab = BottomTab::Problems;
                        }
                        ui.add_space(4.0);
                        // Кнопка очистки истории команд (только вкладка команд).
                        if cmd_active {
                            let resp = ui.small_button("Очистить");
                            if resp.clicked() {
                                self.terminal.history.clear();
                                self.terminal.history_pos = 0;
                                self.push_status("История команд очищена".to_string());
                            }
                            resp.on_hover_text("Очистить историю команд");
                        }
                        // Переключатель на вкладку вывода из команд.
                        if cmd_active && !self.runs.is_empty() {
                            ui.add_space(4.0);
                            if ui.small_button("▶ Вывод").clicked() {
                                self.bottom_tab = BottomTab::Output;
                            }
                        }
                        // Переключатель на вкладку проблем, если есть диагностики.
                        if !self.diagnostics.is_empty() {
                            ui.add_space(4.0);
                            if ui.small_button("⚠ Проблемы").clicked() {
                                self.bottom_tab = BottomTab::Problems;
                            }
                        }
                    });
                    ui.separator();
                    match self.bottom_tab {
                        BottomTab::Commands => {
                            ui.heading("Панель команд");
                            self.render_terminal(ui);
                        }
                        BottomTab::Output => {
                            ui.heading("Вывод запущенных программ");
                            if self.runs.is_empty() {
                                ui.label(
                                    egui::RichText::new("Запусков пока нет — запустите файл (F5 / кнопка «Запустить»)")
                                        .small()
                                        .color(self.theme.hint),
                                );
                            } else {
                                self.render_runs(ui, f32::INFINITY);
                            }
                        }
                        BottomTab::Problems => {
                            self.render_problems(ui);
                        }
                    }
                });
        }

        // ---- Отладчик ----
        if self.show_debugger {
            egui::SidePanel::right("debugger")
                .resizable(true)
                .default_width(240.0)
                .show(ctx, |ui| {
                    ui.heading("Отладчик");
                    self.render_debugger(ui);
                });
        }

        // ---- Строка состояния ----
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                // Проект: корневой каталог и тип (Cargo / Git).
                let cargo = self.is_cargo_project();
                let git = self.is_git_repo();
                let project_label = format!(
                    "Проект: {}{}{}",
                    self.root.display(),
                    if cargo { " · Cargo" } else { "" },
                    if git { " · Git" } else { "" },
                );
                ui.label(egui::RichText::new(project_label).small());
                ui.separator();
                if let Some(doc) = self.active_doc() {
                    let (row, col) = match doc.selections().first() {
                        Some(s) => doc.char_index_to_rowcol_pub(s.start()),
                        None => (0, 0),
                    };
                    ui.label(format!("Строка {}, Столбец {}", row + 1, col + 1));
                    // Если есть выделение, показываем его диапазон.
                    let sel_range_info = doc.selections().first().and_then(|s| {
                        if s.start() != s.end() {
                            let (sr, sc) = doc.char_index_to_rowcol_pub(s.start());
                            let (er, ec) = doc.char_index_to_rowcol_pub(s.end());
                            Some(format!(
                                "Выделено: {}:{}–{}:{}",
                                sr + 1, sc + 1, er + 1, ec + 1
                            ))
                        } else {
                            None
                        }
                    });
                    if let Some(info) = sel_range_info {
                        ui.separator();
                        ui.label(info);
                    }
                    let cursors = doc.selections().len();
                    if cursors > 1 {
                        ui.separator();
                        ui.label(format!("Курсоров: {cursors}"));
                    }
                    if doc.is_dirty() {
                        ui.separator();
                        ui.label("● Несохранён");
                    }
                    ui.separator();
                    let chars = doc.text().chars().count();
                    ui.label(format!("Строк: {}, Символов: {chars}", doc.line_count()));
                    ui.separator();
                    ui.label(format!("Вкладок: {}", self.documents.len()));
                    if let Some(path) = doc.path() {
                        ui.separator();
                        let lang = match path
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.to_ascii_lowercase())
                            .as_deref()
                        {
                            Some("py") => "Python",
                            Some("rs") => "Rust",
                            Some("js") => "JavaScript",
                            Some("ts") => "TypeScript",
                            Some("json") => "JSON",
                            Some("md") => "Markdown",
                            Some("toml") => "TOML",
                            Some("txt") => "Text",
                            _ => "Text",
                        };
                        ui.label(lang);
                        ui.label(path.display().to_string());
                        // LSP-статус языкового сервера (этап 2 roadmap).
                        if let Some(msg) = &self.lsp_status_msg {
                            ui.separator();
                            ui.label(msg.clone());
                        }
                        // Счетчик диагностик от языкового сервера.
                        if !self.lsp_diagnostics.is_empty() {
                            ui.separator();
                            let errs = self
                                .lsp_diagnostics
                                .iter()
                                .filter(|d| d.severity == "error")
                                .count();
                            ui.label(format!(
                                "LSP-диагностики: {} (ошибок: {errs})",
                                self.lsp_diagnostics.len()
                            ));
                        }
                    }
                }
                if let Some(msg) = self.status_messages.back() {
                    ui.separator();
                    ui.label(msg.clone());
                }
                // Кнопки переключения панелей в статусной строке.
                // Активная кнопка подсвечивается акцентным цветом.
                ui.separator();
                let text_color = self.theme.text;
                let accent = self.theme.accent;
                let active_bg = accent.linear_multiply(0.2);
                let resp = ui.button(
                    egui::RichText::new("Кмд")
                        .small()
                        .color(if self.show_terminal { accent } else { text_color }),
                );
                if resp.clicked() {
                    self.show_terminal = !self.show_terminal;
                    self.persist_settings();
                }
                                if self.show_terminal {
                    ui.painter().rect_filled(resp.rect, 0.0, active_bg);
                }resp.on_hover_text("Переключить панель команд");

                let resp = ui.button(
                    egui::RichText::new("Отл")
                        .small()
                        .color(if self.show_debugger { accent } else { text_color }),
                );
                if resp.clicked() {
                    self.show_debugger = !self.show_debugger;
                    self.persist_settings();
                }
                                if self.show_debugger {
                    ui.painter().rect_filled(resp.rect, 0.0, active_bg);
                }resp.on_hover_text("Переключить панель отладчика");

                let resp = ui.button(
                    egui::RichText::new("Сим")
                        .small()
                        .color(if self.show_symbols { accent } else { text_color }),
                );
                if resp.clicked() {
                    self.show_symbols = !self.show_symbols;
                    self.persist_settings();
                }
                                if self.show_symbols {
                    ui.painter().rect_filled(resp.rect, 0.0, active_bg);
                }resp.on_hover_text("Переключить панель символов");

                let resp = ui.button(
                    egui::RichText::new("Зак")
                        .small()
                        .color(if self.show_bookmarks { accent } else { text_color }),
                );
                if resp.clicked() {
                    self.show_bookmarks = !self.show_bookmarks;
                    self.persist_settings();
                }
                                if self.show_bookmarks {
                    ui.painter().rect_filled(resp.rect, 0.0, active_bg);
                }resp.on_hover_text("Переключить список закладок");

                let resp = ui.button(
                    egui::RichText::new("Зад")
                        .small()
                        .color(if self.show_tasks { accent } else { text_color }),
                );
                if resp.clicked() {
                    self.show_tasks = !self.show_tasks;
                    self.persist_settings();
                }
                                if self.show_tasks {
                    ui.painter().rect_filled(resp.rect, 0.0, active_bg);
                }resp.on_hover_text("Переключить панель задач");

                let resp = ui.button(
                    egui::RichText::new("Поиск")
                        .small()
                        .color(if self.show_search { accent } else { text_color }),
                );
                if resp.clicked() {
                    self.show_search = !self.show_search;
                    self.persist_settings();
                }
                                if self.show_search {
                    ui.painter().rect_filled(resp.rect, 0.0, active_bg);
                }resp.on_hover_text("Переключить панель поиска");
                let resp = ui.button(
                    egui::RichText::new("Тема")
                        .small()
                        .color(text_color),
                );
                if resp.clicked() {
                    self.theme = if self.theme == Theme::default() {
                        crate::theme::light_theme()
                    } else {
                        Theme::default()
                    };
                    self.persist_settings();
                    self.push_status("Тема переключена".to_string());
                }
                resp.on_hover_text("Переключить тему (тёмная ↔ светлая)");
                // Кнопка сохранения всех открытых файлов.
                let resp = ui.button(
                    egui::RichText::new("Сохр-все")
                        .small()
                        .color(text_color),
                );
                if resp.clicked() {
                    self.save_all();
                }
                resp.on_hover_text("Сохранить все открытые файлы (Ctrl+Alt+S)");
                // Кнопка «Сохранить как» — диалог выбора файла.
                let resp = ui.button(
                    egui::RichText::new("Сохр-как")
                        .small()
                        .color(text_color),
                );
                if resp.clicked() {
                    self.start_save_as_dialog();
                }
                resp.on_hover_text("Сохранить активный файл по другому пути (Ctrl+Shift+S)");

            });
        });
    }
}

impl RustStudioApp {
    /// Обработка горячих клавиш.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let input = ctx.input(|i| i.clone());

        // Ctrl+S — сохранить.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::S) {
            self.save_active();
        }
        // Ctrl+Alt+S — сохранить все открытые документы.
        if input.modifiers.ctrl && input.modifiers.alt && input.key_pressed(egui::Key::S) {
            self.save_all();
        }
        // Ctrl+Shift+S — сохранить как (диалог выбора файла).
        if input.modifiers.ctrl
            && input.modifiers.shift
            && input.key_pressed(egui::Key::S)
        {
            self.start_save_as_dialog();
        }
        // Ctrl+Shift+B — сборка проекта (cargo build).
        if input.modifiers.ctrl
            && input.modifiers.shift
            && input.key_pressed(egui::Key::B)
        {
            self.cargo_build();
        }
        // F2 — режим переименования.
        if input.key_pressed(egui::Key::F2) {
            self.push_status("Режим переименования (F2)".to_string());
        }
        // Ctrl+Alt+E — извлечение переменной.
        if input.modifiers.ctrl && input.modifiers.alt && input.key_pressed(egui::Key::E) {
            self.extract_variable();
        }
        // Ctrl+Alt+A — переключить автосохранение.
        if input.modifiers.ctrl && input.modifiers.alt && input.key_pressed(egui::Key::A) {
            self.autosave = !self.autosave;
            self.persist_settings();
            self.push_status(format!("Автосохранение: {}", self.autosave));
        }
        // Ctrl+R — переключить режим поиска по истории команд терминала.
        if input.modifiers.ctrl && !input.modifiers.shift && input.key_pressed(egui::Key::R) {
            if self.show_terminal {
                self.terminal_search = !self.terminal_search;
                if self.terminal_search {
                    self.terminal_search_query.clear();
                    self.terminal_search_index = 0;
                }
            }
        }
        // Alt+↑/↓ — переместить текущую строку вверх/вниз.
        if input.modifiers.alt && !input.modifiers.ctrl && !input.modifiers.shift {
            if input.key_pressed(egui::Key::ArrowUp) {
                if let Some(doc) = self.active_doc_mut() {
                    if !doc.move_line_up() {
                        self.push_status("Строка уже вверху".to_string());
                    }
                }
            }
            if input.key_pressed(egui::Key::ArrowDown) {
                if let Some(doc) = self.active_doc_mut() {
                    if !doc.move_line_down() {
                        self.push_status("Строка уже внизу".to_string());
                    }
                }
            }
        }
        // Ctrl+Shift+↑/↓ — скопировать текущую строку вверх/вниз.
        if input.modifiers.ctrl && input.modifiers.shift {
            if input.key_pressed(egui::Key::ArrowUp) {
                if let Some(doc) = self.active_doc_mut() {
                    if !doc.copy_line_up() {
                        self.push_status("Строка уже вверху".to_string());
                    }
                }
            }
            if input.key_pressed(egui::Key::ArrowDown) {
                if let Some(doc) = self.active_doc_mut() {
                    if !doc.copy_line_down() {
                        self.push_status("Строка уже внизу".to_string());
                    }
                }
            }
        }
        // Ctrl+F — поиск.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::F) {
            self.show_search = true;
        }
        // Ctrl+H — замена.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::H) {
            self.show_search = true;
        }
        // Ctrl+G — перейти к строке.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::G) {
            self.show_goto = true;
        }
        // Ctrl+Shift+O — быстрое открытие символа в активном файле.
        if input.modifiers.ctrl
            && input.modifiers.shift
            && input.key_pressed(egui::Key::O)
        {
            self.show_symbol_picker = !self.show_symbol_picker;
        }
        // Ctrl+P — быстрое открытие файла.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::P) {
            if self.show_quick_open {
                self.show_quick_open = false;
            } else {
                self.show_quick_open = true;
                self.quick_open_page = 0;
                self.quick_open_index = 0;
                self.quick_open_query.clear();
            }
        }
        // Ctrl+Shift+P — палитра команд.
        if input.modifiers.ctrl && input.modifiers.shift && input.key_pressed(egui::Key::P) {
            if self.show_palette {
                self.show_palette = false;
            } else {
                self.show_palette = true;
                self.palette_index = 0;
                self.palette_query.clear();
            }
        }
        // Ctrl+B — переключить закладку в строке курсора.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::B) {
            self.toggle_bookmark_at_cursor();
        }
        // Alt+B / Alt+Shift+B — следующая / предыдущая закладка.
        if input.modifiers.alt && !input.modifiers.ctrl && input.key_pressed(egui::Key::B) {
            self.jump_bookmark(!input.modifiers.shift);
        }
        // Ctrl+W — закрыть активную вкладку.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::W) {
            self.request_close(self.active);
        }
        // Ctrl+= / Ctrl+- — масштаб шрифта редактора.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::Equals) {
            self.font_size = (self.font_size + 1.0).min(28.0);
            self.persist_settings();
        }
        if input.modifiers.ctrl && input.key_pressed(egui::Key::Minus) {
            self.font_size = (self.font_size - 1.0).max(10.0);
            self.persist_settings();
        }
        // Ctrl+Alt+= / Ctrl+Alt+- — масштаб интерфейса (всё UI, не только
        // редактор).
        if input.modifiers.ctrl && input.modifiers.alt && input.key_pressed(egui::Key::Equals) {
            self.ui_scale = (self.ui_scale + 0.1).min(1.6);
            self.persist_settings();
        }
        if input.modifiers.ctrl && input.modifiers.alt && input.key_pressed(egui::Key::Minus) {
            self.ui_scale = (self.ui_scale - 0.1).max(0.8);
            self.persist_settings();
        }
        // Ctrl+Tab / Ctrl+Shift+Tab — переключить вкладку.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::Tab) {
            let n = self.documents.len();
            if n > 1 {
                let delta = if input.modifiers.shift { -1 } else { 1 };
                let next = ((self.active as i64 + delta).rem_euclid(n as i64)) as usize;
                self.active = next;
                self.editor_state = editor::editor_state_for(&self.documents[next]);
            }
        }
        // Alt+← / Alt+→ — навигация по истории документов (назад/вперёд).
        if input.modifiers.alt && input.key_pressed(egui::Key::ArrowLeft) {
            self.navigate_history(-1);
        }
        if input.modifiers.alt && input.key_pressed(egui::Key::ArrowRight) {
            self.navigate_history(1);
        }
        // F2 — переименовать символ (замена всех совпадений слова под курсором).
        if input.key_pressed(egui::Key::F2) {
            if self.documents.get(self.active).is_some() {
                self.show_rename = !self.show_rename;
                if self.show_rename {
                    // Предзаполнить поле именем слова под курсором.
                    self.rename_value = self
                        .documents
                        .get(self.active)
                        .and_then(|d| {
                            let pos = d.selections().first().map(|s| s.start()).unwrap_or(0);
                            let char_idx = d.text()[..pos.min(d.text().len())]
                                .chars()
                                .count();
                            crate::editor::word_bounds(d.text(), char_idx).map(|(s, e)| {
                                d.text()
                                    .chars()
                                    .skip(s)
                                    .take(e - s)
                                    .collect::<String>()
                            })
                        })
                        .unwrap_or_default();
                }
            }
        }
        // Ctrl+/ — переключить комментарий строк под курсорами.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::Slash) {
            if let Some(doc) = self.active_doc_mut() {
                editor::toggle_line_comments(doc);
            }
        }
        // Ctrl+Shift+F — форматировать документ (отступы по глубине скобок).
        if input.modifiers.ctrl && input.modifiers.shift && input.key_pressed(egui::Key::F) {
            if let Some(doc) = self.active_doc_mut() {
                editor::format_document(doc);
                doc.mark_dirty();
                self.push_status("Документ отформатирован".to_string());
            }
        }
        // Ctrl+] / Ctrl+[ — увеличить/уменьшить отступ строк под курсорами.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::CloseBracket) {
            if let Some(doc) = self.active_doc_mut() {
                editor::indent_lines(doc, -1);
            }
        }
        if input.modifiers.ctrl && input.key_pressed(egui::Key::OpenBracket) {
            if let Some(doc) = self.active_doc_mut() {
                editor::indent_lines(doc, 1);
            }
        }
        // Ctrl+Alt+] / Ctrl+Alt+[ — свернуть / развернуть все блоки.
        if input.modifiers.ctrl && input.modifiers.alt && input.key_pressed(egui::Key::CloseBracket) {
            if let Some(doc) = self.active_doc_mut() {
                editor::fold_all(doc);
            }
        }
        if input.modifiers.ctrl && input.modifiers.alt && input.key_pressed(egui::Key::OpenBracket) {
            if let Some(doc) = self.active_doc_mut() {
                editor::unfold_all(doc);
            }
        }
        // Ctrl+Alt+V — переключить ориентацию сплита
        // (горизонтальная ↔ вертикальная).
        if input.modifiers.ctrl && input.modifiers.alt && input.key_pressed(egui::Key::V) {
            self.toggle_split_orientation();
        }
        // Ctrl+D — дублировать строки под курсорами.
        if input.modifiers.ctrl && !input.modifiers.shift && input.key_pressed(egui::Key::D) {
            if let Some(doc) = self.active_doc_mut() {
                editor::duplicate_lines(doc);
            }
        }
        // Ctrl+Shift+D — добавить следующее совпадение слова в выделение.
        if input.modifiers.ctrl && input.modifiers.shift && input.key_pressed(egui::Key::D) {
            if let Some(doc) = self.active_doc_mut() {
                editor::add_next_occurrence(doc);
            }
        }
        // Ctrl+Shift+K — удалить строки под курсорами.
        if input.modifiers.ctrl
            && input.modifiers.shift
            && input.key_pressed(egui::Key::K)
        {
            if let Some(doc) = self.active_doc_mut() {
                editor::delete_lines(doc);
            }
        }
        // Ctrl+Z — отменить; Ctrl+Y / Ctrl+Shift+Z — повторить.
        if input.modifiers.ctrl
            && !input.modifiers.shift
            && input.key_pressed(egui::Key::Z)
        {
            if self.active_doc_mut().map(|d| d.undo()).unwrap_or(false) {
                self.push_status("Отмена выполнена".to_string());
            } else {
                self.push_status("Нечего отменять".to_string());
            }
        }
        if (input.modifiers.ctrl && input.key_pressed(egui::Key::Y))
            || (input.modifiers.ctrl && input.modifiers.shift && input.key_pressed(egui::Key::Z))
        {
            if self.active_doc_mut().map(|d| d.redo()).unwrap_or(false) {
                self.push_status("Повтор выполнен".to_string());
            } else {
                self.push_status("Нечего повторять".to_string());
            }
        }
        // Ctrl+Space — автодополнение.
        if input.modifiers.ctrl && input.key_pressed(egui::Key::Space) {
            self.run_completion();
        }
        // F5 / Shift+F5 — запуск / останов сессии отладки (pdb).
        if input.key_pressed(egui::Key::F5) {
            if debugger_available() {
                self.start_debug_session();
            } else {
                self.push_status(crate::debugger::UNAVAILABLE_MESSAGE.to_string());
            }
        }
        if input.modifiers.shift && input.key_pressed(egui::Key::F5) {
            if debugger_available() {
                self.stop_debug();
            } else {
                self.push_status(crate::debugger::UNAVAILABLE_MESSAGE.to_string());
            }
        }
        // F10 — шаг (step), F9 — продолжить (continue).
        if input.key_pressed(egui::Key::F10) {
            if !debugger_available() {
                self.push_status(crate::debugger::UNAVAILABLE_MESSAGE.to_string());
            } else {
                self.debug_step(crate::pdb::StepAction::Step);
            }
        }
        if input.key_pressed(egui::Key::F9) {
            if !debugger_available() {
                self.push_status(crate::debugger::UNAVAILABLE_MESSAGE.to_string());
            } else {
                self.debug_step(crate::pdb::StepAction::Continue);
            }
        }
        // F11 / Shift+F11 — внутрь (next) / из функции (return).
        if input.key_pressed(egui::Key::F11) {
            if !debugger_available() {
                self.push_status(crate::debugger::UNAVAILABLE_MESSAGE.to_string());
            } else {
                self.debug_step(crate::pdb::StepAction::Next);
            }
        }
        if input.modifiers.shift && input.key_pressed(egui::Key::F11) {
            if !debugger_available() {
                self.push_status(crate::debugger::UNAVAILABLE_MESSAGE.to_string());
            } else {
                self.debug_step(crate::pdb::StepAction::Return);
            }
        }
        // Ctrl+Shift+[ / ] — свернуть/развернуть блок в строке курсора.
        if input.modifiers.ctrl
            && input.modifiers.shift
            && input.key_pressed(egui::Key::OpenBracket)
        {
            if let Some(doc) = self.active_doc_mut() {
                let pos = doc.selections().first().map(|s| s.start()).unwrap_or(0);
                editor::toggle_fold_at(doc, pos);
            }
        }
        if input.modifiers.ctrl
            && input.modifiers.shift
            && input.key_pressed(egui::Key::CloseBracket)
        {
            if let Some(doc) = self.active_doc_mut() {
                let pos = doc.selections().first().map(|s| s.start()).unwrap_or(0);
                editor::toggle_fold_at(doc, pos);
            }
        }
        // F3 / Shift+F3 — следующее/предыдущее совпадение.
        if input.key_pressed(egui::Key::F3) {
            self.next_match(false);
        }
        if input.modifiers.shift && input.key_pressed(egui::Key::F3) {
            self.next_match(true);
        }
        // Esc — скрыть панели и автодополнение.
        if input.key_pressed(egui::Key::Escape) {
            self.show_search = false;
            self.completion_open = false;
        }
    }

    /// Найти следующее/предыдущее совпадение.
    fn next_match(&mut self, backwards: bool) {
        let query = self.search_panel.query.clone();
        if query.is_empty() {
            return;
        }
        if let Some(doc) = self.active_doc_mut() {
            let cur = doc.selections().first().map(|s| s.start()).unwrap_or(0);
            let pos = if backwards {
                editor::prev_match(doc, &query, cur)
            } else {
                editor::next_match(doc, &query, cur)
            };
            if let Some(p) = pos {
                doc.set_cursor(p);
            }
        }
    }

    /// Выполнить поиск (по файлу или по проекту) и сохранить результаты.
    fn run_search(&mut self) {
        let query = self.search_panel.query.clone();
        if query.is_empty() {
            self.search_results.clear();
            return;
        }
        if self.search_project_mode {
            let matches = crate::panels::search_project(&self.search_panel, &self.root);
            self.search_results = matches;
        } else {
            let matches = self
                .active_doc()
                .map(|d| {
                    self.search_panel
                        .run(d.text())
                        .into_iter()
                        .map(|m| crate::panels::SearchMatch {
                            path: d.path().map(|p| p.to_path_buf()).unwrap_or_default(),
                            ..m
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            self.search_results = matches;
        }
        let count = self.search_results.len();
        self.push_status(format!("Найдено: {count}"));
    }

    /// Открыть файл совпадения и перейти к нему со selection.
    fn jump_to_search_match(&mut self, m: &crate::panels::SearchMatch) {
        if let Err(e) = self.open_file(&m.path) {
            self.push_status(format!("Ошибка открытия: {e}"));
            return;
        }
        self.jump_to_row(m.row, 0);
        if let Some(doc) = self.active_doc_mut() {
            let line_start = doc.rowcol_to_index(m.row, 0);
            let start = line_start + m.start;
            let end = (line_start + m.end).min(doc.text().len());
            doc.set_selections(vec![crate::document::Selection::new(start, end)]);
        }
        self.editor_state.scroll_col = 0;
    }

    /// Заменить в активном документе.
    fn run_replace(&mut self) {
        let query = self.search_panel.query.clone();
        if query.is_empty() {
            return;
        }
        // Вычисляем новый текст до мутационного заимствования документа.
        let new_text = match self.active_doc() {
            Some(doc) => self.search_panel.replace_in_text(doc.text()),
            None => return,
        };
        if let Some(doc) = self.active_doc_mut() {
            doc.push_undo();
            *doc.text_mut() = new_text;
            doc.ensure_highlight();
            self.push_status("Замена выполнена".to_string());
        }
    }

    /// Заменить по всему проекту.
    fn replace_all_project(&mut self) {
        let query = self.search_panel.query.clone();
        if query.is_empty() {
            return;
        }
        // Проектная замена перезаписывает файлы на диске — требуем
        // явного подтверждения, чтобы не потерять данные случайно.
        if !self.confirm_replace_all {
            self.confirm_replace_all = true;
            self.push_status(
                "Замена по всему проекту перезапишет файлы на диске — нажмите «Заменить все» ещё раз для подтверждения"
                    .to_string(),
            );
            return;
        }
        self.confirm_replace_all = false;
        let files = crate::panels::walk_files(&self.root);
        match self.search_panel.replace_all_in_project(&self.root, &files) {
            Ok(changes) => {
                let n = self.search_panel.apply_replacements(&changes).unwrap_or(0);
                self.push_status(format!("Заменено в {n} файлах"));
            }
            Err(e) => self.push_status(format!("Ошибка замены: {e}")),
        }
    }

    /// Отрисовать дерево файлов.
    fn render_file_tree(&mut self, ui: &mut egui::Ui) {
        // Пути файлов с несохранёнными изменениями (для индикаторов ●).
        let dirty: Vec<std::path::PathBuf> = self
            .documents
            .iter()
            .filter(|d| d.is_dirty())
            .filter_map(|d| d.path().map(|p| p.to_path_buf()))
            .collect();
        let filter = self.explorer_filter.clone();
        // Плоский список видимых узлов — для навигации стрелками.
        let visible = self.file_tree.visible_nodes(&filter);

        // Навигация стрелками: Up/Down — перемещение фокуса, Enter —
        // открыть/развернуть, Left — свопп, Right — развернуть.
        let focus_idx = self
            .explorer_focus
            .as_ref()
            .and_then(|p| visible.iter().position(|(np, _)| np == p));
        let mut new_focus: Option<Vec<String>> = None;
        let mut nav_action: Option<(usize, ExplorerNavAction)> = None;
        if let Some(idx) = focus_idx {
            let moved = if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                Some(idx + 1)
            } else if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                Some(idx.saturating_sub(1))
            } else {
                None
            };
            if let Some(idx2) = moved.filter(|i| *i < visible.len()) {
                new_focus = Some(visible[idx2].0.clone());
            }
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                nav_action = Some((idx, ExplorerNavAction::Activate));
            }
            if ui.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                nav_action = Some((idx, ExplorerNavAction::Collapse));
            }
            if ui.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                nav_action = Some((idx, ExplorerNavAction::Expand));
            }
        } else if !visible.is_empty() && ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
            // Если фокуса ещё нет — фокусируем первый узел.
            new_focus = Some(visible[0].0.clone());
        }
        if let Some(path) = new_focus {
            self.explorer_focus = Some(path);
        }
        if let Some((idx, action)) = nav_action {
            let (path, node) = visible[idx].clone();
            match action {
                ExplorerNavAction::Activate => {
                    self.explorer_focus = Some(path.clone());
                    match node {
                        crate::filetree::FileNode::Directory { .. } => {
                            self.file_tree.toggle_by_path(&path);
                        }
                        crate::filetree::FileNode::File { path: fp, .. } => {
                            self.selected_path = Some(fp.clone());
                            if let Err(e) = self.open_file(&fp) {
                                self.push_status(format!("Ошибка: {e}"));
                            }
                        }
                    }
                }
                ExplorerNavAction::Collapse => {
                    if let crate::filetree::FileNode::Directory { .. } = node {
                        self.file_tree.set_expanded_by_path(&path, false);
                    }
                }
                ExplorerNavAction::Expand => {
                    if let crate::filetree::FileNode::Directory { .. } = node {
                        self.file_tree.set_expanded_by_path(&path, true);
                    }
                }
            }
        }

        // Снимок корневых узлов — позволяет вызывать &mut self внутри рендеринга.
        for node in self.file_tree.snapshot() {
            if !crate::filetree::node_matches(&node, &filter) {
                continue;
            }
            self.render_node(ui, &node, Vec::new(), &dirty, &filter);
        }
    }

    /// Отрисовать один узел дерева файлов.
    fn render_node(
        &mut self,
        ui: &mut egui::Ui,
        node: &crate::filetree::FileNode,
        path: Vec<String>,
        dirty: &[std::path::PathBuf],
        filter: &str,
    ) {
        let mut child_path = path.clone();
        child_path.push(node.name().to_string());
        let focused = self.explorer_focus.as_ref() == Some(&child_path);
        match node {
            crate::filetree::FileNode::Directory {
                name,
                children,
                expanded,
                ..
            } => {
                let (mk, _) = self.git_marker(node.path());
                let label = if focused {
                    format!("▸ {name}/ {mk}")
                } else {
                    format!("{name}/ {mk}")
                };
                let resp = ui.label(label);
                if resp.clicked() {
                    self.selected_path = Some(node.path().to_path_buf());
                    self.file_tree.toggle_by_path(&child_path);
                }
                let mut dir_action: Option<ExplorerMenuAction> = None;
                let dir_path = node.path().to_path_buf();
                resp.context_menu(|ui| {
                    if ui.button("Открыть").clicked() {
                        dir_action = Some(ExplorerMenuAction::Open);
                    }
                    if ui.button("Открыть в панели команд").clicked() {
                        dir_action = Some(ExplorerMenuAction::OpenInTerminal);
                    }
                    if ui.button("Скопировать путь").clicked() {
                        dir_action = Some(ExplorerMenuAction::CopyPath);
                    }
                    if ui.button("Переименовать").clicked() {
                        dir_action = Some(ExplorerMenuAction::Rename);
                    }
                    if ui.button("Удалить").clicked() {
                        dir_action = Some(ExplorerMenuAction::Delete);
                    }
                    if ui.button("Свойства").clicked() {
                        dir_action = Some(ExplorerMenuAction::Properties);
                    }
                });
                if let Some(action) = dir_action {
                    self.apply_explorer_menu(action, dir_path, false);
                }
                // При фильтре развернём и отрендерим совпадающих потомков,
                // даже если каталог свернут.
                if *expanded || !filter.trim().is_empty() {
                    for child in children.values() {
                        if crate::filetree::node_matches(child, filter) {
                            self.render_node(ui, child, child_path.clone(), dirty, filter);
                        }
                    }
                }
            }
            crate::filetree::FileNode::File { name, path, .. } => {
                let is_dirty = dirty.iter().any(|p| p == path);
                let icon = file_icon(path);
                let (mk, _) = self.git_marker(path);
                let label = if focused {
                    if is_dirty {
                        format!("▸ ● {icon} {name} {mk}")
                    } else {
                        format!("▸ {icon} {name} {mk}")
                    }
                } else if is_dirty {
                    format!("● {icon} {name} {mk}")
                } else {
                    format!("{icon} {name} {mk}")
                };
                let resp = ui.label(label);
                if resp.clicked() {
                    self.selected_path = Some(path.clone());
                    if let Err(e) = self.open_file(path) {
                        self.push_status(format!("Ошибка: {e}"));
                    }
                }
                // Контекстное меню файла.
                let mut menu_action: Option<ExplorerMenuAction> = None;
                resp.context_menu(|ui| {
                    if ui.button("Открыть").clicked() {
                        menu_action = Some(ExplorerMenuAction::Open);
                    }
                    if ui.button("Открыть в панели команд").clicked() {
                        menu_action = Some(ExplorerMenuAction::OpenInTerminal);
                    }
                    if ui.button("Скопировать путь").clicked() {
                        menu_action = Some(ExplorerMenuAction::CopyPath);
                    }
                    if ui.button("Переименовать").clicked() {
                        menu_action = Some(ExplorerMenuAction::Rename);
                    }
                    if ui.button("Удалить").clicked() {
                        menu_action = Some(ExplorerMenuAction::Delete);
                    }
                    if ui.button("Свойства").clicked() {
                        menu_action = Some(ExplorerMenuAction::Properties);
                    }
                });
                if let Some(action) = menu_action {
                    self.apply_explorer_menu(action, path.clone(), true);
                }
            }
        }
    }

    /// Применить действие контекстного меню обозревателя.
    fn apply_explorer_menu(&mut self, action: ExplorerMenuAction, path: std::path::PathBuf, is_file: bool) {
        match action {
            ExplorerMenuAction::Open => {
                if is_file {
                    self.selected_path = Some(path.clone());
                    if let Err(e) = self.open_file(&path) {
                        self.push_status(format!("Ошибка: {e}"));
                    }
                } else {
                    self.selected_path = Some(path.clone());
                    self.file_tree.toggle_by_path(&self.path_components(&path));
                }
            }
            ExplorerMenuAction::CopyPath => {
                self.push_status(format!("Путь: {}", path.display()));
            }
            ExplorerMenuAction::Rename => {
                self.selected_path = Some(path);
                self.start_rename();
            }
            ExplorerMenuAction::Delete => {
                self.selected_path = Some(path);
                self.delete_selected();
            }
            ExplorerMenuAction::Properties => {
                self.show_file_properties(path);
            }
            ExplorerMenuAction::OpenInTerminal => {
                // Переход в каталог терминала: для файла — каталог файла,
                // для каталога — он сам.
                let target = if is_file {
                    path.parent().map(|p| p.to_path_buf()).unwrap_or(path.clone())
                } else {
                    path.clone()
                };
                self.terminal.cwd = target.clone();
                self.show_terminal = true;
                self.terminal.clear();
                self.push_status(format!(
                    "Панель команд: {}",
                    target.display()
                ));
            }
        }
    }

    /// Компоненты пути относительно корня (для toggle_by_path).
    fn path_components(&self, path: &std::path::Path) -> Vec<String> {
        path.strip_prefix(&self.root)
            .ok()
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Открыть окно свойств файла/каталога.
    fn show_file_properties(&mut self, path: PathBuf) {
        self.properties_path = Some(path);
    }

    /// Маркер Git-статуса для пути (цвет + символ).
    fn git_marker(&self, path: &std::path::Path) -> (String, egui::Color32) {
        if !self.show_git_status {
            return ("".to_string(), self.theme.text);
        }
        match self.git_status.get(path) {
            Some(s) if s.contains('M') => ("M".to_string(), self.theme.warning),
            Some(s) if s.contains('U') || s.contains('?') => ("+".to_string(), self.theme.accent),
            Some(s) if s.contains('A') => ("A".to_string(), self.theme.accent),
            Some(s) if s.contains('D') => ("D".to_string(), self.theme.error),
            Some(_) => ("!".to_string(), self.theme.hint),
            None => ("".to_string(), self.theme.text),
        }
    }

    /// Собрание строк свойств для отображения.
    fn collect_properties(&self, path: &PathBuf) -> Vec<(String, String)> {
        let mut out = Vec::new();
        out.push(("Путь".to_string(), path.display().to_string()));
        match std::fs::metadata(path) {
            Ok(md) => {
                out.push((
                    "Тип".to_string(),
                    if path.is_dir() {
                        "Каталог".to_string()
                    } else {
                        "Файл".to_string()
                    },
                ));
                out.push((
                    "Размер".to_string(),
                    format!("{} байт", md.len()),
                ));
                if let Ok(t) = md.modified() {
                    out.push((
                        "Изменён".to_string(),
                        format!("{t:?}"),
                    ));
                }
                if path.is_dir() {
                    // Подсчёт содержимого (только первый уровень).
                    if let Ok(entries) = std::fs::read_dir(path) {
                        let mut files = 0usize;
                        let mut dirs = 0usize;
                        for e in entries.flatten() {
                            if e.path().is_dir() {
                                dirs += 1;
                            } else {
                                files += 1;
                            }
                        }
                        out.push((
                            "Содержимое".to_string(),
                            format!("{files} файлов, {dirs} каталогов"),
                        ));
                    }
                } else {
                    // Подсчёт строк (если текстовый).
                    if let Ok(text) = std::fs::read_to_string(path) {
                        let lines = text.lines().count();
                        out.push((
                            "Строки".to_string(),
                            format!("{}", lines),
                        ));
                    }
                }
            }
            Err(e) => {
                out.push(("Ошибка".to_string(), e.to_string()));
            }
        }
        out
    }

    /// Пересобрать дерево файлов (после операций с файлами).
    fn refresh_tree(&mut self) {
        self.file_tree = FileTree::build_with_hidden(&self.root, self.show_hidden);
        self.refresh_git_status();
    }

    /// Обновить Git-статус файлов (через gix, чистый Rust).
    fn refresh_git_status(&mut self) {
        self.git_status = git_status::status_map(&self.root);
    }

    /// Начать создание файла (окно ввода пути).
    fn start_new_file(&mut self) {
        let base = self
            .selected_path
            .as_ref()
            .filter(|p| p.is_dir())
            .cloned()
            .unwrap_or_else(|| self.root.clone());
        self.explorer_prompt = Some(ExplorerPrompt {
            title: "Новый файл".to_string(),
            initial: String::new(),
            base,
            action: ExplorerAction::NewFile,
        });
    }

    /// Начать создание каталога (окно ввода пути).
    fn start_new_dir(&mut self) {
        let base = self
            .selected_path
            .as_ref()
            .filter(|p| p.is_dir())
            .cloned()
            .unwrap_or_else(|| self.root.clone());
        self.explorer_prompt = Some(ExplorerPrompt {
            title: "Новый каталог".to_string(),
            initial: String::new(),
            base,
            action: ExplorerAction::NewDir,
        });
    }

    /// Начать переименование выбранного элемента.
    fn start_rename(&mut self) {
        let Some(path) = self.selected_path.clone() else {
            self.push_status("Сначала выберите элемент".to_string());
            return;
        };
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.explorer_prompt = Some(ExplorerPrompt {
            title: "Переименовать".to_string(),
            initial: name,
            base: path
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| self.root.clone()),
            action: ExplorerAction::Rename,
        });
    }

    /// Выполнить запрос создания/переименования.
    fn apply_explorer_prompt(&mut self, value: &str, prompt: ExplorerPrompt) {
        let value = value.trim();
        if value.is_empty() {
            self.push_status("Имя не указано".to_string());
            return;
        }
        match prompt.action {
            ExplorerAction::NewFile => {
                let path = prompt.base.join(value);
                if path.exists() {
                    self.push_status(format!("Файл уже существует: {}", path.display()));
                    return;
                }
                match std::fs::write(&path, "") {
                    Ok(()) => {
                        self.refresh_tree();
                        self.push_status(format!("Создан файл: {}", path.display()));
                        if let Err(e) = self.open_file(&path) {
                            self.push_status(format!("Ошибка открытия: {e}"));
                        }
                    }
                    Err(e) => self.push_status(format!("Ошибка создания: {e}")),
                }
            }
            ExplorerAction::NewDir => {
                let path = prompt.base.join(value);
                if path.exists() {
                    self.push_status(format!("Каталог уже существует: {}", path.display()));
                    return;
                }
                match std::fs::create_dir_all(&path) {
                    Ok(()) => {
                        self.refresh_tree();
                        self.push_status(format!("Создан каталог: {}", path.display()));
                    }
                    Err(e) => self.push_status(format!("Ошибка создания: {e}")),
                }
            }
            ExplorerAction::Rename => {
                let Some(old_path) = self.selected_path.clone() else {
                    self.push_status("Не выбран элемент для переименования".to_string());
                    return;
                };
                let new_path = prompt.base.join(value);
                if new_path == old_path {
                    self.push_status("Новое имя совпадает со старым".to_string());
                    return;
                }
                if new_path.exists() {
                    self.push_status(format!("Нельзя переименовать: {new_path:?} занято"));
                    return;
                }
                match std::fs::rename(&old_path, &new_path) {
                    Ok(()) => {
                        // Обновляем пути в открытых документах.
                        for doc in self.documents.iter_mut() {
                            if doc.path() == Some(old_path.as_path()) {
                                doc.set_path(new_path.clone());
                            }
                        }
                        self.refresh_tree();
                        self.push_status(format!("Переименовано: {}", new_path.display()));
                    }
                    Err(e) => self.push_status(format!("Ошибка переименования: {e}")),
                }
            }
        }
    }

    /// Удалить выбранный элемент (файл или каталог).
    fn delete_selected(&mut self) {
        let Some(path) = self.selected_path.clone() else {
            self.push_status("Сначала выберите элемент".to_string());
            return;
        };
        if path == self.root {
            self.push_status("Нельзя удалить корень проекта".to_string());
            return;
        }
        // Деструктивная операция: требовать подтверждения, чтобы не
        // потерять пользовательские файлы случайно.
        if self.confirm_delete.as_ref() != Some(&path) {
            self.confirm_delete = Some(path.clone());
            self.push_status(format!(
                "Удаление «{}» — нажмите «Удалить» ещё раз для подтверждения",
                path.display()
            ));
            return;
        }
        self.confirm_delete = None;
        self.perform_delete(path);
    }

    /// Выполнить удаление уже подтверждённого элемента.
    fn perform_delete(&mut self, path: PathBuf) {
        let result = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match result {
            Ok(()) => {
                // Закрываем вкладки удалённого файла.
                let mut i = 0;
                while i < self.documents.len() {
                    if self.documents[i].path() == Some(path.as_path()) {
                        self.documents.remove(i);
                        if self.active >= self.documents.len() {
                            self.active = self.documents.len().saturating_sub(1);
                        } else if self.active > i {
                            self.active -= 1;
                        }
                    } else {
                        i += 1;
                    }
                }
                if !self.documents.is_empty() {
                    self.editor_state = editor::editor_state_for(&self.documents[self.active]);
                }
                self.refresh_tree();
                self.push_status(format!("Удалён: {}", path.display()));
            }
            Err(e) => self.push_status(format!("Ошибка удаления: {e}")),
        }
    }

    /// Отрисовать миникарту.
    fn render_minimap(&mut self, ui: &mut egui::Ui, mm: &crate::editor::MinimapData) {
        // Интерактивная область: клик/перетаскивание прокручивает документ.
        let resp = ui.allocate_rect(
            egui::Rect::from_min_max(
                egui::pos2(0.0, 0.0),
                egui::pos2(ui.available_width(), ui.available_height()),
            ),
            egui::Sense::click_and_drag(),
        );
        let rect = resp.rect;
        let line_h = rect.height() / mm.lines.max(1) as f32;
        for (i, color) in mm.colors.iter().enumerate() {
            let y0 = rect.min.y + i as f32 * line_h;
            let r = egui::Rect::from_min_max(egui::pos2(rect.min.x, y0), egui::pos2(rect.max.x, y0 + line_h));
            ui.painter().rect_filled(r, 0.0, *color);
        }
        // Полоса видимого диапазона.
        if self.minimap_viewport_highlight && mm.lines > 0 {
            let vis = editor::visible_rows(&self.editor_state);
            let y0 = rect.min.y + vis.start as f32 * line_h;
            let y1 = rect.min.y + vis.end as f32 * line_h;
            let r = egui::Rect::from_min_max(egui::pos2(rect.min.x, y0), egui::pos2(rect.max.x, y1));
            ui.painter().rect_filled(r, 0.0, self.theme.accent);
        }
        // Подсветка строки курсора.
        if self.cursor_line_highlight
            && mm.lines > 0
            && mm.current_row < mm.lines
        {
            let y0 = rect.min.y + mm.current_row as f32 * line_h;
            let r = egui::Rect::from_min_max(
                egui::pos2(rect.min.x, y0),
                egui::pos2(rect.max.x, y0 + line_h),
            );
            ui.painter()
                .rect_filled(r, 0.0, self.theme.cursor_row.gamma_multiply(0.6));
        }
        // Подсветка диапазона выделения.
        if self.minimap_selection_highlight {
            if let Some((sr, er)) = mm.selection_range {
            if mm.lines > 0 && sr < mm.lines {
                let er = er.min(mm.lines);
                let y0 = rect.min.y + sr as f32 * line_h;
                let y1 = rect.min.y + er as f32 * line_h;
                let r = egui::Rect::from_min_max(
                    egui::pos2(rect.min.x, y0),
                    egui::pos2(rect.max.x, y1),
                );
                ui.painter()
                    .rect_filled(r, 0.0, self.theme.selection.gamma_multiply(0.7));
            }
            }
        }
        // Клик — курсор к строке; перетаскивание — выделение диапазона строк
        // (VS Code-style). Сначала вычисляем строку под указателем.
        let row_at = |y: f32| -> usize {
            let frac = ((y - rect.min.y) / rect.height()).clamp(0.0, 1.0);
            (frac * mm.lines as f32) as usize
        };
        // Начало перетаскивания — запомнить строку-якорь.
        if resp.drag_started() {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                self.minimap_anchor = Some(row_at(mouse.y).min(mm.lines.saturating_sub(1)));
            }
        }
        // Перетаскивание — выделить диапазон строк от якоря до текущей.
        if resp.dragged() {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                let end_row = row_at(mouse.y).min(mm.lines.saturating_sub(1));
                if let (Some(start_row), Some(d)) = (self.minimap_anchor, self.active_doc_mut()) {
                    let (s, e) = (start_row.min(end_row), start_row.max(end_row));
                    let s_idx = d.rowcol_to_index(s, 0);
                    let e_idx = d.rowcol_to_index(e, 0);
                    d.set_selections(vec![crate::document::Selection::new(
                        s_idx,
                        e_idx,
                    )]);
                }
            }
        }
        // Окончание перетаскивания — сбросить якорь.
        if resp.drag_stopped() {
            self.minimap_anchor = None;
        }
        // Клик (без перетаскивания) — курсор к началу строки.
        if resp.clicked() {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                let row = row_at(mouse.y).min(mm.lines.saturating_sub(1));
                if let Some(d) = self.active_doc_mut() {
                    editor::set_single_cursor(d, d.rowcol_to_index(row, 0));
                }
                self.editor_state.scroll_row = row;
            }
        }
    }

    /// Отрисовать редактор (вкладка или панель сплита).
    fn render_editor(&mut self, ui: &mut egui::Ui) {
        // Статус активного редактора выносим во временную переменную,
        // чтобы избежать конфликта заимствования с &mut self.
        let mut st = std::mem::take(&mut self.editor_state);
        self.render_editor_pane(ui, self.active, &mut st);
        self.editor_state = st;
    }

    /// Отрисовать одну панель редактора для документа `doc_idx` и состояния
    /// `state`. Используется как для основной вкладки, так и для сплита.
    fn render_editor_pane(&mut self, ui: &mut egui::Ui, doc_idx: usize, state: &mut EditorState) {
        // Клонируем данные, которые не меняются, до мутационного заимствования self.
        let theme = self.theme.clone();
        let viewport_rows = state.viewport_rows;
        let font_size = self.font_size;
        let word_wrap = self.word_wrap;
        let doc_read_only = self
            .documents
            .get(doc_idx)
            .map(|d| d.is_read_only())
            .unwrap_or(false);
        // Строки свопов (row, collapsed) для индикатора в гуттере.
        let fold_rows: Vec<(usize, bool)> = self
            .documents
            .get(doc_idx)
            .map(|d| {
                editor::fold_offsets(d)
                    .into_iter()
                    .map(|f| (d.char_index_to_rowcol_pub(f.start).0, f.collapsed))
                    .collect()
            })
            .unwrap_or_default();
        // Диапазон видимых строк для номеров в гуттере.
        let line_range = self
            .documents
            .get(doc_idx)
            .map(|d| {
                let vis = editor::visible_rows(state);
                (vis.start, vis.end.min(d.line_count()))
            })
            .unwrap_or((0, 0));
        // Строка курсора (для подсветки текущей строки и гуттера).
        let cursor_row = self
            .documents
            .get(doc_idx)
            .and_then(|d| {
                d.selections().first().map(|s| {
                    let row = d.char_index_to_rowcol_pub(s.start()).0;
                    row
                })
            });
        // Подсветка совпадений поиска (byte-range'и в тексте документа).
        let match_ranges: Vec<(std::ops::Range<usize>, egui::Color32)> = if self.show_search {
            self.documents
                .get(doc_idx)
                .map(|d| {
                    self.search_panel
                        .run(d.text())
                        .into_iter()
                        .map(|m| {
                            let line_start = d.rowcol_to_index(m.row, 0);
                            (line_start + m.start .. line_start + m.end, theme.selection)
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // Подсветка вхождений слова под курсором.
        let word_ranges: Vec<(std::ops::Range<usize>, egui::Color32)> = self
            .documents
            .get(doc_idx)
            .map(|d| {
                let pos = d.selections().first().map(|s| s.start()).unwrap_or(0);
                let char_idx = d.text()[..pos.min(d.text().len())].chars().count();
                editor::word_occurrences(d.text(), char_idx)
                    .into_iter()
                    .map(|r| (r, theme.word_highlight))
                    .collect()
            })
            .unwrap_or_default();
        // Подсветка слова под указателем (hover — с задержкой одного
        // кадра: символ под указателем запоминается после рендера
        // TextEdit, галлей которого нет в этом кадре).
        let hover_ranges: Vec<(std::ops::Range<usize>, egui::Color32)> =
            if self.word_highlight_enabled {
                state
                    .hover_char
                    .and_then(|pos| self.documents.get(doc_idx).map(|d| (d, pos)))
                    .map(|(d, pos)| {
                        let char_idx = pos.min(d.text().chars().count());
                        editor::word_occurrences(d.text(), char_idx)
                            .into_iter()
                            .map(|r| (r, theme.word_highlight.linear_multiply(0.6)))
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
        // Подсветка пары скобок под курсором.
        let bracket_range: Option<(std::ops::Range<usize>, egui::Color32)> =
            if self.bracket_highlight {
                self.documents
                    .get(doc_idx)
                    .and_then(|d| {
                        let pos = d.selections().first().map(|s| s.start()).unwrap_or(0);
                        let char_idx =
                            d.text()[..pos.min(d.text().len())].chars().count();
                        editor::matching_bracket(d.text(), char_idx).map(|r| (r, theme.accent))
                    })
            } else {
                None
            };
        let mut gutter_click_row: Option<usize> = None;
        // Клик по гуттеру без своппа — переход к строке (scroll применяется
        // после освобождения заимствования doc).
        let mut gutter_jump_row: Option<usize> = None;

        let Some(doc) = self.documents.get_mut(doc_idx) else {
            ui.label("Нет открытых документов");
            return;
        };

        let mut text = doc.text().to_string();
        // Character-offset'ы начала каждой строки документа (для номеров строк).
        let line_starts: Vec<usize> = {
            let mut starts = vec![0usize];
            for (k, ch) in text.chars().enumerate() {
                if ch == '\n' {
                    starts.push(k + 1);
                }
            }
            starts
        };
        let highlighted = if self.syntax_highlight {
            doc.highlighted().to_vec()
        } else {
            Vec::new()
        };

        // Подсветка пробелов в конце строки (trailing whitespace).
        let trailing_ws_ranges = if self.trailing_ws_highlight {
            editor::trailing_whitespace_ranges(&text)
        } else {
            Vec::new()
        };

        // Layouter — подсветка синтаксиса через LayoutJob.
        let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| -> Arc<egui::text::Galley> {
            let text = buf.as_str();
            let mut job = egui::text::LayoutJob::default();
            job.text = text.to_string();
            job.wrap.max_width = if word_wrap {
                wrap_width
            } else {
                f32::INFINITY
            };
            job.break_on_newline = true;
            // Базовый раздел — весь текст default-цвета.
            job.sections.push(egui::text::LayoutSection {
                leading_space: 0.0,
                byte_range: 0..text.len(),
                format: egui::text::TextFormat::simple(
                    egui::FontId {
                        size: font_size,
                        family: egui::text::FontFamily::Monospace,
                    },
                    theme.text,
                ),
            });
            // Подсветка токенов — overlay-разделы.
            for (range, color) in &highlighted {
                job.sections.push(egui::text::LayoutSection {
                    leading_space: 0.0,
                    byte_range: range.clone(),
                    format: egui::text::TextFormat::simple(
                        egui::FontId {
                            size: font_size,
                            family: egui::text::FontFamily::Monospace,
                        },
                        *color,
                    ),
                });
            }
            // Подсветка совпадений поиска.
            for (range, color) in &match_ranges {
                job.sections.push(egui::text::LayoutSection {
                    leading_space: 0.0,
                    byte_range: range.clone(),
                    format: egui::text::TextFormat::simple(
                        egui::FontId {
                            size: font_size,
                            family: egui::text::FontFamily::Monospace,
                        },
                        *color,
                    ),
                });
            }
            // Подсветка вхождений слова под курсором.
            for (range, color) in &word_ranges {
                job.sections.push(egui::text::LayoutSection {
                    leading_space: 0.0,
                    byte_range: range.clone(),
                    format: egui::text::TextFormat::simple(
                        egui::FontId {
                            size: font_size,
                            family: egui::text::FontFamily::Monospace,
                        },
                        *color,
                    ),
                });
            }
            // Подсветка вхождений слова под указателем (hover).
            for (range, color) in &hover_ranges {
                job.sections.push(egui::text::LayoutSection {
                    leading_space: 0.0,
                    byte_range: range.clone(),
                    format: egui::text::TextFormat::simple(
                        egui::FontId {
                            size: font_size,
                            family: egui::text::FontFamily::Monospace,
                        },
                        *color,
                    ),
                });
            }
            // Подсветка пары скобок под курсором.
            if let Some((range, color)) = &bracket_range {
                job.sections.push(egui::text::LayoutSection {
                    leading_space: 0.0,
                    byte_range: range.clone(),
                    format: egui::text::TextFormat::simple(
                        egui::FontId {
                            size: font_size,
                            family: egui::text::FontFamily::Monospace,
                        },
                        *color,
                    ),
                });
            }
            // Подсветка пробелов в конце строки (trailing whitespace).
            for range in trailing_ws_ranges.iter() {
                job.sections.push(egui::text::LayoutSection {
                    leading_space: 0.0,
                    byte_range: range.clone(),
                    format: egui::text::TextFormat::simple(
                        egui::FontId {
                            size: font_size,
                            family: egui::text::FontFamily::Monospace,
                        },
                        theme.hint,
                    ),
                });
            }
            ui.fonts(|f| f.layout_job(job))
        };

        // Левый гуттер (44px): номера строк + индикаторы свопов.
        let gutter = ui.allocate_rect(
            egui::Rect::from_min_max(
                egui::pos2(0.0, 0.0),
                egui::pos2(44.0, ui.available_height()),
            ),
            egui::Sense::click(),
        );
        if gutter.clicked() {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                let top = gutter.rect.top() + 4.0; // отступ TextEdit
                let row = ((mouse.y - top) / ROW_HEIGHT).max(0.0) as usize;
                gutter_click_row = Some(row);
            }
        }

        // Текстовое поле занимает оставшуюся область (курсор сдвинулся за гуттер).
        // Управление undo/redo — на уровне Document, поэтому внутренний
        // undo'ер egui очищаем каждый кадр (widget id фиксирован).
        let te_id = egui::Id::new("editor_text_edit");
        if let Some(mut st) = egui::widgets::text_edit::TextEditState::load(ui.ctx(), te_id) {
            st.clear_undoer();
            st.store(ui.ctx(), te_id);
        }
        // Подсветка текущей строки: фон TextEdit делаем прозрачным и
        // рисуем подсветку строки курсора по всей ширине текстовой области
        // до отрисовки текста (чтобы подсветка была под текстом).
        let editor_rect = ui.available_rect_before_wrap();
        ui.painter()
            .rect_filled(editor_rect, 0.0, theme.editor_background);
        if let Some(row) = cursor_row {
            let vis_start = state.scroll_row;
            if row >= vis_start {
                let rel = row - vis_start;
                let top = editor_rect.top() + 4.0; // отступ TextEdit
                let y0 = top + rel as f32 * ROW_HEIGHT;
                let y1 = y0 + ROW_HEIGHT;
                if y1 <= editor_rect.bottom() {
                    let r = egui::Rect::from_min_max(
                        egui::pos2(editor_rect.left(), y0),
                        egui::pos2(editor_rect.right(), y1),
                    );
                    ui.painter()
                        .rect_filled(r, 0.0, theme.cursor_row.gamma_multiply(0.5));
                }
            }
        }
        let out = egui::TextEdit::multiline(&mut text)
            .id(te_id)
            .interactive(!doc_read_only)
            .desired_width(f32::INFINITY)
            .desired_rows(viewport_rows)
            .margin(egui::Margin::same(4))
            .background_color(egui::Color32::TRANSPARENT)
            .lock_focus(true)
            .layouter(&mut layouter)
            .show(ui);

        // Контекстное меню редактора (правый клик): отменить, повторить,
        // копировать, вырезать, выделить всё.
        let mut editor_menu_action: Option<EditorMenuAction> = None;
        let sel_range = doc
            .selections()
            .first()
            .filter(|s| s.len() > 0)
            .map(|s| (s.start(), s.end()));
        out.response.context_menu(|ui| {
            if ui.button("Отменить (Ctrl+Z)").clicked() {
                editor_menu_action = Some(EditorMenuAction::Undo);
            }
            if ui.button("Повторить (Ctrl+Y)").clicked() {
                editor_menu_action = Some(EditorMenuAction::Redo);
            }
            ui.separator();
            if ui.button("Скопировать (Ctrl+C)").clicked() {
                editor_menu_action = Some(EditorMenuAction::Copy);
            }
            if ui.button("Вырезать (Ctrl+X)").clicked() {
                editor_menu_action = Some(EditorMenuAction::Cut);
            }
            ui.separator();
            if ui.button("Выделить всё (Ctrl+A)").clicked() {
                editor_menu_action = Some(EditorMenuAction::SelectAll);
            }
        });
        let mut status_msg: Option<String> = None;
        let mut copied_text: Option<String> = None;
        if let Some(action) = editor_menu_action {
            match action {
                EditorMenuAction::Undo => {
                    if !doc.undo() {
                        status_msg = Some("Отменить: нет операций".to_string());
                    }
                }
                EditorMenuAction::Redo => {
                    if !doc.redo() {
                        status_msg = Some("Повторить: нет операций".to_string());
                    }
                }
                EditorMenuAction::Copy => {
                    if let Some((start, end)) = sel_range {
                        let text = doc.text();
                        if let Some(slice) = text.get(start..end) {
                            copied_text = Some(slice.to_string());
                            status_msg = Some("Скопировано в буфер обмена".to_string());
                        }
                    }
                }
                EditorMenuAction::Cut => {
                    if let Some((start, end)) = sel_range {
                        let text = doc.text();
                        if let Some(slice) = text.get(start..end) {
                            copied_text = Some(slice.to_string());
                        }
                        doc.delete_range(start, end);
                        status_msg = Some("Вырезано в буфер обмена".to_string());
                    }
                }
                EditorMenuAction::SelectAll => {
                    let len = doc.len_end();
                    doc.set_selections(vec![crate::document::Selection::new(0, len)]);
                }
            }
        }
        if let Some(text) = copied_text {
            ui.ctx().copy_text(text);
        }
        // status_msg применяем после освобождения заимствования doc.
        let menu_status = status_msg;

        // Переключить своп по клику в гуттере; без своппа — перейти к строке.
        if let Some(row) = gutter_click_row {
            let offset = doc.rowcol_to_index(row, 0);
            if doc.folds().iter().any(|f| f.start_row == row) {
                editor::toggle_fold_at(doc, offset);
            } else {
                editor::set_single_cursor(doc, offset);
                gutter_jump_row = Some(row);
            }
        }

        let mut completion_want: Option<bool> = None;
        // Сдвиг курсора egui за авто-отступ (применяется в конце функции,
        // после всех использования `out`).
        let mut cursor_adjust: Option<(egui::text::CCursorRange, egui::Id)> = None;
        if out.response.changed() {
            // Снимок до изменения: undo/redo управляется на уровне Document
            // (внутренний undo'ер egui очищается каждый кадр). Без этого
            // ввод текста в редакторе не попадал в стек undo.
            doc.push_undo();
            // Авто-отступ по Enter: добавляем отступ предыдущей строки
            // и сдвигаем курсор egui за него.
            if self.auto_indent && text.ends_with('\n') {
                let indent = editor::indent_for_newline(&text);
                if !indent.is_empty() {
                    text.push_str(&indent);
                    if let Some(cursor) = out.cursor_range {
                        let new_idx = cursor.primary.index + indent.chars().count();
                        cursor_adjust = Some((
                            egui::text::CCursorRange::two(
                                egui::text::CCursor::new(new_idx),
                                egui::text::CCursor::new(new_idx),
                            ),
                            te_id,
                        ));
                    }
                }
            }
            // Автозакрытие скобок: при вводе открывающей скобки вставляется
            // закрывающая, курсор остаётся между ними; при вводе закрывающей,
            // за которой уже стоит такая же — курсор просто сдвигается вперёд.
            let delta = if self.auto_close_brackets {
                text.chars().count() - doc.text().chars().count()
            } else {
                0
            };
            if delta == 1 {
                if let Some(cursor) = out.cursor_range {
                    let idx = cursor.primary.index;
                    if let Some(ch) = text.chars().nth(idx.saturating_sub(1)) {
                        if editor::is_auto_pair_open(ch) {
                            if let Some(close) = editor::auto_close_for(ch) {
                                let byte =
                                    text.char_indices().nth(idx).map(|(b, _)| b).unwrap_or(text.len());
                                text.insert(byte, close);
                            }
                        } else if editor::is_auto_pair_close(ch) {
                            let next = text.chars().nth(idx);
                            if next == Some(ch) {
                                let byte = text
                                    .char_indices()
                                    .nth(idx.saturating_sub(1))
                                    .map(|(b, _)| b)
                                    .unwrap_or(0);
                                text.remove(byte);
                                cursor_adjust = Some((
                                    egui::text::CCursorRange::two(
                                        egui::text::CCursor::new(idx),
                                        egui::text::CCursor::new(idx),
                                    ),
                                    te_id,
                                ));
                            }
                        }
                    }
                }
            }
            // Автодополнение: открываем при наборе идентификатора.
            let last = text.chars().last();
            completion_want = Some(match last {
                Some(c) => c.is_alphanumeric() || c == '_' || c == '.',
                None => false,
            });
            *doc.text_mut() = text;
            doc.ensure_highlight();
            doc.mark_dirty();
            // LSP: уведомить языковой сервер об изменении документа
            // (этап 2 roadmap). Вызов свободной функции — чтобы
            // заимствовать только отдельные поля self (lsp_servers и
            // lsp_rt), не мешая мутационному захвату doc.
            if let Some(path) = doc.path() {
                let cur_text = doc.text().to_string();
                lsp_spawn_change(&self.lsp_servers, self.lsp_rt.handle(), path, &cur_text);
            }
        }

        // Синхронизируем курсор: egui даёт character-index, а Document — byte-offset.
        if let Some(cursor) = out.cursor_range {
            let byte_pos = doc.char_to_byte(cursor.primary.index);
            doc.sync_primary_cursor(byte_pos);
        }

        // Навигация по словами: Ctrl+←/→ — перемещение (и расширение
        // выделения) по словам. Ожидаем, что egui не обрабатывает эти
        // сочетания само, поэтому делаем перемещение на уровне документа.
        if out.response.has_focus() {
            let ctrl_no_shift = ui.ctx().input(|i| i.modifiers.ctrl && !i.modifiers.shift);
            if ctrl_no_shift {
                let cur_text = doc.text();
                let text_len = cur_text.chars().count();
                let primary = doc
                    .selections()
                    .first()
                    .map(|s| s.start())
                    .unwrap_or(0);
                let primary_char = cur_text[..primary.min(cur_text.len())].chars().count();
                let new_char = if ui.ctx().input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                    editor::word_left(cur_text, primary_char)
                } else if ui.ctx().input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                    editor::word_right(cur_text, primary_char)
                } else {
                    primary_char
                };
                if new_char != primary_char {
                    let new_byte = doc.char_to_byte(new_char.min(text_len));
                    doc.set_selections(vec![crate::document::Selection::cursor(new_byte)]);
                    cursor_adjust = Some((
                        egui::text::CCursorRange::two(
                            egui::text::CCursor::new(new_char),
                            egui::text::CCursor::new(new_char),
                        ),
                        te_id,
                    ));
                }
            }
        }

        // Smart Home/End: переход к первому/последнему символу строки
        // (как в VS Code). Shift — расширение выделения.
        if out.response.has_focus()
            && !ui.ctx().input(|i| i.modifiers.ctrl || i.modifiers.alt)
        {
            let cur_text = doc.text().to_string();
            let (cur_row, _) = doc
                .selections()
                .first()
                .map(|s| doc.char_index_to_rowcol_pub(s.start()))
                .unwrap_or((0, 0));
            if ui.ctx().input(|i| i.key_pressed(egui::Key::Home)) {
                let new_char = editor::line_first_char(&cur_text, cur_row);
                let new_byte = doc.char_to_byte(new_char);
                let extend = ui.ctx().input(|i| i.modifiers.shift);
                let old_anchor = doc
                    .selections()
                    .first()
                    .map(|s| s.anchor)
                    .unwrap_or(new_byte);
                let head = if extend { new_byte } else { old_anchor };
                doc.set_selections(vec![crate::document::Selection::new(
                    if extend { old_anchor } else { new_byte },
                    head,
                )]);
                cursor_adjust = Some((
                    egui::text::CCursorRange::two(
                        egui::text::CCursor::new(new_char),
                        egui::text::CCursor::new(new_char),
                    ),
                    te_id,
                ));
            }
            if ui.ctx().input(|i| i.key_pressed(egui::Key::End)) {
                let new_char = editor::line_last_char(&cur_text, cur_row);
                let new_byte = doc.char_to_byte(new_char);
                let extend = ui.ctx().input(|i| i.modifiers.shift);
                let old_anchor = doc
                    .selections()
                    .first()
                    .map(|s| s.anchor)
                    .unwrap_or(new_byte);
                let head = if extend { new_byte } else { old_anchor };
                doc.set_selections(vec![crate::document::Selection::new(
                    if extend { old_anchor } else { new_byte },
                    head,
                )]);
                cursor_adjust = Some((
                    egui::text::CCursorRange::two(
                        egui::text::CCursor::new(new_char),
                        egui::text::CCursor::new(new_char),
                    ),
                    te_id,
                ));
            }
        }

        // Мультикурсор: Alt+клик в тексте добавляет курсор.
        if out.response.clicked() && ui.ctx().input(|i| i.modifiers.alt) {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                if let Some(char_idx) = char_index_at_pointer(&out, mouse) {
                    editor::add_cursor(doc, doc.char_to_byte(char_idx));
                }
            }
        }

        // Двойный клик — выделение слова под курсором.
        if out.response.double_clicked() {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                if let Some(char_idx) = char_index_at_pointer(&out, mouse) {
                    if let Some((start, end)) = editor::word_bounds(doc.text(), char_idx) {
                        let byte_start = doc.char_to_byte(start);
                        let byte_end = doc.char_to_byte(end);
                        doc.set_selections(vec![crate::document::Selection::new(
                            byte_start, byte_end,
                        )]);
                    }
                }
            }
        }

        // Переход к определению символа: Ctrl+клик на идентификаторе.
        let mut goto_def_row: Option<usize> = None;
        if out.response.clicked()
            && ui.ctx().input(|i| i.modifiers.ctrl && !i.modifiers.shift)
        {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                if let Some(char_idx) = char_index_at_pointer(&out, mouse) {
                    let text = doc.text();
                    // Извлечь слово под курсором.
                    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
                    if char_idx < text.chars().count()
                        && is_ident(text.chars().nth(char_idx).unwrap())
                    {
                        let chars: Vec<char> = text.chars().collect();
                        let mut start = char_idx;
                        while start > 0 && is_ident(chars[start - 1]) {
                            start -= 1;
                        }
                        let mut end = char_idx;
                        while end < chars.len() && is_ident(chars[end]) {
                            end += 1;
                        }
                        let word: String = chars[start..end].iter().collect();
                        // Найти символ с таким именем в файле.
                        if let Some(sym) =
                            pyintel::symbols(text)
                                .into_iter()
                                .find(|s| s.name == word && s.row != 1)
                        {
                            goto_def_row = Some(sym.row);
                        }
                    }
                }
            }
        }

        // Применяем состояние автодополнения после окончания заимствования doc.
        if let Some(open) = completion_want {
            if open {
                self.completion_open = true;
                self.completion_selected = 0;
            } else {
                self.completion_open = false;
            }
        }

        // Прокрутка к строке по клику в гуттере (без своппа).
        if let Some(row) = gutter_jump_row {
            state.scroll_row = row;
            state.scroll_col = 0;
        }

        // Гуттер: подсветка строки курсора, номера строк и маркеры свопов
        // (точные координаты по galley).
        let bookmark_rows: Vec<usize> = match self.documents.get(doc_idx) {
            Some(doc) => match doc.path() {
                Some(p) => self
                    .bookmarks
                    .iter()
                    .filter(|b| b.path == p)
                    .map(|b| b.row)
                    .collect(),
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        // Точек останова в гутере: все активные, совпадающие с активным
        // файлом, с привязкой к текущему файлу отладчика.
        let breakpoint_rows: Vec<usize> = match self.documents.get(doc_idx) {
            Some(doc) => match doc.path() {
                Some(p) => {
                    let path = p.display().to_string();
                    self.debugger
                        .breakpoints
                        .iter()
                        .filter(|b| b.enabled && b.file == path)
                        .map(|b| b.row)
                        .collect()
                }
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        // Текущая строка отладчика (подсветка), если она в этом файле.
        let debug_row = match (&self.debugger.state, self.documents.get(doc_idx)) {
            (DebugState::Paused { row, file }, Some(doc)) => {
                match (doc.path(), file.as_str()) {
                    (Some(p), f) if p.display().to_string() == f.to_string() => Some(*row),
                    _ => None,
                }
            }
            _ => None,
        };
        self.render_gutter(
            ui,
            &out,
            &fold_rows,
            line_range,
            &line_starts,
            cursor_row,
            &bookmark_rows,
            &breakpoint_rows,
            debug_row,
        );

        // Применить сдвиг курсора за авто-отступ (после использования out).
        if let Some((range, id)) = cursor_adjust {
            if let Some(mut st) = egui::widgets::text_edit::TextEditState::load(ui.ctx(), id) {
                st.cursor.set_char_range(Some(range));
                st.store(ui.ctx(), id);
            }
        }

        // Запомнить символ под указателем для hover-подсветки (на следующий
        // кадр — layouter этого кадра уже собран). Только если указатель
        // находится внутри TextEdit.
        if out.response.contains_pointer() {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.hover_pos()) {
                state.hover_char = char_index_at_pointer(&out, mouse);
            }
        }

        // Переход к определению символа (Ctrl+клик) — после освобождения doc.
        if let Some(row) = goto_def_row {
            if let Some(d) = self.documents.get_mut(doc_idx) {
                let row = row.min(d.line_count().saturating_sub(1));
                editor::set_single_cursor(d, d.rowcol_to_index(row, 0));
            }
            state.scroll_row = row;
            state.scroll_col = 0;
        }

        // Применить статус контекстного меню (после освобождения doc).
        if let Some(msg) = menu_status {
            self.push_status(msg);
        }
    }

    /// Отрисовать разделённый редактор: два редактора с разделителем,
    /// который можно перетаскивать. Ориентация задаётся `split_vertical`
    /// (вертикальная — панели сверху/снизу, горизонтальная — слева/справа).
    ///
    /// Обе панели всегда рендерятся (если их размер достаточен), а
    /// разделитель — видимая полоса шириной `drag_w`, чтобы между
    /// редакторами не оставалось пустого пространства.
    fn render_split_editor(&mut self, ui: &mut egui::Ui) {
        let height = ui.available_height();
        let width = ui.available_width();
        let drag_w = 6.0;
        if self.split_vertical {
            // Вертикальная ориентация: верхняя панель + разделитель + нижняя.
            let top_h = (height * self.split_ratio).max(60.0);
            let top = ui.allocate_rect(
                egui::Rect::from_min_max(
                    egui::pos2(0.0, 0.0),
                    egui::pos2(width, top_h),
                ),
                egui::Sense::hover(),
            );
            if top.rect.height() > 20.0 {
                let mut top_ui = ui.new_child(
                    egui::UiBuilder::new().max_rect(top.rect).layout(egui::Layout::default()),
                );
                top_ui.set_min_size(top.rect.size());
                let mut top_state = std::mem::take(&mut self.editor_state);
                self.render_editor_pane(&mut top_ui, self.active, &mut top_state);
                // Синхронная прокрутка: строка видимости слева передаётся
                // в правую панель (если она отличается и синхронизация
                // включена).
                if self.sync_split_scroll
                    && top_state.scroll_row != self.split_editor_state.scroll_row
                {
                    self.split_editor_state.scroll_row = top_state.scroll_row;
                }
                self.editor_state = top_state;
            }
            let drag_rect = egui::Rect::from_min_max(
                egui::pos2(0.0, top_h),
                egui::pos2(width, top_h + drag_w),
            );
            let drag = ui.allocate_rect(drag_rect, egui::Sense::click_and_drag());
            if drag.dragged() {
                if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                if mouse.y >= drag_w && mouse.y <= height - drag_w {
                    self.split_ratio = clamp_split_ratio(mouse.y, height);
                }
                }
            }
            self.draw_split_separator(ui, drag_rect);
            let bottom = ui.allocate_rect(
                egui::Rect::from_min_max(
                    egui::pos2(0.0, top_h + drag_w),
                    egui::pos2(width, height),
                ),
                egui::Sense::hover(),
            );
            if bottom.rect.height() > 20.0 {
                let mut bottom_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(bottom.rect)
                        .layout(egui::Layout::default()),
                );
                bottom_ui.set_min_size(bottom.rect.size());
                let mut bottom_state = std::mem::take(&mut self.split_editor_state);
                self.render_editor_pane(
                    &mut bottom_ui,
                    self.split_doc,
                    &mut bottom_state,
                );
                // Синхронная прокрутка: строка видимости справа передаётся
                // в левую панель (если она отличается и синхронизация
                // включена).
                if self.sync_split_scroll
                    && bottom_state.scroll_row != self.editor_state.scroll_row
                {
                    self.editor_state.scroll_row = bottom_state.scroll_row;
                }
                self.split_editor_state = bottom_state;
            }
            return;
        }
        // Горизонтальная ориентация: левая панель + разделитель + правая.
        // Левая панель (ранее проверялось `left.rect.min.x > 0.0`, что
        // всегда было ложью — левая панель никогда не рендерилась;
        // теперь проверка по ширине, как у правой).
        let left_w = (width * self.split_ratio).max(80.0);
        let left = ui.allocate_rect(
            egui::Rect::from_min_max(
                egui::pos2(0.0, 0.0),
                egui::pos2(left_w, height),
            ),
            egui::Sense::hover(),
        );
        if left.rect.width() > 20.0 {
            // Позиционируем sub-Ui левой панели.
            let mut left_ui = ui.new_child(
                egui::UiBuilder::new().max_rect(left.rect).layout(egui::Layout::default()),
            );
            left_ui.set_min_size(left.rect.size());
            let mut left_state = std::mem::take(&mut self.editor_state);
            self.render_editor_pane(
                &mut left_ui,
                self.active,
                &mut left_state,
            );
            if self.sync_split_scroll
                && left_state.scroll_row != self.split_editor_state.scroll_row
            {
                self.split_editor_state.scroll_row = left_state.scroll_row;
            }
            self.editor_state = left_state;
        }
        // Разделитель-полоса (видимая, перетаскивается).
        let drag_rect = egui::Rect::from_min_max(
            egui::pos2(left_w, 0.0),
            egui::pos2(left_w + drag_w, height),
        );
        let drag = ui.allocate_rect(drag_rect, egui::Sense::click_and_drag());
        if drag.dragged() {
            if let Some(mouse) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                if mouse.x >= drag_w && mouse.x <= width - drag_w {
                    self.split_ratio = clamp_split_ratio(mouse.x, width);
                }
            }
        }
        self.draw_split_separator(ui, drag_rect);
        // Правая панель.
        let right = ui.allocate_rect(
            egui::Rect::from_min_max(
                egui::pos2(left_w + drag_w, 0.0),
                egui::pos2(width, height),
            ),
            egui::Sense::hover(),
        );
        if right.rect.width() > 20.0 {
            let mut right_ui = ui.new_child(
                egui::UiBuilder::new().max_rect(right.rect).layout(egui::Layout::default()),
            );
            right_ui.set_min_size(right.rect.size());
            let mut right_state = std::mem::take(&mut self.split_editor_state);
            self.render_editor_pane(
                &mut right_ui,
                self.split_doc,
                &mut right_state,
            );
            if self.sync_split_scroll
                && right_state.scroll_row != self.editor_state.scroll_row
            {
                self.editor_state.scroll_row = right_state.scroll_row;
            }
            self.split_editor_state = right_state;
        }
    }

    /// Нарисовать видимый разделитель между панелями сплита.
    fn draw_split_separator(&self, ui: &mut egui::Ui, rect: egui::Rect) {
        ui.painter().rect_filled(rect, 0.0, self.theme.border);
    }

    /// Отрисовать гуттер: подсветка строки курсора, номера строк и
    /// маркеры свопов.
    fn render_gutter(
        &self,
        ui: &mut egui::Ui,
        out: &egui::widgets::text_edit::TextEditOutput,
        fold_rows: &[(usize, bool)],
        line_range: (usize, usize),
        line_starts: &[usize],
        cursor_row: Option<usize>,
        bookmark_rows: &[usize],
        breakpoint_rows: &[usize],
        debug_row: Option<usize>,
    ) {
        if out.galley.rows.is_empty() {
            return;
        }
        let row_h = out
            .galley
            .rows
            .first()
            .map(|r| r.row.height())
            .unwrap_or(ROW_HEIGHT);
        // Накопительные character-offset'ы по строкам galley (при обмотке
        // одна строка документа может занимать несколько строк galley).
        let mut cum = Vec::with_capacity(out.galley.rows.len() + 1);
        cum.push(0);
        for r in &out.galley.rows {
            let prev = cum.last().copied().unwrap_or(0);
            cum.push(prev + r.row.glyphs.len() + if r.row.ends_with_newline { 1 } else { 0 });
        }
        // Номер строки документа L рисуется в первой строке galley,
        // содержащей начало строки L.
        let row_of_line = |line: usize| -> Option<usize> {
            let start = *line_starts.get(line)?;
            let idx = cum.iter().position(|&c| c > start).unwrap_or(cum.len());
            Some(idx.saturating_sub(1))
        };
        // Подсветка строки курсора: фон в зоне гуттера и акцентная
        // полоса у левого края текста (между гуттером и текстом).
        if self.cursor_line_highlight {
            if let Some(line) = cursor_row {
            if let Some(gidx) = row_of_line(line) {
                if let Some(placed) = out.galley.rows.get(gidx) {
                    let y0 = out.galley_pos.y + placed.pos.y - 2.0;
                    let y1 = y0 + row_h + 4.0;
                    let text_x = out.galley_pos.x;
                    ui.painter().rect_filled(
                        egui::Rect::from_min_max(egui::pos2(0.0, y0), egui::pos2(44.0, y1)),
                        0.0,
                        self.theme.cursor_row,
                    );
                    ui.painter().rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(44.0, y0),
                            egui::pos2(text_x.min(48.0), y1),
                        ),
                        0.0,
                        self.theme.accent,
                    );
                }
            }
            }
        }
        // Номерасы строк (правое выравнивание).
        if self.show_line_numbers {
            let num_x = out.galley_pos.x - 44.0 + 40.0;
        for line in line_range.0..=line_range.1 {
            if let Some(gidx) = row_of_line(line) {
                if let Some(placed) = out.galley.rows.get(gidx) {
                    let y = out.galley_pos.y + placed.pos.y + row_h * 0.5;
                    ui.painter().text(
                        egui::pos2(num_x, y),
                        egui::Align2::RIGHT_CENTER,
                        &line.to_string(),
                        egui::FontId {
                            size: 11.0,
                            family: egui::text::FontFamily::Monospace,
                        },
                        self.theme.gutter_text,
                    );
                }
            }
            }
        }
        // Маркеры свопов.
        if self.show_fold_markers {
            let marker_x = out.galley_pos.x - 44.0 + 4.0;
        for (row, collapsed) in fold_rows {
            if let Some(gidx) = row_of_line(*row) {
                if let Some(placed) = out.galley.rows.get(gidx) {
                    let y = out.galley_pos.y + placed.pos.y + row_h * 0.5;
                    let marker = if *collapsed { "▼" } else { "▶" };
                    ui.painter().text(
                        egui::pos2(marker_x, y),
                        egui::Align2::LEFT_CENTER,
                        marker,
                        egui::FontId {
                            size: 11.0,
                            family: egui::text::FontFamily::Monospace,
                        },
                        self.theme.gutter_text,
                    );
                }
            }
            }
        }
        // Маркеры закладок (звёздочка в левой части гуттера).
        if self.show_bookmark_markers {
            let bm_x = out.galley_pos.x - 44.0 + 18.0;
        for row in bookmark_rows {
            if let Some(gidx) = row_of_line(*row) {
                if let Some(placed) = out.galley.rows.get(gidx) {
                    let y = out.galley_pos.y + placed.pos.y + row_h * 0.5;
                    ui.painter().text(
                        egui::pos2(bm_x, y),
                        egui::Align2::LEFT_CENTER,
                        "★",
                        egui::FontId {
                            size: 12.0,
                            family: egui::text::FontFamily::Monospace,
                        },
                        self.theme.accent,
                    );
                }
            }
            }
        }
        // Подсветка строки, на которой приостановлен отладчик.
        if let Some(line) = debug_row {
            if let Some(gidx) = row_of_line(line) {
                if let Some(placed) = out.galley.rows.get(gidx) {
                    let y0 = out.galley_pos.y + placed.pos.y - 2.0;
                    let y1 = y0 + row_h + 4.0;
                    ui.painter().rect_filled(
                        egui::Rect::from_min_max(egui::pos2(0.0, y0), egui::pos2(44.0, y1)),
                        0.0,
                        self.theme.debugger_row,
                    );
                }
            }
        }
        // Маркеры точек останова (точечный знак слева в гуттере).
        let bp_x = out.galley_pos.x - 44.0 + 2.0;
        for row in breakpoint_rows {
            if let Some(gidx) = row_of_line(*row) {
                if let Some(placed) = out.galley.rows.get(gidx) {
                    let y = out.galley_pos.y + placed.pos.y + row_h * 0.5;
                    ui.painter().circle(
                        egui::pos2(bp_x + 4.0, y),
                        3.0,
                        egui::Color32::TRANSPARENT,
                        egui::Stroke::new(1.0, self.theme.accent),
                    );
                }
            }
        }
    }

    /// Отрисовать терминал.
    fn render_terminal(&mut self, ui: &mut egui::Ui) {
        // Переключатель режима терминала: фиксированная панель команд или
        // полноценный shell (PTY). Переключатель меняет `pty_mode` и
        // запускает/завершает shell (см. `set_pty_mode`).
        let mut pty_on = self.pty_mode;
        let pty_resp = ui.checkbox(&mut pty_on, "Shell (PTY)");
        if pty_resp.changed() {
            self.set_pty_mode(pty_on);
        }
        if self.pty_mode && ui.button("↻ перезапустить shell").clicked() {
            self.spawn_pty();
        }
        ui.separator();
        // История команд / транскрипт: ScrollArea с auto-прокруткой к концу —
        // при добавлении нового вывода терминал сам следит за новыми
        // строками, пока пользователь не скроллит вверх (stick_to_bottom).
        let mut scroll = egui::ScrollArea::vertical();
        if self.terminal_autoscroll {
            scroll = scroll.stick_to_bottom(true);
        }
        scroll.auto_shrink([false, false])
            .show(ui, |ui| {
                if self.pty_mode {
                    // Полноценный терминал: показываем транскрипт shell.
                    let text = self.pty_transcript.text().to_string();
                    if !text.is_empty() {
                        ui.label(&text);
                    }
                    return;
                }
                let alt = ui.ctx().input(|i| i.modifiers.alt);
                for (i, cmd) in self.terminal.history.iter().enumerate() {
                    // Alt+перетаскивание — блочное выделение строк истории.
                    let in_sel = self
                        .terminal_sel
                        .map(|(s, e)| i >= s && i <= e)
                        .unwrap_or(false);
                    let resp = ui.selectable_label(in_sel, format!("$ {}", cmd.text));
                    if resp.drag_started() && alt {
                        self.terminal_sel_anchor = Some(i);
                        self.terminal_sel = Some((i, i));
                    }
                    if resp.dragged() && alt {
                        if let Some(anchor) = self.terminal_sel_anchor {
                            let (s, e) = (anchor.min(i), anchor.max(i));
                            self.terminal_sel = Some((s, e));
                        }
                    }
                    if resp.drag_stopped() {
                        self.terminal_sel_anchor = None;
                    }
                    if resp.clicked() && !alt {
                        self.terminal_sel = None;
                    }
                    if !cmd.output.is_empty() {
                        ui.indent("term_out", |ui| {
                            ui.label(&cmd.output);
                        });
                    }
                }
            });
        // Запущенные программы: вывод поступает поступально, есть кнопка
        // останова. Завершённые запуски остаются в списке до очистки.
        self.render_runs(ui, 100.0);
        ui.separator();
        // Поиск по истории команд (Ctrl+R) — панель с запросом и результатами.
        if self.terminal_search {
            self.render_terminal_search(ui);
            ui.separator();
        }
        let mut input = self.terminal.input.clone();
        let resp = ui.add(egui::TextEdit::singleline(&mut input).desired_width(f32::INFINITY));
        if resp.changed() {
            self.terminal.input = input;
            // Редактирование ввода — навигация по истории сбрасывается.
            self.terminal.history_pos = self.terminal.history.len();
        }
        // Навигация по истории стрелками вверх/вниз.
        if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
            if let Some(prev) = self.terminal.previous_history() {
                self.terminal.input = prev;
                self.terminal.cursor = self.terminal.input.chars().count();
            }
        }
        if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
            if let Some(next) = self.terminal.next_history() {
                self.terminal.input = next;
                self.terminal.cursor = self.terminal.input.chars().count();
            }
        }
        // Автодополнение команд: подсказки под вводом, Tab — принять первую.
        let completions = self.terminal.command_completions(&self.terminal.input);
        let mut chosen_cmd: Option<String> = None;
        if resp.has_focus() && !completions.is_empty() {
            if ui.input(|i| i.key_pressed(egui::Key::Tab)) && completions.len() == 1 {
                chosen_cmd = Some(completions[0].clone());
            }
            egui::Frame::group(&ui.style())
                .inner_margin(egui::Margin::same(2))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(120.0)
                        .show(ui, |ui| {
                            for cmd in &completions {
                                if ui.selectable_label(false, cmd.clone()).clicked() {
                                    chosen_cmd = Some(cmd.clone());
                                }
                            }
                        });
                });
        }
        if let Some(cmd) = chosen_cmd {
            self.terminal.input = cmd;
            self.terminal.cursor = self.terminal.input.chars().count();
            self.terminal.history_pos = self.terminal.history.len();
        }
        // Ctrl+Shift+C — копировать текст терминала в буфер обмена.
        // Если есть блочное выделение (Alt+перетаскивание) — копируем
        // только выделенный диапазон строк истории.
        if ui.input(|i| i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(egui::Key::C)) {
            let mut text = String::new();
            if let Some((s, e)) = self.terminal_sel {
                for cmd in self.terminal.history.iter().skip(s).take(e.saturating_sub(s) + 1) {
                    text.push_str(&cmd.text);
                    if !cmd.output.is_empty() {
                        text.push('\n');
                        text.push_str(&cmd.output);
                    }
                    text.push('\n');
                }
            } else {
                for cmd in self.terminal.history.iter() {
                    text.push_str(&cmd.text);
                    if !cmd.output.is_empty() {
                        text.push('\n');
                        text.push_str(&cmd.output);
                    }
                    text.push('\n');
                }
            }
            if !text.is_empty() {
                ui.ctx().copy_text(text);
                self.push_status("Текст панели команд скопирован в буфер обмена".to_string());
            }
        }
        // Ctrl+Shift+V — вставить текст из буфера обмена в ввод терминала.
        // egui 0.32.3 не暴露 API чтения буфера обмена; используем
        // ViewportCommand::RequestPaste — это эквивалент системного Ctrl+V,
        // который вставляет текст в сосредоточенное TextEdit (наш ввод).
        if resp.has_focus()
            && ui.input(|i| i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(egui::Key::V))
        {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        }
        // Enter в активном поле ввода — выполнить команду.
        if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            let cmd = self.terminal.input.clone();
            // Полноценный терминал: передаём строку в реальный shell (PTY).
            // Вывод декодируется и появляется в транскрипте (см. drain_pty).
            let pty_active = self.pty_mode
                && self.pty.as_ref().map(|p| p.is_alive()).unwrap_or(false);
            if pty_active {
                let send_res = self.pty.as_mut().unwrap().send_line(&cmd);
                if let Err(e) = send_res {
                    self.terminal.push_command(
                        cmd.clone(),
                        format!("$ {cmd}\nошибка отправки в shell: {e}"),
                        Some(1),
                    );
                }
                self.terminal.clear();
                return;
            }
            let result = crate::terminal::execute_command(&self.terminal.cwd, &cmd);
            if let Some(path) = result.start_run {
                // Асинхронный запуск: фиксируем команду в истории, а сам
                // процесс стартует в рабочем потоке (см. start_run).
                self.terminal.push_command(cmd.clone(), format!("$ {cmd}"), None);
                self.start_run(path);
                self.terminal.clear();
                return;
            }
            self.terminal.push_command(
                cmd.clone(),
                if result.text.is_empty() {
                    format!("$ {cmd}")
                } else {
                    format!("$ {cmd}\n{}", result.text)
                },
                result.exit_code,
            );
            if let Some(cwd) = result.cwd {
                self.terminal.cwd = cwd;
            }
            if let Some(path) = result.open_file {
                if let Err(e) = self.open_file(&path) {
                    self.terminal.push_command(
                        "open".to_string(),
                        format!("open: ошибка открытия: {e}"),
                        Some(1),
                    );
                }
            }
            if result.clear {
                self.terminal.history.clear();
            }
            self.terminal.clear();
        }
    }

    /// Отрисовать блок запущенных программ: поступающий вывод и кнопка
    /// останова. Пока процесс идёт — кнопка «Стоп» доступна; после
    /// завершения показывается код возврата.
    fn render_runs(&mut self, ui: &mut egui::Ui, output_height: f32) {
        if self.runs.is_empty() {
            return;
        }
        ui.separator();
        ui.label(
            egui::RichText::new("Запуски (асинхронные, вывод поступает по частям)")
                .small()
                .color(self.theme.hint),
        );
        let mut to_remove: Option<usize> = None;
        let mut to_stop: Option<usize> = None;
        for i in 0..self.runs.len() {
            // Клонируем данные, чтобы рендерит без заимствования self.
            let command_line = self.runs[i].command_line.clone();
            let finished = self.runs[i].finished;
            let stopped = self.runs[i].stopped;
            let exit_code = self.runs[i].exit_code;
            let output_text = self.runs[i].output.text().to_string();
            let truncated = self.runs[i].output.is_truncated();
            ui.horizontal(|ui| {
                ui.monospace(command_line.clone());
                if finished {
                    let label = match exit_code {
                        Some(code) if stopped => format!("остановлен (exit {code})"),
                        Some(code) => format!("завершён (exit {code})"),
                        None => "завершён".to_string(),
                    };
                    ui.label(
                        egui::RichText::new(label)
                            .small()
                            .color(self.theme.hint),
                    );
                    if ui.small_button("Убрать").clicked() {
                        to_remove = Some(i);
                    }
                } else {
                    ui.label(
                        egui::RichText::new("выполняется…")
                            .small()
                            .color(self.theme.accent),
                    );
                    if ui.small_button("Стоп").clicked() {
                        to_stop = Some(i);
                    }
                }
            });
            if !output_text.is_empty() {
                egui::ScrollArea::vertical()
                    .max_height(output_height)
                    .show(ui, |ui| {
                        ui.monospace(output_text.clone());
                    });
            }
            if truncated {
                ui.label(
                    egui::RichText::new(format!(
                        "… вывод обрезан по лимиту ({} символов) …",
                        crate::terminal::MAX_RUN_OUTPUT_CHARS
                    ))
                    .small()
                    .color(self.theme.warning),
                );
            }
        }
        if let Some(i) = to_stop {
            self.stop_run(i);
        }
        if let Some(i) = to_remove {
            self.runs.remove(i);
        }
    }

    /// Отрисовать панель поиска по истории команд терминала.
    /// Отрисовать панель диагностик (ошибки/предупреждения последней
    /// cargo-сборки/проверки). Клик по строке открывает файл и ходит
    /// к соответствующей строке.
    fn render_problems(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(format!("Проблем: {}", self.diagnostics.len()))
                    .strong(),
            );
            if !self.diagnostics.is_empty() {
                if ui.small_button("Очистить").clicked() {
                    self.diagnostics.clear();
                    self.push_status("Диагностики сброшены".to_string());
                }
            }
        });
        ui.separator();
        if self.diagnostics.is_empty() {
            ui.label(
                egui::RichText::new(
                    "Диагностики пока нет — запустите «Сборку» или «Проверку» (cargo) для отображения ошибок и предупреждений"
                        .to_string(),
                )
                .small()
                .color(self.theme.hint),
            );
            return;
        }
        let diags = self.diagnostics.clone();
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                for (i, d) in diags.iter().enumerate() {
                    let color = match d.severity {
                        crate::diagnostics::Severity::Error => self.theme.error,
                        crate::diagnostics::Severity::Warning => self.theme.warning,
                        crate::diagnostics::Severity::Note => self.theme.hint,
                    };
                    ui.set_min_height(22.0);
                    let resp = ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(d.severity.label())
                                .small()
                                .color(color),
                        );
                        let label = if d.line > 0 {
                            format!("{}:{} — {}", d.file, d.line, d.message)
                        } else {
                            format!("{} — {}", d.file, d.message)
                        };
                        ui.label(egui::RichText::new(label).monospace());
                    });
                    if resp.response.clicked() {
                        self.jump_to_diagnostic(i);
                    }
                }
            });
    }

    fn render_terminal_search(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("🔍 Поиск по истории (Ctrl+R)").small().color(self.theme.hint));
        let mut query = self.terminal_search_query.clone();
        let resp = ui.add(egui::TextEdit::singleline(&mut query).desired_width(f32::INFINITY));
        if resp.changed() {
            self.terminal_search_query = query;
            self.terminal_search_index = 0;
        }
        // Поиск по истории.
        let results = self.terminal.search_history(&self.terminal_search_query);
        if results.is_empty() {
            if !self.terminal_search_query.trim().is_empty() {
                ui.label("Ничего не найдено");
            }
        } else {
            // Навигация стрелками и выбор Enter.
            let nav = if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                Some(1)
            } else if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                Some(-1)
            } else {
                None
            };
            if let Some(delta) = nav {
                if !results.is_empty() {
                    self.terminal_search_index = ((self.terminal_search_index as i64 + delta)
                        .rem_euclid(results.len() as i64)) as usize;
                }
            }
            egui::Frame::group(&ui.style())
                .inner_margin(egui::Margin::same(2))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(150.0)
                        .show(ui, |ui| {
                            for (i, cmd) in results.iter().enumerate() {
                                let resp = ui.selectable_label(
                                    i == self.terminal_search_index,
                                    cmd.clone(),
                                );
                                if resp.clicked() {
                                    self.terminal_search_index = i;
                                }
                            }
                        });
                });
            // Enter — вставить найденную команду во ввод.
            if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Some(cmd) = results.get(self.terminal_search_index) {
                    self.terminal.input = cmd.clone();
                    self.terminal.cursor = self.terminal.input.chars().count();
                    self.terminal_search = false;
                    self.terminal_search_query.clear();
                    self.terminal_search_index = 0;
                    self.push_status("Команда вставлена во ввод".to_string());
                }
            }
        }
    }

    /// Отрисовать панель отладки.
    ///
    /// Реальная отладка подключена (см. `debugger::AVAILABLE`): сессия
    /// `python3 -m pdb` запускается F5, выполнение управляется через
    /// шаги и точки останова, вывод показывается в этой панели.
    fn render_debugger(&mut self, ui: &mut egui::Ui) {
        if !debugger_available() {
            ui.label(
                egui::RichText::new(crate::debugger::UNAVAILABLE_MESSAGE)
                    .small()
                    .color(self.theme.warning),
            );
            return;
        }
        self.render_debugger_controls(ui);
    }

    /// Контролы отладки (запуск, шаги, переменные, точки останова).
    /// Зовётся только при `debugger_available()`.
    fn render_debugger_controls(&mut self, ui: &mut egui::Ui) {
        // Информация о текущей строке активного документа для точки останова.
        let bp_info = self.active_doc().and_then(|doc| {
            let path = doc.path()?;
            let row = doc
                .selections()
                .first()
                .map(|s| doc.char_index_to_rowcol_pub(s.start()).0)?;
            Some((path.display().to_string(), row))
        });

        let state_str = match &self.debugger.state {
            DebugState::Idle => "Ожидание",
            DebugState::Running => "Выполнение",
            DebugState::Paused { .. } => "Приостановлен",
            DebugState::Finished => "Завершён",
        };
        ui.label(format!("Состояние: {state_str}"));
        if let DebugState::Paused { row, file } = &self.debugger.state {
            ui.label(format!("Строка: {row} ({file})"));
        }
        ui.separator();

        // Кнопки управления.
        ui.horizontal(|ui| {
            if ui.button("Запустить (F5)").clicked() {
                self.start_debug_session();
                self.push_status("Запуск отладки".to_string());
            }
            if ui.button("Продолжить (F9)").clicked() {
                self.debug_step(crate::pdb::StepAction::Continue);
            }
            if ui.button("Шаг (F10)").clicked() {
                self.debug_step(crate::pdb::StepAction::Step);
            }
            if ui.button("Внутрь (F11)").clicked() {
                self.debug_step(crate::pdb::StepAction::Next);
            }
            if ui.button("Из (Shift+F11)").clicked() {
                self.debug_step(crate::pdb::StepAction::Return);
            }
            if ui.button("Стоп (Shift+F5)").clicked() {
                self.stop_debug();
                self.push_status("Остановка отладки".to_string());
            }
        });
        if ui.button("Точку останова").clicked() {
            if let Some((file, row)) = bp_info {
                self.debugger.toggle_breakpoint(file, row);
            }
        }
        ui.separator();

        // Вывод сессии отладки.
        ui.heading("Вывод pdb");
        if let Some(job) = self.debug_job.as_ref() {
            let out = job.output.text().to_string();
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.label(egui::RichText::new(out).code().small());
            });
        } else {
            ui.label("Сессия не запущена — F5");
        }
        ui.separator();

        ui.heading("Переменные");
        // Клонируем переменные — редактирование вызывает &mut self.
        let vars: Vec<(String, String, String)> = self
            .debugger
            .variables
            .values()
            .map(|v| (v.name.clone(), v.value.clone(), v.type_name.clone()))
            .collect();
        if vars.is_empty() {
            ui.label("См. вывод pdb (команда p locals())");
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (name, mut value, type_name) in vars {
                ui.horizontal(|ui| {
                    ui.label(name.clone());
                    if ui
                        .add(egui::TextEdit::singleline(&mut value).desired_width(100.0))
                        .changed()
                    {
                        self.debugger
                            .set_variable(name.clone(), value.clone(), type_name.clone());
                    }
                });
                ui.label(format!("тип: {type_name}"));
            }
        });
        ui.separator();
        ui.heading("Точки останова");
        if self.debugger.breakpoints.is_empty() {
            ui.label("Нет точек останова");
        }
        // Клонируем список точек останова — клики вызывают &mut self.
        let bps = self.debugger.breakpoints.clone();
        egui::ScrollArea::vertical().show(ui, |ui| {
            for bp in &bps {
                let label = format!("{}:{}", bp.file, bp.row);
                if ui.selectable_label(false, label).clicked() {
                    // Клик по точке останова — открыть файл и перейти к строке.
                    let path = std::path::PathBuf::from(&bp.file);
                    if let Err(e) = self.open_file(&path) {
                        self.push_status(format!("Ошибка открытия: {e}"));
                    } else {
                        self.jump_to_row(bp.row, 0);
                        self.push_status("Переход к точке останова".to_string());
                    }
                }
            }
        });
        if ui.button("Очистить точки останова").clicked() {
            self.debugger.breakpoints.clear();
            self.push_status("Точки останова очищены".to_string());
        }
    }
}

/// Краткий путь к файлу: относительно корня проекта или просто имя.
fn short_path(root: &std::path::Path, path: &std::path::Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        if !rel.as_os_str().is_empty() {
            return rel.display().to_string();
        }
    }
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Обрезать текст до max символов с многоточием.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push_str("…");
        out
    }
}

/// Иконка файла по расширению (простые эмодзи).
fn file_icon(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("py") => "🐍",
        Some("rs") => "🦀",
        Some("js") | Some("ts") => "📜",
        Some("json") => "⚙️",
        Some("md") => "📝",
        Some("toml") => "📋",
        Some("txt") => "📄",
        Some("png") | Some("jpg") | Some("jpeg") | Some("gif") | Some("svg") => "🖼️",
        _ => "📄",
    }
}

/// Завершение работы приложения: корректно доводим до конца (или
/// останавливаем) все запущенные программы и сессию отладки, чтобы не
/// оставлять висящих дочерних процессов.
impl Drop for RustStudioApp {
    fn drop(&mut self) {
        for job in self.runs.iter_mut() {
            if !job.finished {
                let _ = job.child.kill();
                let _ = job.child.wait();
                job.finished = true;
            }
        }
        if let Some(job) = self.debug_job.as_mut() {
            if !job.finished {
                let _ = job.child.kill();
                let _ = job.child.wait();
                job.finished = true;
            }
        }
    }
}

/// Посчитать новый split_ratio при перетаскивании разделителя: проекция
/// курсора на размер панели, ограниченная [0.1, 0.9] — чтобы обе панели
/// сплита всегда оставались согласованно минимально-широкими.
fn clamp_split_ratio(pos: f32, size: f32) -> f32 {
    if size <= 0.0 {
        return 0.5;
    }
    (pos / size).clamp(0.1, 0.9)
}

/// Запустить фоновую задачу: уведомить языковой сервер об изменении
/// документа (`didChange`).
///
/// Принимает клонированные структуры (не заимствует `self`), поэтому
/// можно вызывать из блоков, где активен мутационный захват документа.
fn lsp_spawn_change(
    servers: &std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<
                crate::lsp::ServerKind,
                std::sync::Arc<crate::lsp::LanguageServer>,
            >,
        >,
    >,
    handle: &tokio::runtime::Handle,
    path: &std::path::Path,
    text: &str,
) {
    let Some(kind) = crate::lsp::server_kind_for_path(path) else {
        return;
    };
    let servers = servers.clone();
    let uri = crate::lsp::path_to_uri(path);
    let text = text.to_string();
    handle.spawn(async move {
        let server = {
            let mut map = servers.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(kind)
                .or_insert_with(|| crate::lsp::LanguageServer::new(kind))
                .clone()
        };
        let _ = server.did_change(&uri, &text).await;
    });
}

#[cfg(test)]
mod app_tests {
    use super::clamp_split_ratio;

    #[test]
    fn split_ratio_clamps_to_bounds() {
        // Средняя точка — 0.5.
        assert_eq!(clamp_split_ratio(500.0, 1000.0), 0.5);
        // За пределами — доводится до границы, а не выходит за неё.
        assert_eq!(clamp_split_ratio(0.0, 1000.0), 0.1);
        assert_eq!(clamp_split_ratio(50.0, 1000.0), 0.1);
        assert_eq!(clamp_split_ratio(990.0, 1000.0), 0.9);
        assert_eq!(clamp_split_ratio(1000.0, 1000.0), 0.9);
        // Внутри диапазона — проходит без изменения.
        assert_eq!(clamp_split_ratio(250.0, 1000.0), 0.25);
        // Нулевой/отрицательный размер — безопасная нейтральная позиция.
        assert_eq!(clamp_split_ratio(100.0, 0.0), 0.5);
    }
}
