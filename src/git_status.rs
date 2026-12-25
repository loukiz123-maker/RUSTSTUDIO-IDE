//! Git-статусы файлов через gix (чистый Rust, без вызова внешнего `git`).
//!
//! Заменяет парсинг вывода `git status --porcelain`: статусы получаются
//! напрямую через gix, без генерации строкового вывода и его разбора.
//! Реализован полный паритет с porcelain v1 — обе колонки `XY`:
//!
//! * **X** (staged, HEAD-дерево vs индекс) — через
//!   [`Repository::tree_index_status`](gix::Repository::tree_index_status);
//! * **Y** (unstaged, индекс vs рабочий каталог, плюс untracked) — через
//!   [`Platform::into_index_worktree_iter`](gix::status::Platform::into_index_worktree_iter).
//!
//! Результат — та же структура, что и раньше: `HashMap<абсолютный_путь, код_статуса>`,
//! где код — строка porcelain (`M`, `A`, `D`, `??`, `MM`, `UU`, …),
//! соответствующая прежнему `line[0..2].trim()`.
//!
//! Для не-репозитория (или ошибки открытия) возвращается пустой map —
//! как и прежняя реализация на `git status --porcelain`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gix::diff::index::ChangeRef;
use gix::status::index_worktree::iter::Summary;

/// Собрать map «абсолютный путь → код статуса» для рабочего каталога.
///
/// Коды соответствуют `git status --porcelain` (две колонки `XY`, пробелы
/// обрезаны, как в прежней реализации на парсинге строк):
/// `M` — modified, `A` — добавлен в индекс, `D` — удалён,
/// `??` — untracked, `MM` — и staged и unstaged изменение, `UU` — конфликт.
pub fn status_map(root: &Path) -> HashMap<PathBuf, String> {
    let mut map = HashMap::new();
    // Не-репозиторий или ошибка открытия — пустой map (старое поведение).
    let Ok(repo) = gix::open(root) else {
        return map;
    };

    // --- X-колонка: staged-изменения (дерево HEAD vs индекс) ---
    // Для репозиториев без HEAD (unborn) используется пустое дерево.
    let Ok(head_tree_id) = repo.head_tree_id_or_empty() else {
        return map;
    };
    // Для репозитория без индекса — пустой индекс (как в `is_dirty`).
    let Ok(index) = repo.index_or_empty() else {
        return map;
    };
    // Rename-tracking отключён — рефакторинг рефакторинга не нужен для
    // отображения статусов (как и в porcelain по умолчанию для IDE-маркеров).
    let _ = repo.tree_index_status(
        &head_tree_id,
        &*index,
        None,
        gix::status::tree_index::TrackRenames::Disabled,
        |change, _, _| {
            if let Some(rel) = std::str::from_utf8(change.location()).ok() {
                map.insert(root.join(rel), x_code(&change).to_string());
            }
            Ok(std::ops::ControlFlow::Continue(()))
        },
    );

    // --- Y-колонка: unstaged-изменения, untracked и конфликты ---
    let Ok(platform) = repo.status(gix::progress::Discard) else {
        return map;
    };
    // Без pattern'ов — все пути.
    let Ok(iter) = platform.into_index_worktree_iter(Vec::new()) else {
        return map;
    };
    for item in iter.flatten() {
        let Some(y) = y_code(&item) else {
            continue;
        };
        // Предполагаем UTF-8-пути; не-UTF-8 пропускаем (реальные Repo
        // обычно UTF-8, и это не влияет на корректность статусов).
        // BStr deref-ится к [u8], поэтому из_utf8 принимает &BStr напрямую.
        let Some(rel) = std::str::from_utf8(item.rela_path()).ok() else {
            continue;
        };
        merge_code(&mut map, root.join(rel), y);
    }
    map
}

/// Объединить X- и Y-коды в porcelain-строку, как прежний разбор
/// `line[0..2].trim()`: незаполненные колонки убираются, untracked
/// даёт `??`, конфликты — `UU` (в porcelain обе колонки `U`),
/// intent-to-add — `A` (porcelain показывает ` A`).
fn merge_code(map: &mut HashMap<PathBuf, String>, path: PathBuf, y: &str) {
    let x = map.get(&path).cloned().unwrap_or_default();
    let combined = if y == "U" {
        // Конфликт: porcelain всегда показывает `UU`.
        "UU".to_string()
    } else if x == "A" && y == "A" {
        // Intent-to-add: porcelain ` A`, после trim — `A`.
        "A".to_string()
    } else if x.is_empty() {
        if y == "?" {
            "??".to_string()
        } else {
            y.to_string()
        }
    } else if y.is_empty() {
        x
    } else {
        format!("{x}{y}")
    };
    map.insert(path, combined);
}

/// X-колонка: staged-статус (дерево HEAD vs индекс).
fn x_code(change: &ChangeRef) -> &'static str {
    match change {
        ChangeRef::Addition { .. } => "A",
        ChangeRef::Deletion { .. } => "D",
        ChangeRef::Modification { .. } => "M",
        ChangeRef::Rewrite { copy, .. } => {
            if *copy {
                "C"
            } else {
                "R"
            }
        }
    }
}

/// Y-колонка: unstaged-статус (индекс vs рабочий каталог) или untracked.
fn y_code(item: &gix::status::index_worktree::Item) -> Option<&'static str> {
    match item.summary()? {
        Summary::Removed => Some("D"),
        Summary::Modified => Some("M"),
        Summary::TypeChange => Some("T"),
        Summary::IntentToAdd => Some("A"),
        Summary::Conflict => Some("U"),
        Summary::Renamed => Some("R"),
        Summary::Copied => Some("C"),
        // Untracked (DirectoryContents с статусом Untracked) — porcelain `??`.
        Summary::Added => Some("?"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gix::dir::Entry;
    use gix::dir::entry::Status as DirStatus;
    use gix::dir::entry::{Kind, PathspecMatch};

    fn untracked_dir_item() -> gix::status::index_worktree::Item {
        gix::status::index_worktree::Item::DirectoryContents {
            entry: Entry {
                rela_path: "new_file.txt".into(),
                status: DirStatus::Untracked,
                property: None,
                disk_kind: Some(Kind::File),
                index_kind: None,
                pathspec_match: Some(PathspecMatch::Always),
            },
            collapsed_directory_status: None,
        }
    }

    #[test]
    fn test_untracked_code() {
        assert_eq!(y_code(&untracked_dir_item()), Some("?"));
    }

    #[test]
    fn test_non_repo_returns_empty() {
        let dir = std::env::temp_dir().join("ruststudio_git_status_test_nonrepo");
        std::fs::create_dir_all(&dir).expect("создать temp dir");
        let map = status_map(&dir);
        assert!(map.is_empty(), "не-репозиторий → пустой map");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_real_repo_statuses() {
        // Интеграционный тест: создаёт реальный git-репозиторий через
        // `git` CLI (только для настройки фикстура — сам статус читает
        // gix). Если `git` отсутствует, тест пропускается.
        let dir = std::env::temp_dir().join("ruststudio_git_status_test_repo");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("создать temp dir");

        let run = |args: &[&str]| -> bool {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        if !run(&["init", "-q"]) {
            eprintln!("git unavailable — skip");
            std::fs::remove_dir_all(&dir).ok();
            return;
        }
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("a.txt"), "one").expect("записать a.txt");
        run(&["add", "a.txt"]);
        run(&["commit", "-q", "-m", "init"]);
        // Unstaged-модификация отслеживаемого файла.
        std::fs::write(dir.join("a.txt"), "two").expect("записать a.txt");
        // Stage-добавление нового файла.
        std::fs::write(dir.join("b.txt"), "new").expect("записать b.txt");
        run(&["add", "b.txt"]);
        // Stage-добавление + unstaged-модификация (porcelain `AM`).
        std::fs::write(dir.join("c.txt"), "v1").expect("записать c.txt");
        run(&["add", "c.txt"]);
        std::fs::write(dir.join("c.txt"), "v2").expect("записать c.txt");

        let map = status_map(&dir);
        std::fs::remove_dir_all(&dir).ok();

        assert_eq!(map.get(&dir.join("a.txt")).map(String::as_str), Some("M"));
        assert_eq!(
            map.get(&dir.join("b.txt")).map(String::as_str),
            Some("A"),
            "staged-добавление (X-колонка) — 'A'"
        );
        assert_eq!(
            map.get(&dir.join("c.txt")).map(String::as_str),
            Some("AM"),
            "staged + unstaged — 'AM' как в porcelain"
        );
    }

    #[test]
    fn test_merge_code() {
        let mut map = HashMap::new();
        // Только Y.
        merge_code(&mut map, PathBuf::from("x"), "M");
        assert_eq!(map.get(Path::new("x")).map(String::as_str), Some("M"));
        // Только X.
        map.insert(PathBuf::from("y"), "A".to_string());
        assert_eq!(map.get(Path::new("y")).map(String::as_str), Some("A"));
        // X + Y.
        merge_code(&mut map, PathBuf::from("y"), "M");
        assert_eq!(map.get(Path::new("y")).map(String::as_str), Some("AM"));
        // Untracked без X.
        merge_code(&mut map, PathBuf::from("z"), "?");
        assert_eq!(map.get(Path::new("z")).map(String::as_str), Some("??"));
        // Конфликт — всегда `UU`.
        map.insert(PathBuf::from("c"), "M".to_string());
        merge_code(&mut map, PathBuf::from("c"), "U");
        assert_eq!(map.get(Path::new("c")).map(String::as_str), Some("UU"));
        // Intent-to-add — `A` (porcelain ` A`).
        map.insert(PathBuf::from("i"), "A".to_string());
        merge_code(&mut map, PathBuf::from("i"), "A");
        assert_eq!(map.get(Path::new("i")).map(String::as_str), Some("A"));
    }
}
