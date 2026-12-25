//! Минимальный JSON-RPC-клиент для языковых серверов (LSP) по stdio.
//!
//! Реализует транспортный уровень протокола LSP:
//! - framing сообщений по `Content-Length` (стандарт JSON-RPC);
//! - отправка запросов с числовым `id` и приём ответов;
//! - приём уведомлений от сервера (диагностики, прогресс);
//! - обмен через stdin/stdout внешнего процесса.
//!
//! Сервер (rust-analyzer, pyright, ...) запускается как отдельный
//! процесс; этот модуль занимается транспортом, а конкретные LSP-
//! методы — в [`crate::lsp::server`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};

/// Сообщение JSON-RPC (запрос, ответ или уведомление).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcMessage {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

/// Запрос JSON-RPC с числовым id.
#[derive(Debug, Clone)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    pub params: Value,
}

/// Ответ на запрос.
#[derive(Debug, Clone)]
pub struct RpcResponse {
    pub id: u64,
    pub result: Option<Value>,
    pub error: Option<Value>,
}

/// Ошибка JSON-RPC-транспорта.
#[derive(Debug)]
pub enum RpcError {
    /// Ошибка при запуске процесса сервера.
    Spawn(String),
    /// Ошибка чтения/записи stdio.
    Io(String),
    /// Некорректное сообщение от сервера.
    Protocol(String),
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpcError::Spawn(e) => write!(f, "не удалось запустить сервер: {e}"),
            RpcError::Io(e) => write!(f, "ошибка stdio: {e}"),
            RpcError::Protocol(e) => write!(f, "некорректный протокол: {e}"),
        }
    }
}

impl std::error::Error for RpcError {}

/// Клиент JSON-RPC, работающий по stdio с внешним процессом.
///
/// Состояние разделено между задачами:
/// - [`JsonRpcClient::send_request`] отправляет запрос и получает
///   [`oneshot::Receiver`] с ответом;
/// - фоновая задача читает stdout сервера и распределяет ответы по
///   ожидающим запросам, а уведомления — в канал [`notified`].
pub struct JsonRpcClient {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    next_id: AtomicU64,
    /// Ожидающие запросы: id → канал для ответа (shared с задачей чтения).
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<RpcResponse>>>>,
    /// Канал уведомлений от сервера (diagnostics, прогресс и т.д.).
    notified: mpsc::UnboundedReceiver<RpcMessage>,
    notified_tx: mpsc::UnboundedSender<RpcMessage>,
}

impl JsonRpcClient {
    /// Запустить сервер как внешний процесс и подключиться к его stdio.
    ///
    /// `program` — путь к исполнимому (например, `rust-analyzer`),
    /// `args` — аргументы командной строки.
    pub fn spawn(program: &str, args: &[String]) -> Result<JsonRpcClient, RpcError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| RpcError::Spawn(e.to_string()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| RpcError::Spawn("stdin сервера недоступен".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RpcError::Spawn("stdout сервера недоступен".to_string()))?;

        let (notified_tx, notified) = mpsc::unbounded_channel();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let client = JsonRpcClient {
            child,
            stdin: BufWriter::new(stdin),
            next_id: AtomicU64::new(1),
            pending,
            notified,
            notified_tx,
        };

        // Фоновая задача: читать stdout, распределять ответы/уведомления.
        let read_pending = Arc::clone(&client.pending);
        let read_notified_tx = client.notified_tx.clone();
        tokio::spawn(read_loop(BufReader::new(stdout), read_pending, read_notified_tx));

        Ok(client)
    }

    /// Отправить запрос и получить канал с ответом.
    ///
    /// Возвращает id запроса и `oneshot::Receiver`, который разрешится
    /// с ответом сервера (или ошибкой).
    pub async fn send_request(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<(u64, oneshot::Receiver<RpcResponse>), RpcError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| RpcError::Protocol("замок ожидающих запросов потерян".to_string()))?
            .insert(id, tx);
        let msg = RpcMessage {
            jsonrpc: "2.0".to_string(),
            id: Some(id),
            method: Some(method.to_string()),
            params: Some(params),
            result: None,
            error: None,
        };
        write_message(&mut self.stdin, &msg).await?;
        Ok((id, rx))
    }

    /// Отправить уведомление (без ожидания ответа).
    pub async fn send_notification(&mut self, method: &str, params: Value) -> Result<(), RpcError> {
        let msg = RpcMessage {
            jsonrpc: "2.0".to_string(),
            id: None,
            method: Some(method.to_string()),
            params: Some(params),
            result: None,
            error: None,
        };
        write_message(&mut self.stdin, &msg).await
    }

    /// Получить следующее уведомление от сервера (неблокирующе).
    pub fn try_next_notification(&mut self) -> Option<RpcMessage> {
        self.notified.try_recv().ok()
    }

    /// Остановить сервер (завершить процесс).
    pub async fn stop(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

/// Фоновая задача: читать stdout сервера и распределять сообщения.
async fn read_loop(
    mut stdout: BufReader<ChildStdout>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<RpcResponse>>>>,
    notified_tx: mpsc::UnboundedSender<RpcMessage>,
) {
    let fail = |msg: &str| -> Option<RpcResponse> {
        Some(RpcResponse {
            id: 0,
            result: None,
            error: Some(serde_json::json!({"code": -32000, "message": msg})),
        })
    };
    loop {
        match read_message(&mut stdout).await {
            Ok(Some(msg)) => {
                if let Some(id) = msg.id {
                    // Ответ на запрос.
                    let sender = pending.lock().ok().and_then(|mut p| p.remove(&id));
                    if let Some(tx) = sender {
                        let resp = RpcResponse {
                            id,
                            result: msg.result,
                            error: msg.error,
                        };
                        let _ = tx.send(resp);
                    }
                } else {
                    // Уведомление от сервера.
                    let _ = notified_tx.send(msg);
                }
            }
            Ok(None) => {
                // Сервер завершил работу — разорвать все ожидающие запросы.
                if let Ok(mut p) = pending.lock() {
                    for (_, tx) in p.drain() {
                        if let Some(resp) = fail("сервер завершил работу") {
                            let _ = tx.send(resp);
                        }
                    }
                }
                break;
            }
            Err(e) => {
                if let Ok(mut p) = pending.lock() {
                    for (_, tx) in p.drain() {
                        if let Some(resp) = fail(&format!("ошибка чтения: {e}")) {
                            let _ = tx.send(resp);
                        }
                    }
                }
                break;
            }
        }
    }
}

/// Прочитать одно сообщение (frame `Content-Length`).
///
/// Возвращает `Ok(None)` при EOF (сервер завершил работу).
async fn read_message(reader: &mut BufReader<ChildStdout>) -> Result<Option<RpcMessage>, RpcError> {
    // Читать заголовки до пустой строки.
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| RpcError::Io(e.to_string()))?;
        if n == 0 {
            return Ok(None); // EOF
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(v) = trimmed.strip_prefix("Content-Length:") {
            content_length = Some(
                v.trim()
                    .parse::<usize>()
                    .map_err(|e| RpcError::Protocol(format!("Content-Length: {e}")))?,
            );
        }
    }
    let len =
        content_length.ok_or_else(|| RpcError::Protocol("отсутствует Content-Length".to_string()))?;
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| RpcError::Io(e.to_string()))?;
    let msg: RpcMessage = serde_json::from_slice(&buf)
        .map_err(|e| RpcError::Protocol(format!("разбор JSON: {e}")))?;
    Ok(Some(msg))
}

/// Записать сообщение с framing `Content-Length`.
async fn write_message(writer: &mut BufWriter<ChildStdin>, msg: &RpcMessage) -> Result<(), RpcError> {
    let body = serde_json::to_vec(msg)
        .map_err(|e| RpcError::Protocol(format!("сериализация: {e}")))?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer
        .write_all(header.as_bytes())
        .await
        .map_err(|e| RpcError::Io(e.to_string()))?;
    writer
        .write_all(&body)
        .await
        .map_err(|e| RpcError::Io(e.to_string()))?;
    writer.flush().await.map_err(|e| RpcError::Io(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_rpc_message_roundtrip() {
        let msg = RpcMessage {
            jsonrpc: "2.0".to_string(),
            id: Some(7),
            method: Some("textDocument/completion".to_string()),
            params: Some(json!({"x": 1})),
            result: None,
            error: None,
        };
        let s = serde_json::to_string(&msg).unwrap();
        let back: RpcMessage = serde_json::from_str(&s).unwrap();
        assert_eq!(back.id, Some(7));
        assert_eq!(back.method.as_deref(), Some("textDocument/completion"));
        assert_eq!(back.params.unwrap()["x"], 1);
    }

    #[test]
    fn test_rpc_response_roundtrip() {
        let msg = RpcMessage {
            jsonrpc: "2.0".to_string(),
            id: Some(3),
            method: None,
            params: None,
            result: Some(json!([{"label": "foo"}])),
            error: None,
        };
        let s = serde_json::to_string(&msg).unwrap();
        let back: RpcMessage = serde_json::from_str(&s).unwrap();
        assert_eq!(back.id, Some(3));
        assert!(back.result.is_some());
    }

    #[test]
    fn test_rpc_error_display() {
        let e = RpcError::Protocol("bad".to_string());
        assert!(e.to_string().contains("bad"));
        let e = RpcError::Spawn("nope".to_string());
        assert!(e.to_string().contains("nope"));
    }
}
