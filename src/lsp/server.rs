//! Управление языковым сервером (LSP): запуск процесса, handshake,
//! синхронизация документов и запрос автодополнения.
//!
//! Поддерживаемые серверы этапа:
//! - [`ServerKind::RustAnalyzer`] — `rust-analyzer` (Rust, `.rs`);
//! - [`ServerKind::Python`] — `pyright` (фаворит) или
//!   `python-lsp-server` (`pylsp`) как запасной вариант (Python, `.py`).
//!
//! Сервер запускается лениво при первом обращении и работает до
//! завершения работы IDE (или явного останова [`LanguageServer::stop`]).
//!
//! `LanguageServer` имеет внутреннюю блокировку (`tokio::sync::Mutex`),
//! поэтому его можно раздавать в задачи как `Arc<LanguageServer>` и
//! вызывать async-методы без внешнего mutex'а.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::client::{JsonRpcClient, RpcResponse};

/// Тип языкового сервера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServerKind {
    /// rust-analyzer для файлов Rust.
    RustAnalyzer,
    /// pyright / python-lsp-server для файлов Python.
    Python,
}

impl ServerKind {
    /// Название сервера для статус-бара.
    pub fn label(self) -> &'static str {
        match self {
            ServerKind::RustAnalyzer => "rust-analyzer",
            ServerKind::Python => "pyright",
        }
    }

    /// Языковой id для LSP-событий (`languageId`).
    pub fn language_id(self) -> &'static str {
        match self {
            ServerKind::RustAnalyzer => "rust",
            ServerKind::Python => "python",
        }
    }

    /// Кандидаты команд для запуска (в порядке предпочтения).
    fn command_candidates(self) -> Vec<(String, Vec<String>)> {
        match self {
            ServerKind::RustAnalyzer => vec![("rust-analyzer".to_string(), Vec::new())],
            ServerKind::Python => vec![
                ("pyright".to_string(), Vec::new()),
                ("pylsp".to_string(), Vec::new()),
            ],
        }
    }

    /// Определить сервер по пути файла.
    pub fn from_path(path: &Path) -> Option<ServerKind> {
        super::server_kind_for_path(path)
    }
}

/// Состояние языкового сервера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspStatus {
    /// Сервер ещё не запущен.
    Idle,
    /// Процесс запускается / выполняется handshake.
    Starting,
    /// Сервер готов к работе.
    Ready,
    /// Ошибка при запуске или в работе.
    Error(String),
}

/// Диагностика, полученная от сервера (`textDocument/publishDiagnostics`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDiagnostic {
    /// Начинается с 1.
    pub line: usize,
    /// Начинается с 1.
    pub column: usize,
    /// Текст сообщения.
    pub message: String,
    /// Серьезность (`error`, `warning`, ...).
    pub severity: String,
}

/// Внутреннее состояние сервера (под защитой внутреннего mutex'а).
struct ServerState {
    client: Option<JsonRpcClient>,
    status: LspStatus,
    /// Версии документов по URI (для `didChange`).
    versions: std::collections::HashMap<String, i64>,
}

/// Обёртка над работающим языковым сервером.
///
/// Объект безопасен для передачи в задачи (`Arc<LanguageServer>`);
/// все async-методы берут внутреннюю блокировку.
pub struct LanguageServer {
    kind: ServerKind,
    state: tokio::sync::Mutex<ServerState>,
}

impl LanguageServer {
    /// Создать обёртку в состоянии `Idle` (сервер ещё не запущен).
    pub fn new(kind: ServerKind) -> Arc<Self> {
        Arc::new(LanguageServer {
            kind,
            state: tokio::sync::Mutex::new(ServerState {
                client: None,
                status: LspStatus::Idle,
                versions: std::collections::HashMap::new(),
            }),
        })
    }

    /// Тип сервера.
    pub fn kind(&self) -> ServerKind {
        self.kind
    }

    /// Запустить сервер (если ещё не запущен) и выполнить handshake.
    ///
    /// Пробует кандидаты команд по порядку; первый успешный запуск
    /// фиксируется. При ошибке запуска состояние — `Error`.
    pub async fn start(&self) -> Result<(), String> {
        let mut state = self.state.lock().await;
        if matches!(state.status, LspStatus::Ready) {
            return Ok(());
        }
        state.status = LspStatus::Starting;
        let mut last_err = String::new();
        for (program, args) in self.kind.command_candidates() {
            match JsonRpcClient::spawn(&program, &args) {
                Ok(mut client) => {
                    // Handshake: initialize → initialized.
                    let init_params = json!({
                        "processId": std::process::id(),
                        "rootUri": null,
                        "capabilities": {
                            "textDocument": {
                                "completion": {
                                    "completionItem": {
                                        "snippetSupport": false,
                                        "insertTextMode": "asIs"
                                    }
                                },
                                "publishDiagnostics": { "relatedInformation": true }
                            }
                        }
                    });
                    let (_, rx) = client
                        .send_request("initialize", init_params)
                        .await
                        .map_err(|e| e.to_string())?;
                    let resp = rx
                        .await
                        .map_err(|_| "сервер не ответил на initialize".to_string())?;
                    if resp.error.is_some() {
                        last_err = format!("initialize: {:?}", resp.error);
                        let _ = client.stop().await;
                        continue;
                    }
                    client
                        .send_notification("initialized", json!({}))
                        .await
                        .map_err(|e| e.to_string())?;
                    state.client = Some(client);
                    state.status = LspStatus::Ready;
                    return Ok(());
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }
        state.status = LspStatus::Error(last_err.clone());
        Err(last_err)
    }

    /// Уведомить сервер об открытии документа (`didOpen`).
    pub async fn did_open(&self, uri: &str, language_id: &str, text: &str) -> Result<(), String> {
        let mut state = self.state.lock().await;
        // Разделить guard — чтобы `client` (поле `client`) и `versions`
        // (поле `versions`) заимствовались независимо (disjoint fields).
        let state = &mut *state;
        let client = state.client.as_mut().ok_or("сервер не запущен")?;
        let version: i64 = 1;
        state.versions.insert(uri.to_string(), version);
        client
            .send_notification(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id,
                        "version": version,
                        "text": text
                    }
                }),
            )
            .await
            .map_err(|e| e.to_string())
    }

    /// Уведомить сервер об изменении документа (`didChange`, полный текст).
    pub async fn did_change(&self, uri: &str, text: &str) -> Result<(), String> {
        let mut state = self.state.lock().await;
        let state = &mut *state;
        let client = state.client.as_mut().ok_or("сервер не запущен")?;
        let version = state.versions.entry(uri.to_string()).or_insert(1i64);
        *version += 1;
        client
            .send_notification(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": *version },
                    "contentChanges": [{ "text": text }]
                }),
            )
            .await
            .map_err(|e| e.to_string())
    }

    /// Уведомить сервер об закрытии документа (`didClose`).
    pub async fn did_close(&self, uri: &str) -> Result<(), String> {
        let mut state = self.state.lock().await;
        let state = &mut *state;
        let client = state.client.as_mut().ok_or("сервер не запущен")?;
        client
            .send_notification(
                "textDocument/didClose",
                json!({ "textDocument": { "uri": uri } }),
            )
            .await
            .map_err(|e| e.to_string())?;
        state.versions.remove(uri);
        Ok(())
    }

    /// Запросить автодополнение в позиции документа.
    ///
    /// `line`/`character` — 0-based (как в LSP). Возвращает список
    /// `CompletionItem` (label + detail) или ошибку.
    pub async fn completion(
        &self,
        uri: &str,
        line: u32,
        character: u32,
    ) -> Result<Vec<CompletionItem>, String> {
        let mut state = self.state.lock().await;
        let client = state.client.as_mut().ok_or("сервер не запущен")?;
        let params = json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        });
        let (_, rx) = client
            .send_request("textDocument/completion", params)
            .await
            .map_err(|e| e.to_string())?;
        let resp = rx
            .await
            .map_err(|_| "сервер не ответил на completion".to_string())?;
        if let Some(err) = resp.error {
            return Err(format!("completion: {err}"));
        }
        parse_completion_response(resp.result)
    }

    /// Прочитать уведомления сервера (диагностики и т.д.).
    ///
    /// Возвращает список диагнозов из `textDocument/publishDiagnostics`
    /// (или пусто, если уведомлений нет). Неблокирующий опрос — если
    /// внутренняя блокировка занята (сервер обрабатывает запрос),
    /// возвращается пусто, чтобы не блокировать UI.
    pub async fn take_diagnostics(&self) -> Vec<LspDiagnostic> {
        let mut state = match self.state.try_lock() {
            Some(s) => s,
            None => return Vec::new(),
        };
        let mut out = Vec::new();
        let Some(client) = state.client.as_mut() else {
            return out;
        };
        while let Some(msg) = client.try_next_notification() {
            if msg.method.as_deref() == Some("textDocument/publishDiagnostics") {
                if let Some(params) = msg.params {
                    if let Some(diags) = params.get("diagnostics").and_then(|v| v.as_array()) {
                        for d in diags {
                            let range = d.get("range").cloned().unwrap_or(json!({}));
                            let line = range
                                .get("start")
                                .and_then(|r| r.get("line"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as usize;
                            let column = range
                                .get("start")
                                .and_then(|r| r.get("character"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as usize;
                            out.push(LspDiagnostic {
                                line: line + 1,
                                column: column + 1,
                                message: d
                                    .get("message")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("диагностика")
                                    .to_string(),
                                severity: d
                                    .get("severity")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("information")
                                    .to_string(),
                            });
                        }
                    }
                }
            }
        }
        out
    }

    /// Текущее состояние сервера (неблокирующий опрос — если внутренняя
    /// блокировка занята, возвращается текущее состояние без ожидания).
    pub async fn status(&self) -> LspStatus {
        match self.state.try_lock() {
            Some(state) => state.status.clone(),
            None => LspStatus::Starting,
        }
    }

    /// Остановить сервер (завершить процесс и сбросить состояние).
    pub async fn stop(&self) {
        let mut state = self.state.lock().await;
        if let Some(mut client) = state.client.take() {
            let _ = client.send_request("shutdown", json!({})).await;
            let _ = client.send_notification("exit", json!({})).await;
            let _ = client.stop().await;
        }
        state.status = LspStatus::Idle;
        state.versions.clear();
    }
}

/// Один элемент автодополнения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    /// Подпись (имя символа).
    pub label: String,
    /// Доп. информация (тип, детали).
    pub detail: Option<String>,
}

/// Разобрать ответ на `textDocument/completion`.
///
/// Ответ может быть массивом `CompletionItem` или объектом
/// `CompletionList` с полем `items`.
fn parse_completion_response(result: Option<Value>) -> Result<Vec<CompletionItem>, String> {
    let Some(result) = result else {
        return Ok(Vec::new());
    };
    let items: Vec<&Value> = if result.is_array() {
        result.as_array().map(|a| a.iter().collect()).unwrap_or_default()
    } else {
        result
            .get("items")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for item in items {
        let label = item
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if label.is_empty() {
            continue;
        }
        let detail = item
            .get("detail")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        out.push(CompletionItem { label, detail });
    }
    Ok(out)
}

/// Таймаут для ожидания ответа сервера.
pub const RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Помощник: дождаться ответа с таймаутом.
pub async fn wait_response(
    rx: tokio::sync::oneshot::Receiver<RpcResponse>,
) -> Result<RpcResponse, String> {
    match tokio::time::timeout(RPC_TIMEOUT, rx).await {
        Ok(Ok(resp)) => Ok(resp),
        Ok(Err(_)) => Err("сервер не ответил".to_string()),
        Err(_) => Err("таймаут ожидания ответа сервера".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_completion_array() {
        let items = parse_completion_response(Some(json!([
            {"label": "foo", "detail": "fn"},
            {"label": "bar"}
        ])))
        .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "foo");
        assert_eq!(items[0].detail.as_deref(), Some("fn"));
        assert_eq!(items[1].detail, None);
    }

    #[test]
    fn test_parse_completion_list() {
        let items = parse_completion_response(Some(json!({
            "isIncomplete": false,
            "items": [{"label": "baz", "detail": "struct"}]
        })))
        .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "baz");
    }

    #[test]
    fn test_parse_completion_empty() {
        assert!(parse_completion_response(None).unwrap().is_empty());
        assert!(parse_completion_response(Some(json!(null))).unwrap().is_empty());
    }

    #[test]
    fn test_parse_completion_skips_empty_labels() {
        let items = parse_completion_response(Some(json!([
            {"label": ""},
            {"label": "ok"}
        ])))
        .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "ok");
    }

    #[test]
    fn test_server_kind_labels() {
        assert_eq!(ServerKind::RustAnalyzer.label(), "rust-analyzer");
        assert_eq!(ServerKind::Python.label(), "pyright");
        assert_eq!(ServerKind::RustAnalyzer.language_id(), "rust");
        assert_eq!(ServerKind::Python.language_id(), "python");
    }

    #[test]
    fn test_server_kind_from_path() {
        assert_eq!(
            ServerKind::from_path(Path::new("a.rs")),
            Some(ServerKind::RustAnalyzer)
        );
        assert_eq!(
            ServerKind::from_path(Path::new("a.py")),
            Some(ServerKind::Python)
        );
        assert_eq!(ServerKind::from_path(Path::new("a.txt")), None);
    }
}
