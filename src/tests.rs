//! Тесты для логических модулей RustStudio.
//!
//! Все тесты проверяют чистую логику (без egui): автодополнение,
//! мультикурсоры, свопы, миникарту, хлебные крошки, поиск/замену,
//! извлечение переменной, переименование, regex-поиск.

use crate::document::{Document, Selection};
use crate::editor;
use crate::filetree;
use crate::panels::{SearchPanel, SearchOptions, search_project, walk_files};
use crate::pyintel;
use crate::syntax;
use crate::terminal;
use crate::terminal::Terminal;

// ----------------------------------------------------------------------
// 1. Автодополнение и фильтрация
// ----------------------------------------------------------------------

#[test]
fn test_completions_contain_keywords_and_builtins() {
    // Без ввода префикса — полный базовый набор (ключевые + builtins).
    let completions = pyintel::completions_at("", 0);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.iter().any(|l| *l == "def"));
    assert!(labels.iter().any(|l| *l == "len"));
}

#[test]
fn test_filter_indices_empty_query_returns_all() {
    let cands = vec!["alpha".to_string(), "beta".to_string(), "gamma".to_string()];
    let idx = pyintel::filter_indices(&cands, "");
    assert_eq!(idx, vec![0, 1, 2]);
}

#[test]
fn test_filter_indices_prefix_match() {
    let cands = vec!["alpha".to_string(), "beta".to_string(), "alpine".to_string()];
    let idx = pyintel::filter_indices(&cands, "al");
    assert_eq!(idx, vec![0, 2]);
}

#[test]
fn test_filter_indices_case_insensitive() {
    let cands = vec!["Alpha".to_string(), "beta".to_string(), "ALPHA2".to_string()];
    let idx = pyintel::filter_indices(&cands, "alpha");
    assert_eq!(idx, vec![0, 2]);
}

#[test]
fn test_filter_completions_by_query() {
    let completions = pyintel::completions_at("def foo():\n    pass", 10);
    let filtered = pyintel::filter_completions(&completions, "de");
    assert!(filtered.iter().any(|c| c.label == "def"));
    assert!(filtered.iter().all(|c| c.label.starts_with("de") || c.label.to_lowercase().starts_with("de")));
}

#[test]
fn test_completions_reflect_defined_symbols() {
    let text = "def my_function():\n    pass\n\nclass MyClass:\n    pass".to_string();
    // Курсор в начале — префикс пуст, фильтрации нет; символы из текста
    // должны входить в набор автодополнения.
    let completions = pyintel::completions_at(&text, 0);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.iter().any(|l| *l == "my_function"));
    assert!(labels.iter().any(|l| *l == "MyClass"));
}

#[test]
fn test_completions_filter_by_typed_prefix() {
    // Введён префикс «pr» — автодополнение фильтруется по нему
    // (раньше last_identifier всегда возвращал пустое, фильтра не было).
    let completions = pyintel::completions_at("pr", 2);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(!completions.is_empty());
    assert!(labels.iter().all(|l| l.to_lowercase().starts_with("pr")));
    assert!(labels.iter().any(|l| *l == "print"));
    assert!(!labels.iter().any(|l| *l == "len"));
    assert!(!labels.iter().any(|l| *l == "def"));
}

#[test]
fn test_completions_after_dot_show_all() {
    // Курсор после точки — идентификатор не вводится, фильтрации нет.
    let completions = pyintel::completions_at("obj.", 4);
    assert!(completions.iter().any(|c| c.label == "len"));
    assert!(completions.iter().any(|c| c.label == "def"));
}

#[test]
fn test_completions_filter_after_dot_prefix() {
    // «obj.pr» — фильтр по последнему идентификатору «pr».
    let completions = pyintel::completions_at("obj.pr", 6);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(!completions.is_empty());
    assert!(labels.iter().all(|l| l.to_lowercase().starts_with("pr")));
    assert!(labels.iter().any(|l| *l == "print"));
    assert!(!labels.iter().any(|l| *l == "len"));
}

// ----------------------------------------------------------------------
// 2. Мультикурсоры
// ----------------------------------------------------------------------

#[test]
fn test_single_cursor_by_default() {
    let doc = Document::from_text("hello world".to_string());
    assert_eq!(doc.selections().len(), 1);
    assert_eq!(doc.selections()[0].start(), 0);
}

#[test]
fn test_add_cursor_multicursor() {
    let mut doc = Document::from_text("hello world".to_string());
    editor::add_cursor(&mut doc, 5);
    editor::add_cursor(&mut doc, 11);
    assert_eq!(doc.selections().len(), 3);
}

#[test]
fn test_set_single_cursor_replaces_all() {
    let mut doc = Document::from_text("hello world".to_string());
    editor::add_cursor(&mut doc, 5);
    editor::set_single_cursor(&mut doc, 7);
    assert_eq!(doc.selections().len(), 1);
    assert_eq!(doc.selections()[0].start(), 7);
}

#[test]
fn test_insert_at_cursors_inserts_in_all() {
    let mut doc = Document::from_text("ab cd".to_string());
    // Курсоры на позициях 0 и 3 (начало «cd»).
    doc.set_selections(vec![Selection::cursor(0), Selection::cursor(3)]);
    editor::insert_at_cursors(&mut doc, "X");
    assert_eq!(doc.text(), "Xab Xcd");
}

#[test]
fn test_move_cursors_vertical() {
    let doc = Document::from_text("line0\nline1\nline2".to_string());
    let sels = editor::move_cursors_vertical(&doc, 1);
    // Каждый курсор сдвигается вниз на строку.
    for s in &sels {
        let (row, _) = doc.char_index_to_rowcol_pub(s.start());
        assert_eq!(row, 1);
    }
}

// ----------------------------------------------------------------------
// 3. Fold (свопы)
// ----------------------------------------------------------------------

#[test]
fn test_fold_ranges_detect_def_blocks() {
    let text = "def foo():\n    a = 1\n    b = 2\n\ndef bar():\n    c = 3".to_string();
    let blocks = pyintel::fold_ranges(&text);
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].label, "def foo():");
    assert_eq!(blocks[0].start_row, 0);
    assert_eq!(blocks[1].label, "def bar():");
}

#[test]
fn test_fold_all_and_unfold_all() {
    let mut doc = Document::from_text("def foo():\n    a = 1".to_string());
    doc.set_folds(pyintel::fold_blocks_to_ranges(&pyintel::fold_ranges(doc.text())));
    assert!(doc.folds().iter().all(|f| !f.collapsed));
    editor::fold_all(&mut doc);
    assert!(doc.folds().iter().all(|f| f.collapsed));
    editor::unfold_all(&mut doc);
    assert!(doc.folds().iter().all(|f| !f.collapsed));
}

#[test]
fn test_toggle_fold_at() {
    let mut doc = Document::from_text("def foo():\n    a = 1".to_string());
    doc.set_folds(pyintel::fold_blocks_to_ranges(&pyintel::fold_ranges(doc.text())));
    let offset = doc.rowcol_to_index(0, 0);
    editor::toggle_fold_at(&mut doc, offset);
    assert!(doc.folds()[0].collapsed);
    editor::toggle_fold_at(&mut doc, offset);
    assert!(!doc.folds()[0].collapsed);
}

// ----------------------------------------------------------------------
// 4. Миникарта
// ----------------------------------------------------------------------

#[test]
fn test_minimap_data_basic() {
    let doc = Document::from_text("a\nb\nc\nd".to_string());
    let theme = crate::theme::Theme::default();
    let mm = editor::minimap_data(&doc, &theme);
    assert_eq!(mm.lines, 4);
    assert!(!mm.colors.is_empty());
}

#[test]
fn test_editor_state_for_document() {
    let doc = Document::from_text("line1\nline2\nline3".to_string());
    let state = editor::editor_state_for(&doc);
    assert!(state.viewport_rows >= 20);
}

// ----------------------------------------------------------------------
// 5. Хлебные крошки
// ----------------------------------------------------------------------

#[test]
fn test_breadcrumbs_nested_defs() {
    let text = "def outer():\n    def inner():\n        pass".to_string();
    let crumbs = pyintel::breadcrumbs(&text, 2);
    assert_eq!(crumbs, vec![("outer".to_string(), 0), ("inner".to_string(), 1)]);
}

#[test]
fn test_breadcrumbs_class_and_def() {
    let text = "class Foo:\n    def bar(self):\n        pass".to_string();
    let crumbs = pyintel::breadcrumbs(&text, 2);
    assert_eq!(
        crumbs,
        vec![("Foo".to_string(), 0), ("bar".to_string(), 1)]
    );
}

#[test]
fn test_breadcrumbs_empty_for_top_level() {
    let text = "x = 1".to_string();
    let crumbs = pyintel::breadcrumbs(&text, 0);
    assert!(crumbs.is_empty());
}

// ----------------------------------------------------------------------
// 6. Поиск и замена
// ----------------------------------------------------------------------

#[test]
fn test_search_basic_match() {
    let panel = SearchPanel {
        query: "foo".to_string(),
        ..Default::default()
    };
    let matches = panel.run("foo bar foo".to_string().as_str());
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0].text, "foo");
}

#[test]
fn test_search_case_insensitive() {
    let panel = SearchPanel {
        query: "foo".to_string(),
        options: SearchOptions {
            case_insensitive: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let matches = panel.run("FOO foo FoO");
    assert_eq!(matches.len(), 3);
}

#[test]
fn test_search_utf8_cyrillic() {
    let panel = SearchPanel {
        query: "привет".to_string(),
        ..Default::default()
    };
    let matches = panel.run("привет мир привет");
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0].text, "привет");
}

#[test]
fn test_search_empty_query_returns_none() {
    let panel = SearchPanel::default();
    let matches = panel.run("anything");
    assert!(matches.is_empty());
}

#[test]
fn test_replace_basic() {
    let panel = SearchPanel {
        query: "foo".to_string(),
        replacement: "bar".to_string(),
        ..Default::default()
    };
    let result = panel.replace_in_text("foo foo foo");
    assert_eq!(result, "bar bar bar");
}

#[test]
fn test_replace_case_insensitive() {
    let panel = SearchPanel {
        query: "foo".to_string(),
        replacement: "X".to_string(),
        options: SearchOptions {
            case_insensitive: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let result = panel.replace_in_text("FOO foo FoO");
    assert_eq!(result, "X X X");
}

#[test]
fn test_replace_utf8_safe() {
    let panel = SearchPanel {
        query: "ключ".to_string(),
        replacement: "значение".to_string(),
        ..Default::default()
    };
    let result = panel.replace_in_text("ключ1 ключ2");
    assert_eq!(result, "значение1 значение2");
}

// ----------------------------------------------------------------------
// 7. Извлечение переменной
// ----------------------------------------------------------------------

#[test]
fn test_extract_variable_basic() {
    let mut doc = Document::from_text("print(2 + 3)".to_string());
    let var = doc.extract_variable(6, 11).unwrap();
    // «2 + 3» → «2_3», а так как имя начинается с цифры, добавляется префикс.
    assert_eq!(var, "v_2_3");
    assert!(doc.text().contains(&var));
}

#[test]
fn test_extract_variable_utf8() {
    let mut doc = Document::from_text("x = Привет".to_string());
    // Выделяем "Привет".
    let start = doc.text().find('П').unwrap();
    let var = doc.extract_variable(start, start + "Привет".len()).unwrap();
    assert!(!var.is_empty());
    assert!(doc.text().contains(&var));
}

#[test]
fn test_extract_variable_single_line() {
    let mut doc = Document::from_text("result\nvalue".to_string());
    // Выделяем многострочный фрагмент.
    let var = doc.extract_variable(0, doc.text().len()).unwrap();
    // Название переменной не должно содержать новых строк.
    assert!(!var.contains('\n'));
}

#[test]
fn test_extract_variable_empty_selection_errors() {
    let mut doc = Document::from_text("hello".to_string());
    let err = doc.extract_variable(0, 0);
    assert!(err.is_err());
}

// ----------------------------------------------------------------------
// 8. Переименование
// ----------------------------------------------------------------------

#[test]
fn test_rename_whole_words_only() {
    let mut doc = Document::from_text("var var_2 varvar".to_string());
    let count = doc.rename_symbol("var", "value");
    assert_eq!(count, 1);
    assert_eq!(doc.text(), "value var_2 varvar");
}

#[test]
fn test_rename_utf8_safe() {
    let mut doc = Document::from_text("переменная переменная2".to_string());
    let count = doc.rename_symbol("переменная", "x");
    assert_eq!(count, 1);
    assert_eq!(doc.text(), "x переменная2");
}

#[test]
fn test_rename_all_occurrences() {
    let mut doc = Document::from_text("name name NAME name".to_string());
    let count = doc.rename_symbol("name", "n");
    assert_eq!(count, 3);
    assert_eq!(doc.text(), "n n NAME n");
}

// ----------------------------------------------------------------------
// 9. Regex-поиск
// ----------------------------------------------------------------------

#[test]
fn test_regex_search_basic() {
    let panel = SearchPanel {
        query: r"\d+".to_string(),
        options: SearchOptions {
            use_regex: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let matches = panel.run("a1 b22 c333");
    assert_eq!(matches.len(), 3);
    assert_eq!(matches[0].text, "1");
    assert_eq!(matches[2].text, "333");
}

#[test]
fn test_regex_search_invalid_returns_empty() {
    let panel = SearchPanel {
        query: r"[invalid".to_string(),
        options: SearchOptions {
            use_regex: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let matches = panel.run("anything");
    assert!(matches.is_empty());
}

#[test]
fn test_regex_replace() {
    let panel = SearchPanel {
        query: r"\d+".to_string(),
        replacement: "#".to_string(),
        options: SearchOptions {
            use_regex: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let result = panel.replace_in_text("a1 b22 c333");
    assert_eq!(result, "a# b# c#");
}

#[test]
fn test_regex_whole_word() {
    let panel = SearchPanel {
        query: "cat".to_string(),
        options: SearchOptions {
            use_regex: false,
            whole_word: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let matches = panel.run("cat category cat");
    assert_eq!(matches.len(), 2);
}

// ----------------------------------------------------------------------
// 10. Дополнительно: syntax, filetree, terminal
// ----------------------------------------------------------------------

#[test]
fn test_syntax_highlight_keywords() {
    let ranges = syntax::highlight("def foo():\n    pass");
    // Должны быть подсвечены как минимум ключевые слова и имена.
    assert!(!ranges.is_empty());
    assert!(syntax::is_keyword("def"));
    assert!(syntax::is_builtin("len"));
}

#[test]
fn test_syntax_highlight_strings_and_comments() {
    let ranges = syntax::highlight("# comment\nx = \"hello\"");
    assert!(!ranges.is_empty());
    // Подсветка не должна прыгать за границу текста.
    let total: usize = ranges.iter().map(|(r, _)| r.end).max().unwrap_or(0);
    assert!(total <= "x = \"hello\"".len() + "# comment\n".len());
}

#[test]
fn test_document_rowcol_roundtrip() {
    let doc = Document::from_text("hello\nworld\nпривет".to_string());
    let (row, col) = doc.char_index_to_rowcol_pub(0);
    assert_eq!(row, 0);
    assert_eq!(col, 0);
    let idx = doc.rowcol_to_index(2, 0);
    let (r2, _) = doc.char_index_to_rowcol_pub(idx);
    assert_eq!(r2, 2);
}

#[test]
fn test_char_to_byte_utf8() {
    // ASCII: char-index == byte-offset.
    let doc = Document::from_text("hello".to_string());
    assert_eq!(doc.char_to_byte(0), 0);
    assert_eq!(doc.char_to_byte(2), 2);
    assert_eq!(doc.char_to_byte(5), 5);
    // За пределами — длина текста.
    assert_eq!(doc.char_to_byte(6), 5);

    // Многобайтовый Unicode: «привет» — каждый символ 2 байта.
    let doc2 = Document::from_text("привет".to_string());
    assert_eq!(doc2.char_to_byte(0), 0);
    assert_eq!(doc2.char_to_byte(1), 2);
    assert_eq!(doc2.char_to_byte(2), 4);
    assert_eq!(doc2.char_to_byte(6), 12);
    assert_eq!(doc2.char_to_byte(7), 12);

    // Смешанный текст: a(0), б(1..2), c(3).
    let doc3 = Document::from_text("aбc".to_string());
    assert_eq!(doc3.char_to_byte(0), 0);
    assert_eq!(doc3.char_to_byte(1), 1);
    assert_eq!(doc3.char_to_byte(2), 3);
    assert_eq!(doc3.char_to_byte(3), 4);
}

#[test]
fn test_document_insert_delete_utf8() {
    let mut doc = Document::from_text("привет мир".to_string());
    let pos = doc.text().find(' ').unwrap();
    doc.insert_text(pos, ",");
    assert_eq!(doc.text(), "привет, мир");
    doc.delete_range(pos, pos + 1);
    assert_eq!(doc.text(), "привет мир");
}

/// Создать уникальный временный каталог для теста.
fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ruststudio_test_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_walk_files_excludes_dirs() {
    use std::fs;
    let root = temp_dir("walk");
    fs::create_dir_all(root.join("target")).unwrap();
    fs::create_dir_all(root.join("__pycache__")).unwrap();
    fs::write(root.join("main.py"), "x = 1").unwrap();
    fs::write(root.join("target").join("build.rs"), "fn main(){}").unwrap();
    fs::write(root.join("__pycache__").join("m.pyc"), "x").unwrap();
    let files = walk_files(&root);
    let names: Vec<String> = files
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert!(names.contains(&"main.py".to_string()));
    assert!(!names.iter().any(|n| n == "build.rs"));
    assert!(!names.iter().any(|n| n == "m.pyc"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn test_filetree_build() {
    use std::fs;
    let root = temp_dir("tree");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src").join("main.py"), "x").unwrap();
    fs::write(root.join("README.md"), "y").unwrap();
    let tree = filetree::FileTree::build(&root);
    let children = tree.root_children();
    assert!(children.contains_key("src"));
    assert!(children.contains_key("README.md"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn test_filetree_count_files() {
    use std::fs;
    let root = temp_dir("treecount");
    fs::create_dir_all(root.join("src").join("deep")).unwrap();
    fs::write(root.join("src").join("main.py"), "x").unwrap();
    fs::write(root.join("src").join("deep").join("a.py"), "y").unwrap();
    fs::write(root.join("README.md"), "z").unwrap();
    let tree = filetree::FileTree::build(&root);
    // 3 файла: main.py, a.py, README.md (каталоги не считаются).
    assert_eq!(tree.count_files(), 3);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn test_terminal_input_editing() {
    let mut term = Terminal::new();
    term.insert_text("echo");
    assert_eq!(term.input, "echo");
    term.move_cursor(-2);
    term.insert_char('X');
    assert_eq!(term.input, "ecXho");
    term.backspace();
    assert_eq!(term.input, "echo");
}

#[test]
fn test_search_project_finds_matches() {
    use std::fs;
    let root = temp_dir("search");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src").join("a.py"), "target here").unwrap();
    fs::write(root.join("src").join("b.py"), "no match").unwrap();
    let panel = SearchPanel {
        query: "target".to_string(),
        ..Default::default()
    };
    let matches = search_project(&panel, &root);
    assert_eq!(matches.len(), 1);
    assert!(matches[0].path.ends_with("a.py"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn test_replace_all_in_project() {
    use std::fs;
    let root = temp_dir("replace");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src").join("a.py"), "foo foo").unwrap();
    fs::write(root.join("src").join("b.py"), "foo").unwrap();
    let panel = SearchPanel {
        query: "foo".to_string(),
        replacement: "bar".to_string(),
        ..Default::default()
    };
    let changes = panel.replace_all_in_project(&root, &[]).unwrap();
    assert_eq!(changes.len(), 2);
    panel.apply_replacements(&changes).unwrap();
    assert_eq!(fs::read_to_string(root.join("src").join("a.py")).unwrap(), "bar bar");
    assert_eq!(fs::read_to_string(root.join("src").join("b.py")).unwrap(), "bar");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn test_symbols_list() {
    let text = "def foo():\n    pass\nclass Bar:\n    pass\nx = 1".to_string();
    let syms = pyintel::symbols(&text);
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"foo"));
    assert!(names.contains(&"Bar"));
    assert!(names.contains(&"x"));
}

#[test]
fn test_symbols_no_false_assign_from_comparison() {
    // Операторы сравнения (==, !=, <=, >=) не должны создавать фиктивные
    // символы-присваивания.
    let text = "if x == 1:\n    pass\na != b\nc <= d\ne >= f".to_string();
    let syms = pyintel::symbols(&text);
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    for forbidden in ["x", "a", "b", "c", "d", "e", "f"] {
        assert!(!names.contains(&forbidden), "фиктивный символ: {forbidden}");
    }
    // Реальное присваивание всё равно находится.
    let text2 = "y = 2".to_string();
    let syms2 = pyintel::symbols(&text2);
    let names2: Vec<&str> = syms2.iter().map(|s| s.name.as_str()).collect();
    assert!(names2.contains(&"y"));
}

#[test]
fn test_next_prev_match() {
    let doc = Document::from_text("abc abc abc".to_string());
    let next = editor::next_match(&doc, "abc", 0).unwrap();
    assert_eq!(next, 0);
    let next2 = editor::next_match(&doc, "abc", 1).unwrap();
    assert_eq!(next2, 4);
    let prev = editor::prev_match(&doc, "abc", 8).unwrap();
    assert_eq!(prev, 4);
}

#[test]
fn test_next_prev_match_unicode_offset() {
    // 'İ' (U+0130) при to_lowercase сворачивается в два символа, поэтому
    // длина строки в байтах меняется. Офсет совпадения должен быть
    // byte-offset в исходном тексте, а не в строке после to_lowercase.
    let doc = Document::from_text("İabc".to_string());
    // "abc" начинается после 'İ' (2 байта), не на offset 3.
    let next = editor::next_match(&doc, "abc", 0).unwrap();
    assert_eq!(next, 2);

    // Поиск независим от регистра, офсеты сохраняются.
    let doc2 = Document::from_text("Abcİabc".to_string());
    // "Abc" совпадает с "abc" — начало в byte 0.
    assert_eq!(editor::next_match(&doc2, "abc", 0).unwrap(), 0);
    // Следующее совпадение — второй "abc" (после 'Abcİ' = 5 байт).
    assert_eq!(editor::next_match(&doc2, "abc", 1).unwrap(), 5);
    // Предыдущее до конца — последнее совпадение, начало в byte 5.
    assert_eq!(editor::prev_match(&doc2, "abc", 9).unwrap(), 5);
}

#[test]
fn test_undo_redo_insert() {
    let mut doc = Document::from_text("hello".to_string());
    assert!(!doc.can_undo());
    doc.insert_text(5, " world");
    assert_eq!(doc.text(), "hello world");
    assert!(doc.can_undo());
    assert!(doc.undo());
    assert_eq!(doc.text(), "hello");
    assert!(doc.can_redo());
    assert!(doc.redo());
    assert_eq!(doc.text(), "hello world");
    assert!(!doc.can_redo());
}

#[test]
fn test_undo_redo_delete() {
    let mut doc = Document::from_text("hello world".to_string());
    doc.delete_range(0, 6);
    assert_eq!(doc.text(), "world");
    assert!(doc.undo());
    assert_eq!(doc.text(), "hello world");
    assert!(doc.redo());
    assert_eq!(doc.text(), "world");
}

#[test]
fn test_undo_redo_replace() {
    let mut doc = Document::from_text("foo bar foo".to_string());
    doc.replace_range(0, 3, "baz");
    assert_eq!(doc.text(), "baz bar foo");
    assert!(doc.undo());
    assert_eq!(doc.text(), "foo bar foo");
    assert!(doc.redo());
    assert_eq!(doc.text(), "baz bar foo");
}

#[test]
fn test_undo_redo_selections() {
    let mut doc = Document::from_text("abcdef".to_string());
    doc.set_cursor(3);
    doc.insert_text(0, "X");
    assert_eq!(doc.text(), "Xabcdef");
    assert!(doc.undo());
    assert_eq!(doc.text(), "abcdef");
    // Курсор должен вернуться на прежнюю позицию (с учётом сдвига).
    let sel = doc.selections().first().unwrap();
    assert_eq!(sel.start(), 3);
}

#[test]
fn test_undo_clears_redo() {
    let mut doc = Document::from_text("a".to_string());
    doc.insert_text(1, "b");
    assert!(doc.undo());
    assert!(doc.can_redo());
    // Новая операция сбрасивает стек redo.
    doc.insert_text(0, "Z");
    assert!(!doc.can_redo());
    assert_eq!(doc.text(), "Za");
    // Отмена новой операции снова делает redo доступным.
    assert!(doc.undo());
    assert_eq!(doc.text(), "a");
    assert!(doc.can_redo());
    assert!(doc.redo());
    assert_eq!(doc.text(), "Za");
}

#[test]
fn test_terminal_help_pwd() {
    let root = std::env::temp_dir().join("rs_term_help");
    std::fs::create_dir_all(&root).unwrap();
    let help = terminal::execute_command(&root, "help");
    assert!(help.text.contains("ls"));
    assert!(help.text.contains("cat"));
    assert_eq!(help.exit_code, None);
    let pwd = terminal::execute_command(&root, "pwd");
    assert_eq!(pwd.text, root.display().to_string());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_terminal_ls_and_cat() {
    let root = std::env::temp_dir().join("rs_term_ls");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), "hello").unwrap();
    std::fs::write(root.join("sub").join("b.txt"), "world").unwrap();

    let ls = terminal::execute_command(&root, "ls");
    assert!(ls.text.contains("sub/"));
    assert!(ls.text.contains("a.txt"));

    let ls_sub = terminal::execute_command(&root, "ls sub");
    assert!(ls_sub.text.contains("b.txt"));

    let cat = terminal::execute_command(&root, "cat a.txt");
    assert_eq!(cat.text, "hello");
    assert_eq!(cat.exit_code, None);

    let cat_missing = terminal::execute_command(&root, "cat nope.txt");
    assert_eq!(cat_missing.exit_code, Some(1));

    let unknown = terminal::execute_command(&root, "foobar");
    assert_eq!(unknown.exit_code, Some(1));
    assert!(unknown.text.contains("не найдена"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_terminal_cd() {
    let root = std::env::temp_dir().join("rs_term_cd");
    std::fs::create_dir_all(root.join("sub").join("deep")).unwrap();
    std::fs::write(root.join("a.txt"), "hello").unwrap();
    std::fs::write(root.join("sub").join("b.txt"), "world").unwrap();

    // Переход в подкаталог и выполнение команд оттуда.
    let cd = terminal::execute_command(&root, "cd sub");
    assert_eq!(cd.exit_code, None);
    let new_cwd = cd.cwd.expect("cd должен вернуть новый каталог");
    assert_eq!(new_cwd.file_name().unwrap(), "sub");

    let ls = terminal::execute_command(&new_cwd, "ls");
    assert!(ls.text.contains("deep/"));
    assert!(ls.text.contains("b.txt"));

    // cat отрабатывает относительно cwd.
    let cat = terminal::execute_command(&new_cwd, "cat b.txt");
    assert_eq!(cat.text, "world");

    // cd в несуществующий каталог — ошибка.
    let bad = terminal::execute_command(&new_cwd, "cd nope");
    assert_eq!(bad.exit_code, Some(1));

    // cd с абсолютным путём — запрещён.
    let abs = terminal::execute_command(&new_cwd, "cd /etc");
    assert_eq!(abs.exit_code, Some(1));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_terminal_open_and_clear() {
    let root = std::env::temp_dir().join("rs_term_open");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("main.py"), "x = 1").unwrap();

    let open = terminal::execute_command(&root, "open main.py");
    assert_eq!(open.exit_code, None);
    let path = open.open_file.expect("open должен вернуть путь");
    assert_eq!(path.file_name().unwrap(), "main.py");

    let open_missing = terminal::execute_command(&root, "open nope.py");
    assert_eq!(open_missing.exit_code, Some(1));
    assert!(open_missing.open_file.is_none());

    let clear = terminal::execute_command(&root, "clear");
    assert!(clear.clear);

    // Запрещённые пути.
    let abs = terminal::execute_command(&root, "cat /etc/passwd");
    assert_eq!(abs.exit_code, Some(1));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_word_occurrences() {
    let text = "def foo(x):\n    y = foo(x)\n    foobar = 1\n    return foo";
    // Слово под курсором — «foo» (char-index 4).
    let ranges = editor::word_occurrences(text, 4);
    // Вхождения foo как отдельного слова: позиции 4, 17 и последний foo.
    // «foobar» не должно совпадать (границы слова).
    assert_eq!(ranges.len(), 3);
    let _ = text;

    // Курсор на символе не идентификатора — пустой результат.
    let none = editor::word_occurrences("def foo", 3);
    assert!(none.is_empty());

    // Позиция вне текста.
    assert!(editor::word_occurrences("abc", 10).is_empty());

    // Слово с подчёркиванием и цифрами.
    let u = editor::word_occurrences("a_1 a_1 a2", 0);
    assert_eq!(u.len(), 2);

    // Крёстовое: вхождение без границ не учитывается.
    let b = editor::word_occurrences("foo foobar", 0);
    assert_eq!(b.len(), 1);
}

#[test]
fn test_add_next_occurrence() {
    // Первый вызов — выбирается слово под курсором.
    let mut doc = Document::from_text("foo bar foo baz foo".to_string());
    doc.set_selections(vec![Selection::cursor(0)]);
    assert!(editor::add_next_occurrence(&mut doc));
    assert_eq!(doc.selections().len(), 1);
    assert_eq!(doc.selections()[0].start(), 0);
    assert_eq!(doc.selections()[0].end(), 3);

    // Второй вызов — добавляется второе совпадение «foo».
    assert!(editor::add_next_occurrence(&mut doc));
    assert_eq!(doc.selections().len(), 2);
    let mut starts: Vec<usize> = doc.selections().iter().map(|s| s.start()).collect();
    starts.sort_unstable();
    assert_eq!(starts, vec![0, 8]);

    // Третий вызов — третье совпадение.
    assert!(editor::add_next_occurrence(&mut doc));
    assert_eq!(doc.selections().len(), 3);

    // Четвёртый вызов — все совпадения выбраны, последнее удаляется.
    assert!(editor::add_next_occurrence(&mut doc));
    assert_eq!(doc.selections().len(), 2);

    // Курсор не на слове — ничего не happens.
    let mut doc2 = Document::from_text("foo bar".to_string());
    doc2.set_selections(vec![Selection::cursor(3)]);
    assert!(!editor::add_next_occurrence(&mut doc2));
}

#[test]
fn test_word_left_right() {
    // word_left: из середины слова — к началу слова.
    assert_eq!(editor::word_left("hello world", 7), 6);
    assert_eq!(editor::word_left("hello world", 3), 0);
    // С пробелом — пропускаются к началу предыдущего слова.
    assert_eq!(editor::word_left("hello world", 5), 0);
    // Знаки препинания пропускаются.
    assert_eq!(editor::word_left("a, b, c", 3), 0);
    // word_right: из начала слова — к концу слова.
    assert_eq!(editor::word_right("hello world", 0), 5);
    assert_eq!(editor::word_right("hello world", 3), 5);
    // На пробеле — к концу следующего слова.
    assert_eq!(editor::word_right("hello world", 5), 11);
    // Знаки препинания пропускаются — к концу следующего слова.
    assert_eq!(editor::word_right("a, b", 1), 4);
    // Границы: курсор в конце — остаётся.
    assert_eq!(editor::word_right("abc", 3), 3);
    assert_eq!(editor::word_left("abc", 0), 0);
    // Пустой текст.
    assert_eq!(editor::word_left("", 0), 0);
    assert_eq!(editor::word_right("", 0), 0);
}

#[test]
fn test_terminal_history_navigation() {
    let mut term = terminal::Terminal::new();
    term.push_command("ls".to_string(), String::new(), None);
    term.push_command("cat a.py".to_string(), String::new(), None);
    term.push_command("pwd".to_string(), String::new(), None);

    // Навигация вверх: последовательное возвращение к более ранним командам.
    assert_eq!(term.previous_history().as_deref(), Some("pwd"));
    assert_eq!(term.previous_history().as_deref(), Some("cat a.py"));
    assert_eq!(term.previous_history().as_deref(), Some("ls"));
    // Дальше наверх — нет; остаёмся на самом раннем.
    assert_eq!(term.previous_history().as_deref(), Some("ls"));

    // Навигация вниз: от самого раннего к более поздним, затем выход.
    assert_eq!(term.next_history().as_deref(), Some("cat a.py"));
    assert_eq!(term.next_history().as_deref(), Some("pwd"));
    assert!(term.next_history().is_none());
}

#[test]
fn test_terminal_history_reset_on_edit() {
    let mut term = terminal::Terminal::new();
    term.push_command("ls".to_string(), String::new(), None);
    term.push_command("pwd".to_string(), String::new(), None);
    assert_eq!(term.previous_history().as_deref(), Some("pwd"));
    // Редактирование ввода сбрасывает навигацию на «будущий» конец.
    term.history_pos = term.history.len();
    assert!(term.next_history().is_none());
    assert_eq!(term.previous_history().as_deref(), Some("pwd"));
}

#[test]
fn test_indent_for_newline() {
    // Отступ копируется с предыдущей строки.
    assert_eq!(editor::indent_for_newline("    x = 1\n"), "    ");
    // Ключевой слово def с «:» — дополнительный уровень.
    assert_eq!(editor::indent_for_newline("def f():\n"), "    ");
    // Вложенная функция.
    assert_eq!(
        editor::indent_for_newline("def f():\n    def g():\n"),
        "        "
    );
    // Открывающая скобка — дополнительный уровень.
    assert_eq!(editor::indent_for_newline("x = (\n"), "    ");
    // Закрывающая строка без открывателя — без добавления.
    assert_eq!(editor::indent_for_newline("x = (1 +\n"), "");
    // Без перевода строки — пустой отступ.
    assert_eq!(editor::indent_for_newline("def f():"), "");
    // Пустая строка.
    assert_eq!(editor::indent_for_newline("\n"), "");
    // Первая строка пуста, вторая с отступом.
    assert_eq!(editor::indent_for_newline("\n    pass\n"), "    ");
}

#[test]
fn test_line_first_last_char() {
    // Первая строка, курсор в середине — к первому символу.
    assert_eq!(editor::line_first_char("hello world", 0), 0);
    // Строка с отступом — к первому не-пробелу.
    assert_eq!(editor::line_first_char("    x = 1", 0), 4);
    // Вторая строка.
    assert_eq!(editor::line_first_char("ab\n    cd", 1), 7);
    // Пустая строка — начало строки.
    assert_eq!(editor::line_first_char("ab\n", 1), 3);
    // Строка из пробелов — начало строки.
    assert_eq!(editor::line_first_char("ab\n   ", 1), 3);
    // Последний символ строки (позиция после него).
    assert_eq!(editor::line_last_char("hello world", 0), 11);
    // Строка с отступом — после последнего не-пробельного символа.
    assert_eq!(editor::line_last_char("    x = 1  ", 0), 9);
    // Вторая строка.
    assert_eq!(editor::line_last_char("ab\ncd", 1), 5);
    // Пустая строка — конец строки.
    assert_eq!(editor::line_last_char("ab\n", 1), 3);
}

#[test]
fn test_rename_symbol() {
    // Замена всех совпадений слова.
    let mut doc = Document::from_text("foo bar foo baz foo".to_string());
    doc.set_selections(vec![Selection::cursor(0)]);
    assert!(editor::rename_symbol(&mut doc, "qux"));
    assert_eq!(doc.text(), "qux bar qux baz qux");

    // Рефакторинг длиннее и короче.
    let mut doc2 = Document::from_text("abc abc".to_string());
    doc2.set_selections(vec![Selection::cursor(0)]);
    assert!(editor::rename_symbol(&mut doc2, "longer_name"));
    assert_eq!(doc2.text(), "longer_name longer_name");

    // Курсор на пробеле — не renames.
    let mut doc3 = Document::from_text("foo bar".to_string());
    doc3.set_selections(vec![Selection::cursor(3)]);
    assert!(!editor::rename_symbol(&mut doc3, "baz"));

    // Пустое имя — не renames.
    let mut doc4 = Document::from_text("foo bar".to_string());
    doc4.set_selections(vec![Selection::cursor(0)]);
    assert!(!editor::rename_symbol(&mut doc4, ""));

    // Рефакторинг — один шаг undo.
    let mut doc5 = Document::from_text("foo bar foo".to_string());
    doc5.set_selections(vec![Selection::cursor(0)]);
    assert!(editor::rename_symbol(&mut doc5, "baz"));
    assert!(doc5.can_undo());
    assert!(doc5.undo());
    assert_eq!(doc5.text(), "foo bar foo");
}

#[test]
fn test_format_document() {
    // Простой документ без скобок — отступы сбрасываются.
    let mut doc = Document::from_text("x = 1\n    y = 2\n        z = 3\n".to_string());
    editor::format_document(&mut doc);
    assert_eq!(doc.text(), "x = 1\ny = 2\nz = 3\n");

    // Глубина по скобкам: открывающая скобка добавляет уровень.
    let mut doc2 = Document::from_text("foo(a,\n    b,\n)\n".to_string());
    editor::format_document(&mut doc2);
    assert_eq!(doc2.text(), "foo(a,\n    b,\n)\n");

    // Вложенные скобки разных типов.
    let mut doc3 = Document::from_text("def f():\nreturn (x\n+ y)\n".to_string());
    editor::format_document(&mut doc3);
    assert_eq!(doc3.text(), "def f():\nreturn (x\n    + y)\n");

    // Крёстный баланс скобок не уходит в отрицательную глубину.
    let mut doc4 = Document::from_text(")\n(".to_string());
    editor::format_document(&mut doc4);
    assert_eq!(doc4.text(), ")\n(");

    // Пустые строки остаются пустыми.
    let mut doc5 = Document::from_text("a\n\n(\n\nb\n)".to_string());
    editor::format_document(&mut doc5);
    assert_eq!(doc5.text(), "a\n\n(\n\n    b\n)");

    //Текст без завершающего перевода строки не получает его.
    let mut doc6 = Document::from_text("a\n b".to_string());
    editor::format_document(&mut doc6);
    assert_eq!(doc6.text(), "a\nb");
}

#[test]
fn test_toggle_comment_line() {
    assert_eq!(editor::toggle_comment_line("x = 1\n"), "# x = 1\n");
    assert_eq!(editor::toggle_comment_line("# x = 1\n"), "x = 1\n");
    assert_eq!(editor::toggle_comment_line("    # x = 1\n"), "    x = 1\n");
    assert_eq!(editor::toggle_comment_line("\n"), "# \n");
    assert_eq!(editor::toggle_comment_line("#\n"), "\n");
    assert_eq!(editor::toggle_comment_line("#  x\n"), " x\n");
}

#[test]
fn test_toggle_line_comments() {
    let mut doc = Document::from_text("x = 1\ny = 2\n".to_string());
    doc.set_cursor(0);
    editor::toggle_line_comments(&mut doc);
    assert_eq!(doc.text(), "# x = 1\ny = 2\n");
    editor::toggle_line_comments(&mut doc);
    assert_eq!(doc.text(), "x = 1\ny = 2\n");

    // Мультикурсор: две строки.
    let mut doc2 = Document::from_text("a = 1\nb = 2\nc = 3\n".to_string());
    doc2.set_cursor(0);
    editor::add_cursor(&mut doc2, 8);
    editor::toggle_line_comments(&mut doc2);
    assert_eq!(doc2.text(), "# a = 1\n# b = 2\nc = 3\n");
    // Два курсора в одной строке — один тоггл, не два.
    let mut doc3 = Document::from_text("a = 1\nb = 2\n".to_string());
    doc3.set_cursor(0);
    editor::add_cursor(&mut doc3, 2);
    editor::toggle_line_comments(&mut doc3);
    assert_eq!(doc3.text(), "# a = 1\nb = 2\n");
}

#[test]
fn test_duplicate_and_delete_lines() {
    let mut doc = Document::from_text("first\nsecond\nthird\n".to_string());
    doc.set_cursor(0);
    editor::duplicate_lines(&mut doc);
    assert_eq!(doc.text(), "first\nfirst\nsecond\nthird\n");
    editor::delete_lines(&mut doc);
    assert_eq!(doc.text(), "first\nsecond\nthird\n");

    // Мультикурсор: дублирование двух строк (byte-offset'ы 0 и 2).
    let mut doc2 = Document::from_text("a\nb\nc\n".to_string());
    doc2.set_cursor(0);
    editor::add_cursor(&mut doc2, 2);
    editor::duplicate_lines(&mut doc2);
    assert_eq!(doc2.text(), "a\na\nb\nb\nc\n");

    // Удаление двух строк (rows 0 и 2 → остаются b и d).
    let mut doc3 = Document::from_text("a\nb\nc\nd\n".to_string());
    doc3.set_cursor(0);
    editor::add_cursor(&mut doc3, 4);
    editor::delete_lines(&mut doc3);
    assert_eq!(doc3.text(), "b\nd\n");
}

#[test]
fn test_indent_lines() {
    let mut doc = Document::from_text("a = 1\nb = 2\nc = 3\n".to_string());
    doc.set_cursor(0);
    editor::indent_lines(&mut doc, 1);
    assert_eq!(doc.text(), "    a = 1\nb = 2\nc = 3\n");
    editor::indent_lines(&mut doc, -1);
    assert_eq!(doc.text(), "a = 1\nb = 2\nc = 3\n");

    // Мультикурсор: два строки с отступом.
    let mut doc2 = Document::from_text("x\ny\nz\n".to_string());
    doc2.set_cursor(0);
    editor::add_cursor(&mut doc2, 2);
    editor::indent_lines(&mut doc2, 1);
    assert_eq!(doc2.text(), "    x\n    y\nz\n");

    // Dedent: убирает не более 4 символов отступа.
    let mut doc3 = Document::from_text("        a\n".to_string());
    doc3.set_cursor(0);
    editor::indent_lines(&mut doc3, -1);
    assert_eq!(doc3.text(), "    a\n");
    editor::indent_lines(&mut doc3, -1);
    assert_eq!(doc3.text(), "a\n");
    // Дальше — без отступа, строка не трогается.
    editor::indent_lines(&mut doc3, -1);
    assert_eq!(doc3.text(), "a\n");
}

#[test]
fn test_parse_gitignore() {
    let text = "\
# комментарий
*.log
build/
!keep.log
/anchored.txt
?.tmp
src/**/test.rs
";
    let pats = filetree::parse_gitignore(text);
    assert_eq!(pats.len(), 6);
    assert_eq!(pats[0].pattern, "*.log");
    assert!(!pats[0].negated);
    assert!(!pats[0].dir_only);
    assert_eq!(pats[1].pattern, "build");
    assert!(pats[1].dir_only);
    assert!(pats[2].negated);
    assert_eq!(pats[3].pattern, "anchored.txt");
    assert!(pats[3].anchored);
}

#[test]
fn test_is_ignored() {
    let pats = filetree::parse_gitignore("*.log\nbuild/\n!keep.log\n/secret.txt\n");
    assert!(filetree::is_ignored("a.log", false, &pats));
    assert!(filetree::is_ignored("sub/deep/b.log", false, &pats));
    assert!(!filetree::is_ignored("keep.log", false, &pats));
    assert!(filetree::is_ignored("build", true, &pats));
    // build/ не игнорирует файл с таким именем (dir_only).
    assert!(!filetree::is_ignored("build", false, &pats));
    // Привязанное правило.
    assert!(filetree::is_ignored("secret.txt", false, &pats));
    assert!(!filetree::is_ignored("sub/secret.txt", false, &pats));
    // Унаследование: файл внутри игнорированного каталога.
    assert!(filetree::is_ignored("build/out.txt", false, &pats));
}

#[test]
fn test_glob_match_special() {
    let pats = filetree::parse_gitignore("*.py\n?.tmp\n**/generated.rs\n");
    assert!(filetree::is_ignored("main.py", false, &pats));
    assert!(filetree::is_ignored("src/app.py", false, &pats));
    assert!(filetree::is_ignored("a.tmp", false, &pats));
    assert!(!filetree::is_ignored("ab.tmp", false, &pats));
    assert!(filetree::is_ignored("generated.rs", false, &pats));
    assert!(filetree::is_ignored("src/gen/generated.rs", false, &pats));
}

#[test]
fn test_filetree_respects_gitignore() {
    let root = std::env::temp_dir().join("rs_gitignore");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join(".gitignore"), "*.log\nsrc/\n!src/keep.py\n").unwrap();
    std::fs::write(root.join("main.py"), "x = 1").unwrap();
    std::fs::write(root.join("debug.log"), "noise").unwrap();
    std::fs::write(root.join("src").join("mod.py"), "y = 2").unwrap();
    std::fs::write(root.join("src").join("keep.py"), "z = 3").unwrap();

    let tree = filetree::FileTree::build(&root);
    let names: Vec<&str> = tree.root_children().keys().map(|s| s.as_str()).collect();
    assert!(names.contains(&"main.py"));
    assert!(!names.contains(&"debug.log"));
    // Как в git: файл внутрь игнорированного каталога не включается
    // обратно (родительский каталог исключён — src/ целиком скрыт).
    assert!(!names.contains(&"src"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_filter_files_by_name() {
    let files = vec![
        std::path::PathBuf::from("src/main.rs"),
        std::path::PathBuf::from("src/editor.rs"),
        std::path::PathBuf::from("src/app.rs"),
        std::path::PathBuf::from("demo/main.py"),
    ];
    // Пустой запрос — всё.
    assert_eq!(filetree::filter_files_by_name(&files, "").len(), 4);
    // Подстрока (без учёта регистра).
    let rs: Vec<_> = filetree::filter_files_by_name(&files, "rs");
    assert_eq!(rs.len(), 3);
    let upper: Vec<_> = filetree::filter_files_by_name(&files, "MAIN");
    assert_eq!(upper.len(), 2);
    // Нет совпадений.
    assert!(filetree::filter_files_by_name(&files, "zz").is_empty());
}

#[test]
fn test_expand_path_unwraps_dirs() {
    let root = std::env::temp_dir().join("rs_expand");
    std::fs::create_dir_all(root.join("src").join("inner")).unwrap();
    std::fs::write(root.join("src").join("inner").join("a.rs"), "").unwrap();

    let mut tree = filetree::FileTree::build(&root);
    // Изначально свернуто.
    let node = tree.root_children().get("src").cloned().unwrap();
    assert!(!node.is_expanded());
    // Развернуть путь.
    assert!(tree.expand_path(&["src".into(), "inner".into()]));
    // Теперь развёрнуто.
    let node = tree.root_children().get("src").cloned().unwrap();
    assert!(node.is_expanded());
    // Несуществующий путь.
    assert!(!tree.expand_path(&["nope".into()]));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_find_node_by_path() {
    let root = std::env::temp_dir().join("rs_find");
    std::fs::create_dir_all(root.join("src").join("inner")).unwrap();
    std::fs::write(root.join("src").join("inner").join("a.rs"), "").unwrap();
    std::fs::write(root.join("top.py"), "").unwrap();

    let tree = filetree::FileTree::build(&root);
    // Файл — возвращается сам файл (не потомок и не None).
    let f = tree.find(std::path::Path::new("top.py")).unwrap();
    assert!(!f.is_dir());
    assert_eq!(f.name(), "top.py");
    // Каталог на корневом уровне.
    let d = tree.find(std::path::Path::new("src")).unwrap();
    assert!(d.is_dir());
    assert_eq!(d.name(), "src");
    // Вложенный каталог.
    let inner = tree.find(std::path::Path::new("src/inner")).unwrap();
    assert!(inner.is_dir());
    assert_eq!(inner.name(), "inner");
    // Вложенный файл.
    let af = tree
        .find(std::path::Path::new("src/inner/a.rs"))
        .unwrap();
    assert!(!af.is_dir());
    assert_eq!(af.name(), "a.rs");
    // Несуществующий путь.
    assert!(tree.find(std::path::Path::new("nope")).is_none());
    // Из файла нельзя спускаться дальше.
    assert!(tree.find(std::path::Path::new("top.py/x")).is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_visible_nodes_flat_order() {
    let root = std::env::temp_dir().join("rs_visible");
    std::fs::create_dir_all(root.join("src").join("inner")).unwrap();
    std::fs::write(root.join("src").join("inner").join("a.rs"), "").unwrap();
    std::fs::write(root.join("top.py"), "").unwrap();

    let mut tree = filetree::FileTree::build(&root);
    // Изначально только корневые узлы видны.
    let vis = tree.visible_nodes("");
    assert_eq!(vis.len(), 2);
    assert!(vis.iter().any(|(p, _)| p == &vec!["top.py".to_string()]));
    assert!(vis.iter().any(|(p, _)| p == &vec!["src".to_string()]));
    // Развернули src и inner — появляется a.rs.
    tree.set_expanded_by_path(&["src".into()], true);
    tree.set_expanded_by_path(&["src".into(), "inner".into()], true);
    let vis = tree.visible_nodes("");
    assert_eq!(vis.len(), 4);
    // Порядок: src, src/inner, src/inner/a.rs, top.py (в зависимости от
    // BTreeMap-сортировки — проверяем наличие, а не строгий порядок).
    assert!(vis.iter().any(|(p, _)| p == &vec!["src".to_string(), "inner".to_string()]));
    assert!(vis
        .iter()
        .any(|(p, _)| p == &vec!["src".to_string(), "inner".to_string(), "a.rs".to_string()]));
    // set_expanded_by_path для файла — false.
    assert!(!tree.set_expanded_by_path(&["top.py".into()], true));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_terminal_search_history() {
    let mut term = Terminal::new();
    term.push_command("ls -la".to_string(), "out".to_string(), None);
    term.push_command("cd src".to_string(), "ok".to_string(), None);
    term.push_command("run demo.py".to_string(), "hello".to_string(), None);
    // Пустой запрос — пусто.
    assert!(term.search_history("").is_empty());
    // Подстрока находит соответствующие команды.
    let s = term.search_history("d");
    assert_eq!(s.len(), 2);
    assert!(s.iter().any(|c| c == "cd src"));
    assert!(s.iter().any(|c| c == "run demo.py"));
    // Регистр не важен.
    let s2 = term.search_history("LS");
    assert_eq!(s2.len(), 1);
    assert!(s2.iter().any(|c| c == "ls -la"));
    // Нет совпадений.
    assert!(term.search_history("zzz").is_empty());
}

#[test]
fn test_terminal_command_completions() {
    let mut term = Terminal::new();
    term.push_command("ls".to_string(), "listing".to_string(), None);
    term.push_command("cd src".to_string(), "ok".to_string(), None);
    // Пустой префикс — нет подсказок.
    assert!(term.command_completions("").is_empty());
    // По префиксу.
    let cd = term.command_completions("c");
    assert!(cd.iter().any(|c| c == "cd"));
    // Регистр не важен.
    assert!(term.command_completions("LS").iter().any(|c| c == "ls"));
    // Команда из истории (`cd src`) по префиксу первого слова.
    let open = term.command_completions("c");
    assert!(open.iter().any(|c| c == "cd"));
    // Несуществующий префикс.
    assert!(term.command_completions("zzz").is_empty());
}

#[test]
fn test_terminal_run_command() {
    let root = std::env::temp_dir().join("rs_run_cmd");
    std::fs::create_dir_all(&root).unwrap();
    let py = root.join("hello.py");
    std::fs::write(&py, "print('hello from test')\n").unwrap();
    // Запуск не выполняется синхронно — выполняется асинхронный запрос
    // со сложным путем, без блокирующего выполнения.
    let out = terminal::execute_command(&root, "run hello.py");
    assert_eq!(out.start_run, Some(py.clone()));
    assert!(out.text.is_empty());
    assert!(out.exit_code.is_none());
    // run без аргумента — ошибка.
    let err = terminal::execute_command(&root, "run");
    assert!(err.exit_code.is_some());
    assert!(err.start_run.is_none());
    // Несуществующий файл — ошибка.
    let err2 = terminal::execute_command(&root, "run nope.py");
    assert!(err2.exit_code.is_some());
    // Абсолютный путь — отклонён (не может выйти за корень).
    let err3 = terminal::execute_command(&root, "run /etc/passwd");
    assert!(err3.exit_code.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_output_buffer_limits_storage() {
    // Лимит хранения: больше MAX_RUN_OUTPUT_CHARS — обрезка.
    let mut buf = terminal::OutputBuffer::new();
    let chunk = "x".repeat(1000);
    // Набираем до ровного лимита (100 кусков по 1000 символов).
    while buf.text().chars().count() < terminal::MAX_RUN_OUTPUT_CHARS {
        buf.push_str(&chunk);
    }
    assert_eq!(buf.text().chars().count(), terminal::MAX_RUN_OUTPUT_CHARS);
    assert!(!buf.is_truncated());
    // Следующий кусок превышает лимит — буфер обрезается и фиксируется.
    buf.push_str(&chunk);
    assert!(buf.is_truncated());
    let len = buf.text().chars().count();
    // Дополнительный кусок не расширяет буфер за лимит.
    buf.push_str(&chunk);
    assert_eq!(buf.text().chars().count(), len);
    assert!(buf.is_truncated());
}

#[test]
fn test_interpreter_selection() {
    let py = std::path::Path::new("demo/main.py");
    assert_eq!(terminal::interpreter_for(py), Some("python3"));
    let sh = std::path::Path::new("script.sh");
    assert_eq!(terminal::interpreter_for(sh), None);
    let noext = std::path::Path::new("binary");
    assert_eq!(terminal::interpreter_for(noext), None);
    // Расширение с большим регистром тоже распознаётся.
    let py_upper = std::path::Path::new("main.PY");
    assert_eq!(terminal::interpreter_for(py_upper), Some("python3"));
}

#[test]
fn test_debugger_available_with_protocol() {
    // Реальная отладка подключена (pdb) — UI предоставляет управление.
    assert!(crate::debugger::AVAILABLE);
    // Запасное сообщение всё ещё существует на случай, если отладка
    // в какой-то версии окажется недоступной.
    assert!(!crate::debugger::UNAVAILABLE_MESSAGE.is_empty());
}

#[test]
fn test_save_as_updates_path_and_clears_dirty() {
    let dir = std::env::temp_dir().join("rs_save_as");
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("new_name.py");
    let _ = std::fs::remove_file(&target);
    let mut doc = Document::from_text("print('hi')\n".to_string());
    doc.insert_text(0, "# edited");
    assert!(doc.is_dirty());
    assert!(doc.path().is_none());
    // Сохранение по новому пути: файл создан, путь обновлён, dirty сброшен.
    doc.save_as(&target).unwrap();
    assert_eq!(doc.path(), Some(target.as_path()));
    assert!(!doc.is_dirty());
    let on_disk = std::fs::read_to_string(&target).unwrap();
    assert!(on_disk.contains("print('hi')"));
    // Перезапись существующего файла — данные обновляются.
    doc.insert_text(0, "# v2");
    doc.save_as(&target).unwrap();
    let on_disk = std::fs::read_to_string(&target).unwrap();
    assert!(on_disk.contains("# v2"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_save_as_failure_keeps_document() {
    let dir = std::env::temp_dir().join("rs_save_as_fail");
    std::fs::create_dir_all(&dir).unwrap();
    // Несуществующий подкаталог — запись должна провалиться.
    let bad = dir.join("no_such_dir").join("f.py");
    let mut doc = Document::from_text("keep me\n".to_string());
    doc.insert_text(0, "# dirty");
    let err = doc.save_as(&bad).unwrap_err();
    // При ошибке документ не трогается: содержимое, dirty и отсутствие
    // пути сохраняются.
    assert!(doc.path().is_none());
    assert!(doc.is_dirty());
    assert!(doc.text().contains("# dirty"));
    assert!(!err.to_string().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_save_target_path_validation() {
    use std::path::Path;
    let dir = Path::new("/tmp/rs_target");
    // Корректное имя.
    let ok = crate::document::save_target_path(dir, "main.py").unwrap();
    assert_eq!(ok, dir.join("main.py"));
    // Имя с пробелами по краям — обрезается.
    let ok2 = crate::document::save_target_path(dir, "  file.txt  ").unwrap();
    assert_eq!(ok2, dir.join("file.txt"));
    // Пустое имя — ошибка.
    assert!(crate::document::save_target_path(dir, "").is_err());
    assert!(crate::document::save_target_path(dir, "   ").is_err());
    // Разделители в имени — ошибка.
    assert!(crate::document::save_target_path(dir, "a/b.py").is_err());
    assert!(crate::document::save_target_path(dir, "a\\b.py").is_err());
    // Точки обхождения — ошибка.
    assert!(crate::document::save_target_path(dir, "..").is_err());
    assert!(crate::document::save_target_path(dir, ".").is_err());
}

#[test]
fn test_node_matches_filter() {
    let root = std::env::temp_dir().join("rs_filter");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src").join("main.rs"), "").unwrap();
    std::fs::write(root.join("src").join("editor.rs"), "").unwrap();
    std::fs::create_dir_all(root.join("demo")).unwrap();
    std::fs::write(root.join("demo").join("main.py"), "").unwrap();
    let tree = filetree::FileTree::build(&root);
    // Пустой запрос — всё совпадает.
    for node in tree.snapshot() {
        assert!(filetree::node_matches(&node, ""));
    }
    // По подстроке.
    let src = tree.root_children().get("src").cloned().unwrap();
    assert!(filetree::node_matches(&src, "src"));
    assert!(filetree::node_matches(&src, "editor"));
    // Каталог с совпадающим потомком.
    assert!(filetree::node_matches(&src, "main.rs"));
    // Несовпадающий.
    assert!(!filetree::node_matches(&src, "zzzz"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_row_of_cursor() {
    let mut doc = Document::from_text("a\nb\nc\n".to_string());
    // Курсор на первой строке.
    doc.set_cursor(0);
    assert_eq!(doc.row_of_cursor(), 1);
    // Курсор в начале второй строки (index 2).
    doc.set_cursor(2);
    assert_eq!(doc.row_of_cursor(), 2);
    // Курсор на третьей строке.
    doc.set_cursor(4);
    assert_eq!(doc.row_of_cursor(), 3);
}

#[test]
fn test_move_line_up() {
    let mut doc = Document::from_text("a\nb\nc\n".to_string());
    // Курсор на второй строке.
    doc.set_cursor(2);
    assert!(doc.move_line_up());
    assert_eq!(doc.text(), "b\na\nc\n");
    // Курсор перешёл на первую строку.
    assert_eq!(doc.row_of_cursor(), 1);
    // Уже вверху — false.
    assert!(!doc.move_line_up());
}

#[test]
fn test_move_line_down() {
    let mut doc = Document::from_text("a\nb\nc\n".to_string());
    // Курсор на первой строке.
    doc.set_cursor(0);
    assert!(doc.move_line_down());
    assert_eq!(doc.text(), "b\na\nc\n");
    // Курсор перешёл на вторую строку.
    assert_eq!(doc.row_of_cursor(), 2);
    // Переместить на третью строку.
    assert!(doc.move_line_down());
    assert_eq!(doc.text(), "b\nc\na\n");
    assert_eq!(doc.row_of_cursor(), 3);
    // Уже внизу — false.
    assert!(!doc.move_line_down());
}

#[test]
fn test_move_line_preserves_indent() {
    let mut doc = Document::from_text("    x\ny\n".to_string());
    // Курсор на второй строке (позиция «y»).
    doc.set_cursor(6);
    assert!(doc.move_line_up());
    assert_eq!(doc.text(), "y\n    x\n");
    // Столбец курсора сохраняется (не съезжает в начало).
    doc.set_cursor(0);
    assert!(doc.move_line_down());
    assert_eq!(doc.text(), "    x\ny\n");
    assert_eq!(doc.row_of_cursor(), 2);
}

#[test]
fn test_copy_line_up() {
    let mut doc = Document::from_text("a\nb\nc\n".to_string());
    // Курсор на второй строке.
    doc.set_cursor(2);
    assert!(doc.copy_line_up());
    // Скопирована вторая строка вверх перед первой.
    assert_eq!(doc.text(), "b\na\nb\nc\n");
    // Курсор перешёл на копию (на строку «b» сверху).
    assert_eq!(doc.row_of_cursor(), 1);
    // Вверх от первой строки — false.
    doc.set_cursor(0);
    assert!(!doc.copy_line_up());
}

#[test]
fn test_copy_line_down() {
    let mut doc = Document::from_text("a\nb\nc\n".to_string());
    // Курсор на первой строке.
    doc.set_cursor(0);
    assert!(doc.copy_line_down());
    // Скопирована первая строка вниз после второй.
    assert_eq!(doc.text(), "a\nb\na\nc\n");
    // Курсор перешёл на копию (третья строка).
    assert_eq!(doc.row_of_cursor(), 3);
    // Вниз от последней строки — false.
    doc.set_cursor(6);
    assert!(!doc.copy_line_down());
}

#[test]
fn test_matching_bracket() {
    let text = "fn f(a, b) { g(c) }";
    let chars: Vec<char> = text.chars().collect();
    // Открывающая «(» в `f(` — пару закрывающая после `b`.
    let open_paren = chars.iter().position(|&c| c == '(').unwrap();
    let range = editor::matching_bracket(text, open_paren).unwrap();
    assert_eq!(&text[range.clone()], "(a, b)");
    // Закрывающая скобка той же пары (первая ')' после открытой).
    let close_paren = chars
        .iter()
        .enumerate()
        .find(|(i, &c)| c == ')' && *i > open_paren)
        .unwrap()
        .0;
    let range2 = editor::matching_bracket(text, close_paren).unwrap();
    assert_eq!(&text[range2.clone()], "(a, b)");
    // Круглые скобки совпадают с круглыми.
    let open_brace = chars.iter().position(|&c| c == '{').unwrap();
    let brace = editor::matching_bracket(text, open_brace).unwrap();
    assert_eq!(&text[brace.clone()], "{ g(c) }");
    // Вложенность: для внутренней `(` — пара `(c)`.
    let inner_open = chars
        .iter()
        .enumerate()
        .find(|(i, &c)| c == '(' && *i > open_paren)
        .unwrap()
        .0;
    let inner_range = editor::matching_bracket(text, inner_open).unwrap();
    assert_eq!(&text[inner_range.clone()], "(c)");
    // Не скобка — None.
    let a = chars.iter().position(|&c| c == 'a').unwrap();
    assert!(editor::matching_bracket(text, a).is_none());
    // Непарная скобка.
    let bad = "abc(def";
    let bc = bad.chars().position(|c| c == '(').unwrap();
    assert!(editor::matching_bracket(bad, bc).is_none());
}

#[test]
fn test_auto_close_for() {
    assert_eq!(editor::auto_close_for('('), Some(')'));
    assert_eq!(editor::auto_close_for('['), Some(']'));
    assert_eq!(editor::auto_close_for('{'), Some('}'));
    assert_eq!(editor::auto_close_for('"'), Some('"'));
    assert_eq!(editor::auto_close_for('\''), Some('\''));
    assert_eq!(editor::auto_close_for('`'), Some('`'));
    // Не открывающая скобка — None.
    assert_eq!(editor::auto_close_for(')'), None);
    assert_eq!(editor::auto_close_for('x'), None);
}

#[test]
fn test_is_auto_pair_open_close() {
    assert!(editor::is_auto_pair_open('('));
    assert!(editor::is_auto_pair_open('['));
    assert!(editor::is_auto_pair_open('{'));
    assert!(editor::is_auto_pair_open('"'));
    assert!(!editor::is_auto_pair_open(')'));
    assert!(!editor::is_auto_pair_open('x'));
    assert!(editor::is_auto_pair_close(')'));
    assert!(editor::is_auto_pair_close(']'));
    assert!(editor::is_auto_pair_close('}'));
    assert!(editor::is_auto_pair_close('"'));
    assert!(!editor::is_auto_pair_close('('));
    assert!(!editor::is_auto_pair_close('x'));
}

#[test]
fn test_trailing_whitespace_ranges() {
    // Пустой текст.
    assert_eq!(editor::trailing_whitespace_ranges(""), Vec::<std::ops::Range<usize>>::new());
    // Строка без trailing whitespace.
    assert_eq!(editor::trailing_whitespace_ranges("hello"), Vec::<std::ops::Range<usize>>::new());
    // Одна строка с пробелами в конце.
    let r = editor::trailing_whitespace_ranges("hello   ");
    assert_eq!(r, vec![5..8]);
    // Tab в конце строки.
    let r = editor::trailing_whitespace_ranges("hello\t");
    assert_eq!(r, vec![5..6]);
    // Две строки, trailing whitespace только во второй.
    let r = editor::trailing_whitespace_ranges("hello\nworld   ");
    assert_eq!(r, vec![11..14]);
    // Trailing whitespace в обеих строках.
    let r = editor::trailing_whitespace_ranges("a  \nb\t\t");
    assert_eq!(r, vec![1..3, 5..7]);
    // Пустой текст с пустыми строками (только \n) — нет trailing whitespace.
    assert_eq!(
        editor::trailing_whitespace_ranges("\n\n"),
        Vec::<std::ops::Range<usize>>::new()
    );
    // Строка, состоящая только из пробелов.
    let r = editor::trailing_whitespace_ranges("   ");
    assert_eq!(r, vec![0..3]);
    // Последняя строка без \n с trailing whitespace.
    let r = editor::trailing_whitespace_ranges("x\ny  ");
    assert_eq!(r, vec![3..5]);
    // Смешанные пробелы и табуляции.
    let r = editor::trailing_whitespace_ranges("code \t \nnext");
    assert_eq!(r, vec![4..7]);
}

#[test]
fn test_word_bounds() {
    // Слово в начале.
    assert_eq!(editor::word_bounds("hello world", 0), Some((0, 5)));
    // Слово в середине.
    assert_eq!(editor::word_bounds("hello world", 6), Some((6, 11)));
    // Слово с цифрами и подчёркиванием.
    assert_eq!(editor::word_bounds("foo_bar2 baz", 0), Some((0, 8)));
    // Позиция на пробеле — None.
    assert_eq!(editor::word_bounds("hello world", 5), None);
    // Позиция за пределами — None.
    assert_eq!(editor::word_bounds("hello", 10), None);
    // Пустой текст — None.
    assert_eq!(editor::word_bounds("", 0), None);
    // Слово с кириллицей.
    assert_eq!(editor::word_bounds("привет мир", 0), Some((0, 6)));
    // Два слова подряд (позиция на втором слове).
    assert_eq!(editor::word_bounds("abc def", 4), Some((4, 7)));
    // Позиция внутри слова с конца.
    assert_eq!(editor::word_bounds("hello world", 10), Some((6, 11)));
}

// ---------------------------------------------------------------------------
// Протокол отладчика pdb (src/pdb.rs)
// ---------------------------------------------------------------------------

#[test]
fn test_pdb_prompt() {
    assert!(crate::pdb::has_prompt("some output\n> /home/me/x.py(12)<module>\n(Pdb) "));
    assert!(!crate::pdb::has_prompt("nothing here"));
    assert_eq!(crate::pdb::PROMPT, "(Pdb)");
}

#[test]
fn test_pdb_break_commands() {
    assert_eq!(crate::pdb::break_command("a/b.py", 33), "break a/b.py:33".to_string());
    let pairs = vec![("a.py".to_string(), 1usize), ("b.py".to_string(), 2usize)];
    let cmds = crate::pdb::breakpoint_commands(&pairs);
    assert_eq!(cmds, vec!["break a.py:1".to_string(), "break b.py:2".to_string()]);
}

#[test]
fn test_pdb_step_commands() {
    use crate::pdb::StepAction;
    assert_eq!(crate::pdb::step_command(StepAction::Continue), "continue");
    assert_eq!(crate::pdb::step_command(StepAction::Next), "next");
    assert_eq!(crate::pdb::step_command(StepAction::Step), "step");
    assert_eq!(crate::pdb::step_command(StepAction::Return), "return");
    assert_eq!(crate::pdb::step_command(StepAction::Quit), "quit");
}

#[test]
fn test_pdb_stopped_row() {
    // Формат pdb: путь(строка)<функция>
    assert_eq!(
        crate::pdb::stopped_row("/home/me/project/main.py(17)<module>"),
        Some(17)
    );
    assert_eq!(
        crate::pdb::stopped_row("  > /tmp/a.py(42)<f>\n(Pdb) "),
        Some(42)
    );
    // Последнее совпадение wins.
    assert_eq!(
        crate::pdb::stopped_row("main.py(5)<module>\nmain.py(9)<f>"),
        Some(9)
    );
    // Если нет .py — отрабатывает общий парсинг `(N)`.
    assert_eq!(crate::pdb::stopped_row("file(123)"), Some(123));
    assert_eq!(crate::pdb::stopped_row("nothing"), None);
}

#[test]
fn test_pdb_parse_locals_simple() {
    let text = "{'x': 1, 'y': 'hello', 'z': None}";
    let vars = crate::pdb::parse_locals(text);
    assert_eq!(vars.get("x").map(|s| s.as_str()), Some("1"));
    assert_eq!(vars.get("y").map(|s| s.as_str()), Some("'hello'"));
    assert_eq!(vars.get("z").map(|s| s.as_str()), Some("None"));
}

#[test]
fn test_pdb_parse_locals_nested_structures() {
    // Вложенные скобки и скобки внутри строк — не путать с разделителями.
    let text = "{'items': [1, 2, (3, 4)], 'cfg': {'a': 1, 'b': 'x,y'}, 's': 'a,b(c)'}";
    let vars = crate::pdb::parse_locals(text);
    assert_eq!(vars.get("items").map(|s| s.as_str()), Some("[1, 2, (3, 4)]"));
    assert_eq!(vars.get("cfg").map(|s| s.as_str()), Some("{'a': 1, 'b': 'x,y'}"));
    assert_eq!(vars.get("s").map(|s| s.as_str()), Some("'a,b(c)'"));
    assert_eq!(vars.len(), 3);
}

#[test]
fn test_pdb_parse_locals_quoted_and_escaped() {
    // Реалистичное представление Python: апостроф внутри строки задаётся
    // двойными кавычками, экранированные символы остаются как \\n.
    let text = "{'name': \"O'Brien\", 'path': '/tmp/a.py', 'esc': 'line\\nbreak'}";
    let vars = crate::pdb::parse_locals(text);
    assert_eq!(vars.get("name").map(|s| s.as_str()), Some("\"O'Brien\""));
    assert_eq!(vars.get("path").map(|s| s.as_str()), Some("'/tmp/a.py'"));
    // Экранированный символ не путает парсер.
    assert!(vars.contains_key("esc"));
}

#[test]
fn test_pdb_parse_locals_empty_and_missing() {
    assert!(crate::pdb::parse_locals("no dict here").is_empty());
    assert!(crate::pdb::parse_locals("{").is_empty());
    assert!(crate::pdb::parse_locals("{}").is_empty());
}

#[test]
fn test_pdb_value_type() {
    assert_eq!(crate::pdb::value_type("1"), "int");
    assert_eq!(crate::pdb::value_type("-5"), "int");
    assert_eq!(crate::pdb::value_type("'x'"), "str");
    assert_eq!(crate::pdb::value_type("[1]"), "list");
    assert_eq!(crate::pdb::value_type("{'a':1}"), "dict");
    assert_eq!(crate::pdb::value_type("(1,2)"), "tuple");
    assert_eq!(crate::pdb::value_type("None"), "None");
    assert_eq!(crate::pdb::value_type("True"), "bool");
    assert_eq!(crate::pdb::value_type("<function>"), "object");
}

/// Интеграционный тест: реальный `python3 -m pdb` по протоколу pdb.rs.
///
/// Пропускается, если в окружении нет `python3`. Проверяет:
/// запуск, установку точки останова, приглашение, парсинг строки и
/// переменных — ровно по тому же протоколу, что использует UI.
#[test]
fn test_pdb_real_session() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    if Command::new("python3").arg("--version").spawn().is_err() {
        eprintln!("python3 не найден — интеграционный тест пропущен");
        return;
    }
    let dir = std::env::temp_dir();
    let script = dir.join("rs_ide_pdb_probe.py");
    std::fs::write(
        &script,
        "def f(a):\n    b = a + 2\n    return b\n\nx = 10\nprint(f(x))\n",
    )
    .expect("запись временного скрипта");

    let mut child = Command::new("python3")
        .arg("-m")
        .arg("pdb")
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("запуск pdb");

    let mut stdin = child.stdin.take().expect("stdin");

    // Отправляем точки останова и continue, как делает start_debug_session.
    // break по номеру строки — надёжно: pdb знает текущий файл.
    // (breakpoint_commands по полному пути покрывается unit-тестом.)
    writeln!(stdin, "break 2").expect("break");
    writeln!(stdin, "{}", crate::pdb::step_command(crate::pdb::StepAction::Continue)).expect("continue");
    writeln!(stdin, "{}", crate::pdb::locals_command()).expect("locals");
    // Завершаем сессию.
    writeln!(stdin, "{}", crate::pdb::step_command(crate::pdb::StepAction::Quit)).expect("quit");
    let _ = stdin.flush();

    // Теперь читаем весь вывод до EOF (процесс завершился после quit).
    let stdout = child.stdout.take().expect("stdout");
    let mut out = Vec::new();
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        out.push(line.expect("строка"));
    }
    let _ = child.wait();

    let text = out.join("\n");
    assert!(crate::pdb::has_prompt(&text), "ожидаем приглашение pdb:\n{text}");
    assert_eq!(
        crate::pdb::stopped_row(&text),
        Some(2),
        "ожидаем остановку на строке 2:\n{text}"
    );
    // Переменные: `p locals()` печатает словарь локалей текущего кадра
    // (здесь — функция `f`), поэтому проверяем её параметр.
    let vars = crate::pdb::parse_locals(&text);
    assert!(vars.contains_key("a"), "ожидаем параметр a в локалях:\n{text}");
    std::fs::remove_file(&script).ok();
}

// ----------------------------------------------------------------------
// Cargo-сборка: serde-миграция настроек и логика цели
// ----------------------------------------------------------------------

#[test]
fn test_settings_serde_defaults_for_old_format() {
    // Старый формат settings.json (без новых полей Cargo) должен
    // читаться с дефолтами — миграция без потери данных.
    let old = r#"{
        "light_theme": false,
        "font_size": 14.0,
        "ui_scale": 1.0,
        "word_wrap": false,
        "recent_projects": ["/tmp/proj"],
        "build_profile": "Release"
    }"#;
    let s: crate::app::Settings = serde_json::from_str(old).expect("старый формат должен читаться");
    assert!(!s.light_theme);
    assert_eq!(s.font_size, 14.0);
    assert_eq!(s.build_profile, "Release");
    assert_eq!(s.recent_projects, vec!["/tmp/proj".to_string()]);
    // Новые поля — дефолты.
    assert!(s.cargo_package.is_none());
    assert!(s.cargo_bin.is_none());
    assert!(!s.cargo_lib);
    assert!(s.cargo_run_args.is_empty());
    assert!(s.cargo_run_cwd.is_empty());
}

#[test]
fn test_settings_serde_roundtrip() {
    let mut s = crate::app::Settings::default();
    s.build_profile = "Release".to_string();
    s.cargo_package = Some("app".to_string());
    s.cargo_bin = Some("app".to_string());
    s.cargo_run_args = "--flag \"a b\"".to_string();
    s.cargo_run_cwd = "/tmp/ws".to_string();
    let json = serde_json::to_string(&s).expect("сериализация");
    let back: crate::app::Settings = serde_json::from_str(&json).expect("десериализация");
    assert_eq!(back.build_profile, "Release");
    assert_eq!(back.cargo_package, Some("app".to_string()));
    assert_eq!(back.cargo_bin, Some("app".to_string()));
    assert_eq!(back.cargo_run_args, "--flag \"a b\"");
    assert_eq!(back.cargo_run_cwd, "/tmp/ws");
}

#[test]
fn test_settings_invalid_json_falls_back_to_default() {
    let s: crate::app::Settings = serde_json::from_str("{ не json }").unwrap_or_default();
    assert_eq!(s.build_profile, "Debug");
}

#[test]
fn test_cargo_selection_valid_and_label() {
    use crate::cargo_build::{
        CargoSelection, CargoTarget, CargoWorkspace, CargoPackage, TargetKind, selection_label,
        selection_valid,
    };
    let ws = CargoWorkspace {
        root: std::path::PathBuf::from("/ws"),
        packages: vec![CargoPackage {
            name: "app".to_string(),
            targets: vec![
                CargoTarget {
                    name: "app".to_string(),
                    kind: TargetKind::Bin,
                },
                CargoTarget {
                    name: "app".to_string(),
                    kind: TargetKind::Lib,
                },
            ],
        }],
    };
    assert!(selection_valid(&CargoSelection::Workspace, &ws));
    assert!(selection_valid(
        &CargoSelection::Bin {
            package: "app".to_string(),
            name: "app".to_string()
        },
        &ws
    ));
    assert!(!selection_valid(
        &CargoSelection::Bin {
            package: "app".to_string(),
            name: "ghost".to_string()
        },
        &ws
    ));
    assert_eq!(
        selection_label(&CargoSelection::Workspace),
        "Весь workspace (--workspace)"
    );
}

#[test]
fn test_cargo_build_args_debug_release_workspace() {
    use crate::cargo_build::{build_args, CargoAction, CargoSelection};
    let debug = build_args(CargoAction::Build, "Debug", &CargoSelection::Workspace);
    assert_eq!(debug, vec!["build", "--profile", "Debug", "--workspace"]);
    let release = build_args(CargoAction::Build, "Release", &CargoSelection::Workspace);
    assert_eq!(
        release,
        vec!["build", "--profile", "Release", "--workspace"]
    );
    // Check и Test — отдельные явные действия.
    let check = build_args(CargoAction::Check, "Debug", &CargoSelection::Workspace);
    assert_eq!(check, vec!["check", "--workspace"]);
    let test = build_args(CargoAction::Test, "Debug", &CargoSelection::Workspace);
    assert_eq!(test, vec!["test", "--profile", "Debug", "--workspace"]);
}

#[test]
fn test_cargo_parse_artifacts_and_split_args() {
    use crate::cargo_build::{parse_artifacts, split_run_args};
    let out = r#"{"reason":"compiler-artifact","executable":"/ws/target/debug/app"}
     Running `target/debug/app`"#;
    let arts = parse_artifacts(out);
    assert_eq!(arts.len(), 2);
    let args = split_run_args("--flag \"a b\" c");
    assert_eq!(args, vec!["--flag", "a b", "c"]);
}

#[test]
fn test_cargo_diagnostics_jump_uses_column() {
    // parse_diagnostics разбирает колонку; jump_to_diagnostic должен
    // уметь переходить по file:line:col — проверяем разбор локации.
    let out = "error[E0308]: mismatched types\n  --> src/main.rs:10:5\n";
    let diags = crate::diagnostics::parse_diagnostics(out);
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].line, 10);
    assert_eq!(diags[0].column, 5);
}

#[test]
fn test_ensure_highlight_uses_syntect_for_known_extension() {
    // Документ с известным расширением (Rust) должен получать
    // подсветку через syntect — результат не пустой.
    let mut doc = crate::document::Document::from_file("src/main.rs", "fn main() {}\n".to_string());
    doc.ensure_highlight();
    assert!(!doc.highlighted().is_empty());
    assert!(doc.highlighted()[0].0.start == 0);
}

#[test]
fn test_ensure_highlight_syntect_ranges_stay_within_text() {
    let text = "fn main() {\n    let x = 1;\n}\n";
    let mut doc = crate::document::Document::from_file("a/b/c.rs", text.to_string());
    doc.ensure_highlight();
    let len = text.len();
    for (r, _) in doc.highlighted() {
        assert!(r.end <= len, "range выходит за текст: {r:?}");
        assert!(r.start <= r.end);
    }
}

#[test]
fn test_ensure_highlight_unknown_extension_empty() {
    // Неизвестное расширение — syntect не находит грамматику,
    // подсветка пустая (текст остаётся в базовом цвете).
    let mut doc = crate::document::Document::from_file("file.unknownext", "fn main() {}\n".to_string());
    doc.ensure_highlight();
    assert!(doc.highlighted().is_empty());
}

#[test]
fn test_ensure_highlight_without_path_falls_back_to_python() {
    // Документ без пути (новый, несохранённый) — запасной вариант:
    // токенизатор Python.
    let mut doc = crate::document::Document::from_text("def foo():\n    return 1\n".to_string());
    doc.ensure_highlight();
    assert!(!doc.highlighted().is_empty());
}
