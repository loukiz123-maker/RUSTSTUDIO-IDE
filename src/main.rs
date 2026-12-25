//! Точка входа в RustStudio — нативная десктопная IDE на Rust.
//!
//! Принимает параметры: `--dir <каталог>` (корень проекта) и список файлов
//! для открытия. Запускает приложение через eframe с glow-реализацией.

// Логические модули представляют полноценный API (поиск, редактирование,
// отладка), часть методов которых используется тестами и подключается в UI
// по мере освоения — поэтому dead_code разрешён на уровне crate.
#![allow(dead_code)]

mod app;
mod cargo_build;
mod diagnostics;
mod debugger;
mod document;
mod editor;
mod filetree;
mod git_status;
mod lsp;
mod panels;
mod pdb;
mod pyintel;
mod syntax;
mod syntect_hl;
mod theme;
mod terminal;
mod terminal_pty;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use eframe::egui;

use app::RustStudioApp;

/// Разбор аргументов командной строки.
struct Args {
    dir: PathBuf,
    files: Vec<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut dir: Option<PathBuf> = None;
    let mut files: Vec<PathBuf> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--dir" {
            match args.next() {
                Some(d) => dir = Some(PathBuf::from(d)),
                None => return Err("--dir требует значение".to_string()),
            }
        } else if arg.starts_with("--dir=") {
            dir = Some(PathBuf::from(arg["--dir=".len()..].to_string()));
        } else if arg == "--help" || arg == "-h" {
            print_help();
            std::process::exit(0);
        } else {
            // Прерываем перебор — всё оставшееся считаем файлами.
            files.push(PathBuf::from(arg));
            files.extend(args.map(PathBuf::from));
            break;
        }
    }
    let dir = dir.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    Ok(Args { dir, files })
}

fn print_help() {
    println!("RustStudio — нативная десктопная IDE на Rust");
    println!();
    println!("Использование:");
    println!("  ruststudio [--dir <каталог>] [файл ...]");
    println!();
    println!("Параметры:");
    println!("  --dir <каталог>   Корневой каталог проекта (по умолчанию — CWD)");
    println!("  файл ...          Файлы, открываемые при запуске");
    println!("  -h, --help        Показать справку");
}

fn main() -> eframe::Result<()> {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Ошибка: {e}");
            print_help();
            std::process::exit(1);
        }
    };

    // Настройки окна.
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustStudio")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "RustStudio",
        native_options,
        Box::new(move |_cc| Ok(Box::new(RustStudioApp::new(args.dir, args.files)))),
    )
}
