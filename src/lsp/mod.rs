//! Этап 2 roadmap: клиент языковых серверов (LSP).
//!
//! Реализует JSON-RPC-клиент по stdio для внешних языковых серверов
//! (rust-analyzer для Rust, pyright / python-lsp-server для Python).
//!
//! Архитектура:
//! - [`JsonRpcClient`] — минимальный JSON-RPC-клиент: framing по
//!   `Content-Length`, отправка запросов с id и чтение ответов/
//!   уведомлений от сервера.
//! - [`LanguageServer`] — запуск сервера как внешнего процесса
//!   (tokio), handshake (`initialize`/`initialized`/`shutdown`),
//!   управление документами (`didOpen`/`didChange`/`didClose`) и
//!   запрос автодополнения (`textDocument/completion`).
//!
//! Сервер запускается лениво: при первом открытии файла языка
//! (`.rs` → rust-analyzer, `.py` → pyright) и остаётся работать до
//! завершения работы IDE (или явного останова).

mod client;
mod server;

pub use client::{JsonRpcClient, RpcMessage, RpcRequest, RpcResponse};
pub use server::{CompletionItem, LanguageServer, LspDiagnostic, LspStatus, ServerKind};

use std::path::Path;

/// Определить тип языкового сервера по расширению файла.
///
/// Поддерживаются языки этапа: Rust (`.rs`) и Python (`.py`).
pub fn server_kind_for_path(path: &Path) -> Option<ServerKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(ServerKind::RustAnalyzer),
        "py" => Some(ServerKind::Python),
        _ => None,
    }
}

/// Преобразовать путь к файлу в `file://` URI (как ожидает LSP).
pub fn path_to_uri(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut uri = String::from("file://");
    for seg in abs.components() {
        use std::path::Component;
        match seg {
            Component::RootDir => uri.push('/'),
            Component::CurDir => {}
            Component::ParentDir => uri.push_str("../"),
            // Катательственные префиксы (например, `\\?\` на Windows) —
            // rare на Linux; пропускаем (нулевой вклад в URI).
            Component::Prefix(_) => {}
            Component::Normal(s) => {
                for &byte in s.as_encoded_bytes() {
                    match byte {
                        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.'
                        | b'~' => uri.push(byte as char),
                        b'/' => uri.push('/'),
                        _ => uri.push_str(&format!("%{byte:02X}")),
                    }
                }
                uri.push('/');
            }
        }
    }
    // Убрать завершающий слэш (последний компонент — файл, не каталог).
    if uri.ends_with('/') && !uri.ends_with("://") {
        uri.pop();
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_server_kind_rust() {
        assert_eq!(
            server_kind_for_path(Path::new("src/main.rs")),
            Some(ServerKind::RustAnalyzer)
        );
    }

    #[test]
    fn test_server_kind_python() {
        assert_eq!(
            server_kind_for_path(Path::new("script.py")),
            Some(ServerKind::Python)
        );
    }

    #[test]
    fn test_server_kind_unknown() {
        assert_eq!(server_kind_for_path(Path::new("readme.md")), None);
        assert_eq!(server_kind_for_path(Path::new("noext")), None);
    }

    #[test]
    fn test_path_to_uri_absolute() {
        let uri = path_to_uri(Path::new("/tmp/test.rs"));
        assert_eq!(uri, "file:///tmp/test.rs");
    }

    #[test]
    fn test_path_to_uri_encodes_spaces() {
        let uri = path_to_uri(Path::new("/tmp/my file.rs"));
        assert_eq!(uri, "file:///tmp/my%20file.rs");
    }
}
