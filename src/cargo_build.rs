//! Логика сборки Cargo-проектов (чистая логика, без egui).
//!
//! Модуль реализует процесс сборки по модели Visual Studio для
//! Rust/Cargo-проектов:
//!
//! - обнаружение workspace через `cargo metadata --format-version 1
//!   --no-deps` (команда без shell, отдельные аргументы, явный cwd);
//! - модель целей: пакеты, бинарные (`bin`) и библиотечные (`lib`)
//!   цели, выбор workspace или отдельной цели;
//! - построение аргументов для действий Сборка/Проверка/Тесты/Запуск/
//!   Очистка с учётом выбранной цели и профиля Debug/Release;
//! - разбор вывода Cargo: пути к артефактам из сообщений Cargo
//!   (JSON `compiler-artifact` и plain-форматы), а также аргументов
//!   запуска бинарника.
//!
//! Всё выполнено через `std::process::Command` с отдельными аргументами
//! и явным рабочим каталогом — без shell, `sh -c` или `sudo`.

use std::path::{Path, PathBuf};

/// Действие над Cargo-проектом.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CargoAction {
    /// Сборка (`cargo build`).
    Build,
    /// Проверка (`cargo check`).
    Check,
    /// Тесты (`cargo test`).
    Test,
    /// Запуск через Cargo (`cargo run`).
    Run,
    /// Очистка (`cargo clean`).
    Clean,
}

/// Тип Cargo-цели (соответствует `kind` из `cargo metadata`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetKind {
    /// Бинарная цель (`--bin`).
    Bin,
    /// Библиотечная цель (`--lib`).
    Lib,
    /// Пример (`--example`).
    Example,
    /// Тестовый бинарь (`--test`).
    Test,
    /// Бенчмарк (`--bench`).
    Bench,
    /// Другой тип цели (например, `custom-build`).
    Other(String),
}

/// Одна Cargo-цель пакета.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CargoTarget {
    /// Имя цели (бинарника/библиотеки).
    pub name: String,
    /// Тип цели.
    pub kind: TargetKind,
}

/// Cargo-пакет со списком своих целей.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CargoPackage {
    /// Имя пакета.
    pub name: String,
    /// Цели пакета.
    pub targets: Vec<CargoTarget>,
}

/// Разобранный Cargo-workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CargoWorkspace {
    /// Корень workspace (откуда запускать cargo).
    pub root: PathBuf,
    /// Пакеты workspace (в порядке вывода `cargo metadata`).
    pub packages: Vec<CargoPackage>,
}

/// Выбор цели сборки.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CargoSelection {
    /// Весь workspace (`--workspace`).
    Workspace,
    /// Конкретный пакет целиком (`-p <package>`).
    Package { package: String },
    /// Конкретный бинарник пакета (`-p <package> --bin <name>`).
    Bin { package: String, name: String },
    /// Библиотека пакета (`-p <package> --lib`).
    Lib { package: String },
}

/// Категорию kind-массива из `cargo metadata` в [`TargetKind`].
fn kind_from_strings(kinds: &[String]) -> TargetKind {
    for k in kinds {
        match k.as_str() {
            "bin" => return TargetKind::Bin,
            "lib" => return TargetKind::Lib,
            "example" => return TargetKind::Example,
            "test" => return TargetKind::Test,
            "bench" => return TargetKind::Bench,
            other => return TargetKind::Other(other.to_string()),
        }
    }
    TargetKind::Other(String::new())
}

/// Разобрать JSON-вывод `cargo metadata --format-version 1 --no-deps`.
pub fn parse_metadata(text: &str) -> Option<CargoWorkspace> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let packages_value = value.get("packages")?.as_array()?;
    let mut packages: Vec<CargoPackage> = Vec::new();
    for pkg in packages_value {
        let name = pkg.get("name")?.as_str()?.to_string();
        let mut targets: Vec<CargoTarget> = Vec::new();
        if let Some(targets_value) = pkg.get("targets").and_then(|t| t.as_array()) {
            for t in targets_value {
                let t_name = t.get("name")?.as_str()?.to_string();
                let kind_strings: Vec<String> = t
                    .get("kind")
                    .and_then(|k| k.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|k| k.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                targets.push(CargoTarget {
                    name: t_name,
                    kind: kind_from_strings(&kind_strings),
                });
            }
        }
        packages.push(CargoPackage { name, targets });
    }
    // Корень workspace: prefer metadata `workspace_root`, иначе — переданный.
    let root = value
        .get("workspace_root")
        .and_then(|r| r.as_str())
        .map(PathBuf::from);
    Some(CargoWorkspace {
        root: root?,
        packages,
    })
}

/// Первая смысловая строка stderr с сообщением об ошибке.
fn first_error_line(stderr: &str) -> Option<String> {
    stderr.lines().find_map(|l| {
        let t = l.trim();
        if t.starts_with("error") || t.starts_with("warning") {
            Some(t.to_string())
        } else {
            None
        }
    })
}

/// Определить Cargo-workspace в каталоге `root`.
///
/// Запускает `cargo metadata --format-version 1 --no-deps` (без shell,
/// отдельные аргументы, явный cwd) и разбирает JSON-вывод. При
/// ошибках возвращает понятное сообщение — без предположений.
pub fn discover_workspace(root: &Path) -> Result<CargoWorkspace, String> {
    if !root.join("Cargo.toml").is_file() {
        return Err(format!(
            "В каталоге {} нет Cargo.toml — это не Cargo-проект",
            root.display()
        ));
    }
    let output = std::process::Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cargo недоступен или не запущен: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = first_error_line(&stderr)
            .unwrap_or_else(|| "cargo metadata завершился с ошибкой".to_string());
        return Err(format!("cargo metadata: {msg}"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_metadata(&text).ok_or_else(|| "Не удалось разобрать вывод cargo metadata".to_string())
}

/// Аргументы выбора цели (`--workspace` / `-p` / `--bin` / `--lib`).
fn scope_args(selection: &CargoSelection) -> Vec<String> {
    match selection {
        CargoSelection::Workspace => vec!["--workspace".to_string()],
        CargoSelection::Package { package } => {
            vec!["-p".to_string(), package.clone()]
        }
        CargoSelection::Bin { package, name } => vec![
            "-p".to_string(),
            package.clone(),
            "--bin".to_string(),
            name.clone(),
        ],
        CargoSelection::Lib { package } => {
            vec!["-p".to_string(), package.clone(), "--lib".to_string()]
        }
    }
}

/// Построить аргументы Cargo для действия.
///
/// Профиль (`--profile Debug|Release`) применяется к сборке, тестам и
/// запуску; Проверка (`cargo check`) и Очистка (`cargo clean`) идут без
/// профиля — так же, как у самой Cargo.
pub fn build_args(
    action: CargoAction,
    profile: &str,
    selection: &CargoSelection,
) -> Vec<String> {
    let mut args = match action {
        CargoAction::Build => vec!["build".to_string(), "--profile".to_string(), profile.to_string()],
        CargoAction::Check => vec!["check".to_string()],
        CargoAction::Test => {
            vec!["test".to_string(), "--profile".to_string(), profile.to_string()]
        }
        CargoAction::Run => {
            vec!["run".to_string(), "--profile".to_string(), profile.to_string()]
        }
        CargoAction::Clean => vec!["clean".to_string()],
    };
    args.extend(scope_args(selection));
    args
}

/// Кателерия каталога сборки workspace (`<root>/target`).
pub fn target_dir(root: &Path) -> PathBuf {
    root.join("target")
}

/// Проверить, существует ли выбор цели в workspace.
pub fn selection_valid(selection: &CargoSelection, ws: &CargoWorkspace) -> bool {
    match selection {
        CargoSelection::Workspace => true,
        CargoSelection::Package { package } => {
            ws.packages.iter().any(|p| &p.name == package)
        }
        CargoSelection::Bin { package, name } => ws.packages.iter().any(|p| {
            &p.name == package
                && p.targets
                    .iter()
                    .any(|t| &t.name == name && t.kind == TargetKind::Bin)
        }),
        CargoSelection::Lib { package } => ws.packages.iter().any(|p| {
            &p.name == package && p.targets.iter().any(|t| t.kind == TargetKind::Lib)
        }),
    }
}

/// Восстановить выбор цели из сохранённых настроек.
///
/// Если сохранённые значения больше не валидны для workspace (пакет или
/// цель исчезли) — возвращается workspace: никогда не угадываем.
pub fn selection_from(
    package: &Option<String>,
    bin: &Option<String>,
    lib: bool,
    ws: &CargoWorkspace,
) -> CargoSelection {
    match (package, bin, lib) {
        (None, _, _) => CargoSelection::Workspace,
        (Some(p), None, false) => {
            if ws.packages.iter().any(|pk| &pk.name == p) {
                CargoSelection::Package { package: p.clone() }
            } else {
                CargoSelection::Workspace
            }
        }
        (Some(p), Some(b), _) => {
            if ws.packages.iter().any(|pk| {
                &pk.name == p
                    && pk.targets
                        .iter()
                        .any(|t| &t.name == b && t.kind == TargetKind::Bin)
            }) {
                CargoSelection::Bin {
                    package: p.clone(),
                    name: b.clone(),
                }
            } else {
                CargoSelection::Workspace
            }
        }
        (Some(p), None, true) => {
            if ws.packages.iter().any(|pk| {
                &pk.name == p && pk.targets.iter().any(|t| t.kind == TargetKind::Lib)
            }) {
                CargoSelection::Lib { package: p.clone() }
            } else {
                CargoSelection::Workspace
            }
        }
    }
}

/// Чёткая подпись выбранной цели (для статуса и диалогов).
pub fn selection_label(selection: &CargoSelection) -> String {
    match selection {
        CargoSelection::Workspace => "Весь workspace (--workspace)".to_string(),
        CargoSelection::Package { package } => format!("Пакет: {package}"),
        CargoSelection::Bin { package, name } => format!("Бинарник: {package}/{name}"),
        CargoSelection::Lib { package } => format!("Библиотека: {package} (--lib)"),
    }
}

/// Разобрать вывод Cargo и извлечь пути к артефактам.
///
/// Поддерживаются форматы:
/// - JSON-сообщения (`--message-format=json-render-diagnostics`):
///   `compiler-artifact` со значением `executable`;
/// - plain-вывод `Running \`<path>\`` (`cargo run`);
/// - plain-вывод `Executable: <path>`.
///
/// Пути могут быть абсолютными (JSON) или относительными (plain —
/// относительно корня workspace).
pub fn parse_artifacts(output: &str) -> Vec<PathBuf> {
    let mut artifacts: Vec<PathBuf> = Vec::new();
    for raw in output.lines() {
        let line = raw.trim();
        if line.starts_with('{') {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                if v.get("reason").and_then(|r| r.as_str()) == Some("compiler-artifact") {
                    if let Some(exe) = v.get("executable").and_then(|e| e.as_str()) {
                        if !exe.is_empty() {
                            artifacts.push(PathBuf::from(exe));
                        }
                    }
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("Running `") {
            if let Some(end) = rest.find('`') {
                artifacts.push(PathBuf::from(&rest[..end]));
            }
        }
        if let Some(rest) = line.strip_prefix("Executable: ") {
            artifacts.push(PathBuf::from(rest.trim()));
        }
    }
    artifacts
}

/// Выбрать артефакт для запуска.
///
/// При наличии имени бинарной цели — выбирается артефакт с таким
/// именем файла (без расширения); иначе — первый найденный путь.
/// Относительные пути приводятся к абсолютным относительно `root`.
pub fn select_artifact(artifacts: &[PathBuf], bin_name: &str, root: &Path) -> Option<PathBuf> {
    let normalized: Vec<PathBuf> = artifacts
        .iter()
        .map(|p| {
            if p.is_absolute() {
                p.clone()
            } else {
                root.join(p)
            }
        })
        .collect();
    if !bin_name.is_empty() {
        if let Some(p) = normalized
            .iter()
            .find(|p| p.file_stem().map(|s| s == bin_name).unwrap_or(false))
        {
            return Some(p.clone());
        }
    }
    normalized.into_iter().next()
}

/// Разобрать строку аргументов запуска на отдельные аргументы.
///
/// Поддерживаются кавычки `'...'` и `"..."` (кавычки снимаются, пробелы
/// внутри них — часть аргумента). Без shell: разбор делается вручную.
pub fn split_run_args(s: &str) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    for ch in s.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                    has = true;
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    has = true;
                } else if ch.is_whitespace() {
                    if has {
                        args.push(std::mem::take(&mut cur));
                        has = false;
                    }
                } else {
                    cur.push(ch);
                    has = true;
                }
            }
        }
    }
    if has {
        args.push(cur);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    // -------------------------------------------------------------
    // Разбор metadata
    // -------------------------------------------------------------

    #[test]
    fn test_parse_metadata_workspace() {
        let json = r#"{
            "packages": [
                {
                    "name": "app",
                    "targets": [
                        {"name": "app", "kind": ["bin"]},
                        {"name": "app", "kind": ["lib"]}
                    ]
                },
                {
                    "name": "lib1",
                    "targets": [{"name": "lib1", "kind": ["lib"]}]
                }
            ],
            "workspace_root": "/tmp/ws"
        }"#;
        let ws = parse_metadata(json).expect("metadata должен разобраться");
        assert_eq!(ws.root, PathBuf::from("/tmp/ws"));
        assert_eq!(ws.packages.len(), 2);
        assert_eq!(ws.packages[0].name, "app");
        assert_eq!(ws.packages[0].targets.len(), 2);
        assert_eq!(ws.packages[0].targets[0].kind, TargetKind::Bin);
        assert_eq!(ws.packages[0].targets[1].kind, TargetKind::Lib);
        assert_eq!(ws.packages[1].name, "lib1");
    }

    #[test]
    fn test_parse_metadata_invalid() {
        assert!(parse_metadata("not json").is_none());
        assert!(parse_metadata("{}").is_none());
        assert!(parse_metadata(r#"{"packages": []}"#).is_none());
    }

    #[test]
    fn test_parse_metadata_other_kind() {
        let json = r#"{
            "packages": [{"name": "p", "targets": [{"name": "t", "kind": ["custom-build"]}]}],
            "workspace_root": "/x"
        }"#;
        let ws = parse_metadata(json).unwrap();
        assert_eq!(
            ws.packages[0].targets[0].kind,
            TargetKind::Other("custom-build".to_string())
        );
    }

    // -------------------------------------------------------------
    // Построение аргументов
    // -------------------------------------------------------------

    #[test]
    fn test_build_args_workspace_debug() {
        let args = build_args(CargoAction::Build, "Debug", &CargoSelection::Workspace);
        assert_eq!(
            args,
            vec!["build", "--profile", "Debug", "--workspace"]
        );
    }

    #[test]
    fn test_build_args_workspace_release() {
        let args = build_args(CargoAction::Build, "Release", &CargoSelection::Workspace);
        assert_eq!(
            args,
            vec!["build", "--profile", "Release", "--workspace"]
        );
    }

    #[test]
    fn test_build_args_package_bin() {
        let sel = CargoSelection::Bin {
            package: "app".to_string(),
            name: "app".to_string(),
        };
        let args = build_args(CargoAction::Build, "Debug", &sel);
        assert_eq!(
            args,
            vec!["build", "--profile", "Debug", "-p", "app", "--bin", "app"]
        );
    }

    #[test]
    fn test_build_args_package_lib() {
        let sel = CargoSelection::Lib {
            package: "core".to_string(),
        };
        let args = build_args(CargoAction::Build, "Debug", &sel);
        assert_eq!(
            args,
            vec!["build", "--profile", "Debug", "-p", "core", "--lib"]
        );
    }

    #[test]
    fn test_build_args_package_only() {
        let sel = CargoSelection::Package {
            package: "core".to_string(),
        };
        let args = build_args(CargoAction::Build, "Debug", &sel);
        assert_eq!(args, vec!["build", "--profile", "Debug", "-p", "core"]);
    }

    #[test]
    fn test_check_args_no_profile() {
        let args = build_args(CargoAction::Check, "Debug", &CargoSelection::Workspace);
        assert_eq!(args, vec!["check", "--workspace"]);
    }

    #[test]
    fn test_test_args_with_profile() {
        let args = build_args(CargoAction::Test, "Release", &CargoSelection::Workspace);
        assert_eq!(
            args,
            vec!["test", "--profile", "Release", "--workspace"]
        );
    }

    #[test]
    fn test_run_args_with_profile() {
        let sel = CargoSelection::Bin {
            package: "app".to_string(),
            name: "app".to_string(),
        };
        let args = build_args(CargoAction::Run, "Debug", &sel);
        assert_eq!(
            args,
            vec!["run", "--profile", "Debug", "-p", "app", "--bin", "app"]
        );
    }

    #[test]
    fn test_clean_args_package() {
        let sel = CargoSelection::Package {
            package: "app".to_string(),
        };
        let args = build_args(CargoAction::Clean, "Debug", &sel);
        assert_eq!(args, vec!["clean", "-p", "app"]);
    }

    // -------------------------------------------------------------
    // Валидность и восстановление выбора цели
    // -------------------------------------------------------------

    fn sample_ws() -> CargoWorkspace {
        CargoWorkspace {
            root: PathBuf::from("/ws"),
            packages: vec![
                CargoPackage {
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
                },
                CargoPackage {
                    name: "core".to_string(),
                    targets: vec![CargoTarget {
                        name: "core".to_string(),
                        kind: TargetKind::Lib,
                    }],
                },
            ],
        }
    }

    #[test]
    fn test_selection_valid() {
        let ws = sample_ws();
        assert!(selection_valid(&CargoSelection::Workspace, &ws));
        assert!(selection_valid(
            &CargoSelection::Package {
                package: "app".to_string()
            },
            &ws
        ));
        assert!(selection_valid(
            &CargoSelection::Bin {
                package: "app".to_string(),
                name: "app".to_string()
            },
            &ws
        ));
        assert!(selection_valid(
            &CargoSelection::Lib {
                package: "core".to_string()
            },
            &ws
        ));
        assert!(!selection_valid(
            &CargoSelection::Package {
                package: "ghost".to_string()
            },
            &ws
        ));
        assert!(!selection_valid(
            &CargoSelection::Bin {
                package: "app".to_string(),
                name: "missing".to_string()
            },
            &ws
        ));
        assert!(!selection_valid(
            &CargoSelection::Lib {
                package: "app-no-lib".to_string()
            },
            &ws
        ));
    }

    #[test]
    fn test_selection_from_settings_defaults_to_workspace() {
        let ws = sample_ws();
        assert_eq!(
            selection_from(&None, &None, false, &ws),
            CargoSelection::Workspace
        );
    }

    #[test]
    fn test_selection_from_settings_package() {
        let ws = sample_ws();
        let sel = selection_from(
            &Some("core".to_string()),
            &None,
            false,
            &ws,
        );
        assert_eq!(
            sel,
            CargoSelection::Package {
                package: "core".to_string()
            }
        );
    }

    #[test]
    fn test_selection_from_settings_bin() {
        let ws = sample_ws();
        let sel = selection_from(
            &Some("app".to_string()),
            &Some("app".to_string()),
            false,
            &ws,
        );
        assert_eq!(
            sel,
            CargoSelection::Bin {
                package: "app".to_string(),
                name: "app".to_string()
            }
        );
    }

    #[test]
    fn test_selection_from_settings_lib() {
        let ws = sample_ws();
        let sel = selection_from(&Some("app".to_string()), &None, true, &ws);
        assert_eq!(
            sel,
            CargoSelection::Lib {
                package: "app".to_string()
            }
        );
    }

    #[test]
    fn test_selection_from_settings_stale_falls_back_to_workspace() {
        let ws = sample_ws();
        // Уставший пакет — не угадываем, возвращаем workspace.
        let sel = selection_from(
            &Some("ghost".to_string()),
            &Some("ghost".to_string()),
            false,
            &ws,
        );
        assert_eq!(sel, CargoSelection::Workspace);
        // Уставший бинарник — workspace.
        let sel = selection_from(
            &Some("app".to_string()),
            &Some("missing".to_string()),
            false,
            &ws,
        );
        assert_eq!(sel, CargoSelection::Workspace);
        // Библиотека у несуществующего пакета — workspace (не угадываем).
        let sel = selection_from(&Some("ghost".to_string()), &None, true, &ws);
        assert_eq!(sel, CargoSelection::Workspace);
    }

    #[test]
    fn test_selection_label() {
        assert_eq!(
            selection_label(&CargoSelection::Workspace),
            "Весь workspace (--workspace)"
        );
        assert_eq!(
            selection_label(&CargoSelection::Package {
                package: "app".to_string()
            }),
            "Пакет: app"
        );
        assert_eq!(
            selection_label(&CargoSelection::Bin {
                package: "app".to_string(),
                name: "app".to_string()
            }),
            "Бинарник: app/app"
        );
        assert_eq!(
            selection_label(&CargoSelection::Lib {
                package: "core".to_string()
            }),
            "Библиотека: core (--lib)"
        );
    }

    // -------------------------------------------------------------
    // Разбор артефактов
    // -------------------------------------------------------------

    #[test]
    fn test_parse_artifacts_json() {
        let out = r#"{"reason":"compiler-artifact","executable":"/ws/target/debug/app"}
{"reason":"build-finished","success":true}"#;
        let arts = parse_artifacts(out);
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0], PathBuf::from("/ws/target/debug/app"));
    }

    #[test]
    fn test_parse_artifacts_json_empty_executable() {
        let out = r#"{"reason":"compiler-artifact","executable":null}"#;
        assert!(parse_artifacts(out).is_empty());
    }

    #[test]
    fn test_parse_artifacts_plain_running() {
        let out = "    Finished dev [unoptimized + debuginfo] target(s)\n     Running `target/debug/app`\n";
        let arts = parse_artifacts(out);
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0], PathBuf::from("target/debug/app"));
    }

    #[test]
    fn test_parse_artifacts_plain_executable() {
        let out = "   Compiling app\n    Executable: /ws/target/debug/app\n";
        let arts = parse_artifacts(out);
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0], PathBuf::from("/ws/target/debug/app"));
    }

    #[test]
    fn test_parse_artifacts_none() {
        let out = "   Compiling app v0.1.0\n    Finished dev target(s)\n";
        assert!(parse_artifacts(out).is_empty());
    }

    #[test]
    fn test_select_artifact_prefers_bin_name() {
        let arts = vec![
            PathBuf::from("/ws/target/debug/other"),
            PathBuf::from("/ws/target/debug/app"),
        ];
        let selected = select_artifact(&arts, "app", Path::new("/ws"))
            .expect("артефакт должен быть найден");
        assert_eq!(selected, PathBuf::from("/ws/target/debug/app"));
    }

    #[test]
    fn test_select_artifact_relative_to_root() {
        let arts = vec![PathBuf::from("target/debug/app")];
        let selected = select_artifact(&arts, "app", Path::new("/ws"))
            .expect("артефакт должен быть найден");
        assert_eq!(selected, PathBuf::from("/ws/target/debug/app"));
    }

    #[test]
    fn test_select_artifact_first_without_name() {
        let arts = vec![
            PathBuf::from("/ws/target/debug/first"),
            PathBuf::from("/ws/target/debug/second"),
        ];
        let selected = select_artifact(&arts, "", Path::new("/ws"))
            .expect("артефакт должен быть найден");
        assert_eq!(selected, PathBuf::from("/ws/target/debug/first"));
    }

    // -------------------------------------------------------------
    // Разбор аргументов запуска
    // -------------------------------------------------------------

    #[test]
    fn test_split_run_args_simple() {
        assert_eq!(
            split_run_args("--flag value"),
            vec!["--flag".to_string(), "value".to_string()]
        );
    }

    #[test]
    fn test_split_run_args_empty() {
        assert!(split_run_args("").is_empty());
        assert!(split_run_args("   ").is_empty());
    }

    #[test]
    fn test_split_run_args_quotes() {
        assert_eq!(
            split_run_args("a \"b c\" d"),
            vec!["a".to_string(), "b c".to_string(), "d".to_string()]
        );
        assert_eq!(
            split_run_args("a 'b c' d"),
            vec!["a".to_string(), "b c".to_string(), "d".to_string()]
        );
    }

    #[test]
    fn test_split_run_args_trailing_space() {
        assert_eq!(
            split_run_args("--x "),
            vec!["--x".to_string()]
        );
    }

    // -------------------------------------------------------------
    // Дополнительно
    // -------------------------------------------------------------

    #[test]
    fn test_target_dir() {
        assert_eq!(
            target_dir(Path::new("/ws")),
            PathBuf::from("/ws/target")
        );
    }

    #[test]
    fn test_discover_workspace_without_cargo_toml() {
        let dir = std::env::temp_dir().join(format!("ruststudio-cargo-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let err = discover_workspace(&dir).expect_err("ожидается ошибка");
        assert!(err.contains("Cargo.toml"), "ошибка: {err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_discover_workspace_local_project() {
        // Тест требует реального cargo — в окружении без cargo пропускается.
        if std::process::Command::new("cargo")
            .arg("--version")
            .spawn()
            .is_err()
        {
            eprintln!("cargo недоступен — тест discovery пропущен");
            return;
        }
        let dir = std::env::temp_dir().join(format!("ruststudio-cargo-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo_crate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        // `cargo metadata` запускается в параллель с самой сборкой `cargo test`,
        // поэтому может прерваться на кратковременный сбой (захват registry-
        // лока/сети). Чтобы тест не был фейклесным, делаем несколько попыток.
        let ws = discover_workspace(&dir)
            .or_else(|_| {
                std::thread::sleep(std::time::Duration::from_millis(500));
                discover_workspace(&dir)
            })
            .or_else(|_| {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                discover_workspace(&dir)
            })
            .expect("workspace должен определиться");
        assert_eq!(ws.root, dir);
        assert_eq!(ws.packages.len(), 1);
        assert_eq!(ws.packages[0].name, "demo_crate");
        let kinds: Vec<TargetKind> = ws.packages[0]
            .targets
            .iter()
            .map(|t| t.kind.clone())
            .collect();
        assert!(kinds.contains(&TargetKind::Bin), "ожидается bin-цель");
        assert!(kinds.contains(&TargetKind::Lib), "ожидается lib-цель");
        std::fs::remove_dir_all(&dir).ok();
    }
}
