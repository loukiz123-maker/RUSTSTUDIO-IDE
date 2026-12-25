//! Полноценный терминал на PTY (Этап 3 roadmap).
//!
//! В отличие от фиксированной панели команд (`terminal.rs`), здесь запускается
//! настоящий shell-процесс в pseudo-terminal (через `libc::forkpty`) и его вывод
//! декодируется как VT100/ANSI через [`vte`]. Это даёт истинный терминал:
//! любой shell-синтаксис, пипы, перенаправление, фоновые процессы, цветная
//! подсветка (декодируется, хотя панель показывает чистый текст).
//!
//! Архитектура:
//! - [`Screen`] — декодёр вывода: implements [`vte::Perform`], хранит экран
//!   как буфер строк с курсором и ведёт транскрипт (завершённые строки).
//! - [`PtyTerminal`] — обёртка над мастером PTY: spawn shell, фоновый
//!   поток-читатель декодирует вывод в [`Screen`], UI опрашивает вывод через
//!   [`PtyTerminal::drain`] (неблокирующий, возвращает накопившийся транскрипт).
//!
//! Запуск shell выполняется через `forkpty` (стандартный способ получить PTY
//! с controlling terminal). В детском процессе ставится `TERM`, меняется
//! рабочий каталог и `execvp` запускает shell — после чего это полноценный
//! shell-процесс.

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;

/// Размер буфера чтения с мастера PTY (байты).
const READ_BUF: usize = 8192;

/// Буфер строк экрана терминала с курсором.
///
/// Декодер [`vte::Perform`]: преобразует VT100/ANSI-последовательности в
/// текстовые строки. Поддерживает базовое курсорное управление (позиция,
/// перемещение, очистка), горячие клавиши CSI, закладки табов и игнорирует
/// SGR (цвета) — панель показывает чистый текст.
struct Screen {
    /// Строки экрана (растущий буфер — вёлось как скроллбек).
    lines: Vec<String>,
    /// Номер строки курсора.
    row: usize,
    /// Колонка курсора (в символах).
    col: usize,
    /// Ширина терминала (закладки табов).
    cols: usize,
    /// Сколько строк уже скопировано в транскрипт.
    committed: usize,
}

impl Screen {
    fn new(cols: usize) -> Self {
        Screen {
            lines: vec![String::new()],
            row: 0,
            col: 0,
            cols: cols.max(8),
            committed: 0,
        }
    }

    /// Доделать текущую строку, чтобы можно было писать в `self.row`.
    fn ensure_line(&mut self) {
        while self.row >= self.lines.len() {
            self.lines.push(String::new());
        }
    }

    /// Задать позицию курсора (0-based), клампинг к existing строкам.
    fn set_cursor(&mut self, row: usize, col: usize) {
        self.ensure_line();
        let max = self.lines.len().saturating_sub(1);
        self.row = row.min(max);
        self.col = col;
    }

    /// Следующая закладка таба (каждые 8 колонок).
    fn next_tab_stop(&self) -> usize {
        (self.col / 8 + 1) * 8
    }

    /// Новый строк: завершаем текущую строку, переходим на следующую.
    fn newline(&mut self) {
        self.ensure_line();
        self.row += 1;
        self.col = 0;
        self.ensure_line();
    }

    /// Достать числовой параметр CSI (1-based в терминале; здесь 0-based
    /// индекс). `default` используется при отсутствии параметра.
    fn p1(&self, params: &vte::Params, default: u16) -> u16 {
        params
            .iter()
            .next()
            .and_then(|s| s.first())
            .copied()
            .unwrap_or(default)
    }

    fn p2(&self, params: &vte::Params, default: u16) -> u16 {
        params
            .iter()
            .nth(1)
            .and_then(|s| s.first())
            .copied()
            .unwrap_or(default)
    }

    /// Очистить строку курсора (CSI K): 0 — до конца, 1 — от начала до
    /// курсора, 2 — всю строку.
    fn erase_line(&mut self, params: &vte::Params) {
        self.ensure_line();
        let mode = self.p1(params, 0);
        let line = &mut self.lines[self.row];
        match mode {
            0 => *line = line.chars().take(self.col).collect(),
            1 => *line = line.chars().skip(self.col).collect(),
            2 => line.clear(),
            _ => {}
        }
    }

    /// Очистить экран (CSI J): 0 — от курсора до конца, 1 — от начала до
    /// курсора, 2 — весь экран.
    fn erase_screen(&mut self, params: &vte::Params) {
        self.ensure_line();
        let mode = self.p1(params, 0);
        match mode {
            0 => {
                self.lines.truncate(self.row + 1);
                let line = &mut self.lines[self.row];
                *line = line.chars().take(self.col).collect();
            }
            1 => {
                for l in self.lines.iter_mut().take(self.row) {
                    l.clear();
                }
                let line = &mut self.lines[self.row];
                *line = line.chars().skip(self.col).collect();
            }
            2 => {
                self.lines.clear();
                self.lines.push(String::new());
                self.row = 0;
                self.col = 0;
                self.committed = 0;
            }
            _ => {}
        }
    }

    /// Вставить `n` пустых строк на позиции курсора (CSI L).
    fn insert_lines(&mut self, n: usize) {
        self.ensure_line();
        for _ in 0..n {
            self.lines.insert(self.row, String::new());
        }
    }

    /// Удалить `n` строк на позиции курсора (CSI M).
    fn delete_lines(&mut self, n: usize) {
        for _ in 0..n {
            if self.row < self.lines.len() {
                self.lines.remove(self.row);
            }
        }
    }

    /// Удалить `n` символов под курсором (CSI P).
    fn delete_chars(&mut self, n: usize) {
        self.ensure_line();
        let line = &mut self.lines[self.row];
        let chars: Vec<char> = line.chars().collect();
        let kept: String = chars
            .iter()
            .enumerate()
            .filter(|(i, _)| *i < self.col || *i >= self.col + n)
            .map(|(_, c)| *c)
            .collect();
        *line = kept;
    }

    /// Вставить `n` пробелов под курсором (CSI @).
    fn insert_chars(&mut self, n: usize) {
        self.ensure_line();
        let line = &mut self.lines[self.row];
        let mut chars: Vec<char> = line.chars().collect();
        let at = self.col.min(chars.len());
        for _ in 0..n {
            chars.insert(at, ' ');
        }
        *line = chars.into_iter().collect();
        self.col += n;
    }

    /// Записать символ в позицию курсора (с возможным подстановкой пробелов
    /// и заменой существующего символа).
    fn write_char(&mut self, c: char) {
        self.ensure_line();
        let line = &mut self.lines[self.row];
        // Подставляем пробелы, если курсор ушёл вперёд за конец строки.
        let cur = line.chars().count();
        if self.col > cur {
            for _ in cur..self.col {
                line.push(' ');
            }
        }
        let cur = line.chars().count();
        if self.col >= cur {
            line.push(c);
        } else {
            let mut chars: Vec<char> = line.chars().collect();
            chars[self.col] = c;
            *line = chars.into_iter().collect();
        }
        self.col += 1;
    }

    /// Скопировать завершённые строки (всё выше активной) в транскрипт и
    /// вернуть их. Активная (рядом с курсором) строка удерживается, пока не
    /// будет завершена (новой строкой) — это предотвращает дублирование
    /// частично набранной строки.
    fn flush(&mut self) -> String {
        if self.committed > self.lines.len() {
            self.committed = self.lines.len();
        }
        let end = self.row.min(self.lines.len());
        if self.committed >= end {
            return String::new();
        }
        let out: String = self.lines[self.committed..end].join("\n");
        self.committed = end;
        out
    }

    /// Полный снимок экрана как текста (включая активную строку).
    fn to_text(&self) -> String {
        self.lines.join("\n")
    }

    fn set_cols(&mut self, cols: usize) {
        self.cols = cols.max(8);
    }
}

impl vte::Perform for Screen {
    fn print(&mut self, c: char) {
        self.write_char(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => self.newline(),
            b'\r' => self.col = 0,
            b'\x08' => self.col = self.col.saturating_sub(1),
            b'\t' => self.col = self.next_tab_stop(),
            // BEL и прочие C0 — игнорируем.
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &vte::Params, _intermediates: &[u8], _ignore: bool, action: char) {
        match action {
            // Cursor Position: CSI <row>;<col> H/f
            'H' | 'f' => {
                let r = self.p1(params, 1);
                let c = self.p2(params, 1);
                self.set_cursor(r.saturating_sub(1) as usize, c.saturating_sub(1) as usize);
            }
            'A' => self.row = self.row.saturating_sub(self.p1(params, 1) as usize),
            'B' => {
                self.row = self.row.saturating_add(self.p1(params, 1) as usize);
                self.ensure_line();
            }
            'C' => self.col = self.col.saturating_add(self.p1(params, 1) as usize),
            'D' => self.col = self.col.saturating_sub(self.p1(params, 1) as usize),
            'E' => {
                self.row = self.row.saturating_add(self.p1(params, 1) as usize);
                self.col = 0;
                self.ensure_line();
            }
            'F' => {
                self.row = self.row.saturating_sub(self.p1(params, 1) as usize);
                self.col = 0;
            }
            'G' | '`' => self.col = self.p1(params, 1).saturating_sub(1) as usize,
            'd' => {
                self.row = self.p1(params, 1).saturating_sub(1) as usize;
                self.ensure_line();
            }
            'K' => self.erase_line(params),
            'J' => self.erase_screen(params),
            'L' => self.insert_lines(self.p1(params, 1) as usize),
            'M' => self.delete_lines(self.p1(params, 1) as usize),
            'P' => self.delete_chars(self.p1(params, 1) as usize),
            '@' => self.insert_chars(self.p1(params, 1) as usize),
            // SGR (цвета) и прочие CSI — игнорируем (панель — чистый текст).
            _ => {}
        }
    }
}

/// Полноценный терминал: реальный shell в PTY.
pub struct PtyTerminal {
    /// Файловый дескриптор мастера PTY.
    master: libc::c_int,
    /// PID дочернего процесса (shell).
    pid: libc::pid_t,
    /// Экран терминала (декодированный вывод), shared с фоновым читательом.
    screen: Arc<Mutex<Screen>>,
    /// Фоновый поток, читающий мастер и декодирующий вывод.
    reader: Option<JoinHandle<()>>,
    /// Текущие размеры.
    cols: usize,
    rows: usize,
}

impl PtyTerminal {
    /// Запустить shell в PTY.
    ///
    /// `shell` — путь к shell (например `/bin/sh`). `cwd` — начальный рабочий
    /// каталог. `cols`/`rows` — начальный размер терминала.
    pub fn spawn(shell: &str, cwd: &Path, cols: usize, rows: usize) -> io::Result<Self> {
        let cols = cols.max(20);
        let rows = rows.max(1);

        // Списки строк готовятся до fork, чтобы в дочернем процессе не
        // было выделений памяти (fork в многопоточном приложении).
        let shell_c = CString::new(shell)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "имя shell содержит NUL"))?;
        let cwd_c = path_to_cstring(cwd).unwrap_or_default();
        let shell_ptr = shell_c.as_ptr();
        let cwd_ptr = cwd_c.as_ptr();

        let mut master: libc::c_int = 0;
        let pid = unsafe {
            libc::forkpty(
                &mut master,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            // Дочерний процесс: настроить окружение и запустить shell.
            child_exec(shell_ptr, cwd_ptr);
            // Не достигается (child_exec завершает процесс через exec или _exit).
            unreachable!()
        }

        // Родитель: задаём размер окна PTY.
        let ws = libc::winsize {
            ws_row: rows as libc::c_ushort,
            ws_col: cols as libc::c_ushort,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        unsafe {
            libc::ioctl(
                master,
                libc::TIOCSWINSZ,
                &ws as *const libc::winsize as *mut libc::c_void,
            );
        }

        let screen = Arc::new(Mutex::new(Screen::new(cols)));
        let reader = {
            let screen = Arc::clone(&screen);
            thread::Builder::new()
                .name("pty-reader".to_string())
                .spawn(move || reader_loop(master, screen))?
        };

        Ok(PtyTerminal {
            master,
            pid,
            screen,
            reader: Some(reader),
            cols,
            rows,
        })
    }

    /// Отправить raw-байты в shell.
    pub fn send(&self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut off = 0;
        while off < data.len() {
            let n = unsafe {
                libc::write(
                    self.master,
                    data[off..].as_ptr() as *const libc::c_void,
                    data.len() - off,
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            if n == 0 {
                break;
            }
            off += n as usize;
        }
        Ok(())
    }

    /// Отправить строку команд (с возвратом каретки — Enter в PTY).
    pub fn send_line(&self, line: &str) -> io::Result<()> {
        self.send(line.as_bytes())?;
        self.send(b"\r")
    }

    /// Достать накопившийся транскрипт (завершённые строки), не блокировать.
    pub fn drain(&self) -> String {
        match self.screen.lock() {
            Ok(mut sc) => sc.flush(),
            Err(_) => String::new(),
        }
    }

    /// Полный снимок экрана.
    pub fn screen_text(&self) -> String {
        match self.screen.lock() {
            Ok(sc) => sc.to_text(),
            Err(_) => String::new(),
        }
    }

    /// Изменить размер терминала (и пересказать shell).
    pub fn resize(&self, rows: usize, cols: usize) -> io::Result<()> {
        let rows = rows.max(1) as libc::c_ushort;
        let cols = cols.max(20) as libc::c_ushort;
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        unsafe {
            libc::ioctl(
                self.master,
                libc::TIOCSWINSZ,
                &ws as *const libc::winsize as *mut libc::c_void,
            );
        }
        if let Ok(mut sc) = self.screen.lock() {
            sc.set_cols(cols as usize);
        }
        Ok(())
    }

    /// Текущие размера.
    pub fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    /// Жив ли читающий поток (shell ещё не завершился).
    pub fn is_alive(&self) -> bool {
        self.reader.as_ref().map(|h| !h.is_finished()).unwrap_or(false)
    }

    /// Остановить терминал: закрыть мастер, завершить shell, присоединить
    /// поток.
    pub fn kill(mut self) {
        if let Some(handle) = self.reader.take() {
            unsafe {
                libc::close(self.master);
                libc::kill(self.pid, libc::SIGKILL);
            }
            let _ = handle.join();
        }
    }
}

impl Drop for PtyTerminal {
    /// Автоматическая очистка при выкидывании: закрыть мастер PTY, завершить
    /// shell и присоединить поток-читатель (чтобы не оставлять висящих
    /// процессов и дескрипторов, если терминал не был явно остановлен).
    fn drop(&mut self) {
        if let Some(handle) = self.reader.take() {
            unsafe {
                libc::close(self.master);
                libc::kill(self.pid, libc::SIGKILL);
            }
            let _ = handle.join();
        }
    }
}

/// Бэкграунд-читатель: читает мастер PTY и декодирует вывод в экран.
fn reader_loop(master: libc::c_int, screen: Arc<Mutex<Screen>>) {
    let mut parser = vte::Parser::new();
    let mut buf = [0u8; READ_BUF];
    loop {
        let n = unsafe {
            libc::read(
                master,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
            )
        };
        if n <= 0 {
            break; // EOF или ошибка — shell завершился.
        }
        let n = n as usize;
        match screen.lock() {
            Ok(mut sc) => parser.advance(&mut *sc, &buf[..n]),
            Err(_) => break,
        }
    }
}

/// Дочерняя сторона `forkpty`: настройка окружения и exec shell.
///
/// Выполняется только в дочернем процессе; не возвращается (завершается
/// через `execvp` или `_exit`).
fn child_exec(shell_ptr: *const libc::c_char, cwd_ptr: *const libc::c_char) {
    unsafe {
        // TERM нужен shell для корректной работы (readline и т.п.).
        libc::setenv(
            b"TERM\0".as_ptr() as *const libc::c_char,
            b"xterm-256color\0".as_ptr() as *const libc::c_char,
            1,
        );
        if !cwd_ptr.is_null() && !cwd_is_empty(cwd_ptr) {
            libc::chdir(cwd_ptr);
        }
        let argv = [shell_ptr, std::ptr::null::<libc::c_char>()];
        libc::execvp(shell_ptr, argv.as_ptr());
        // exec не удался.
        libc::_exit(127);
    }
}

/// Проверить, что C-строка непуста (используется для skip chdir).
fn cwd_is_empty(ptr: *const libc::c_char) -> bool {
    unsafe { *ptr == 0 }
}

/// Преобразовать [`Path`] в `CString` (OS bytes). Путь с NUL — пустая строка.
fn path_to_cstring(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "путь содержит NUL"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Прогонить сырые байты через декодёр.
    fn feed(sc: &mut Screen, s: &str) {
        let mut parser = vte::Parser::new();
        parser.advance(sc, s.as_bytes());
    }

    #[test]
    fn decodes_plain_text_and_newlines() {
        let mut sc = Screen::new(80);
        feed(&mut sc, "hello\nworld\n");
        assert_eq!(sc.flush(), "hello\nworld");
    }

    #[test]
    fn handles_crlf() {
        let mut sc = Screen::new(80);
        feed(&mut sc, "line1\r\nline2\r\n");
        assert_eq!(sc.flush(), "line1\nline2");
    }

    #[test]
    fn active_line_is_held_until_newline() {
        let mut sc = Screen::new(80);
        feed(&mut sc, "partial");
        // Активная строка удерживается.
        assert_eq!(sc.flush(), "");
        feed(&mut sc, "\n");
        assert_eq!(sc.flush(), "partial");
    }

    #[test]
    fn backspace_and_overwrite() {
        let mut sc = Screen::new(80);
        // "ab", backspace, 'X' перезаписывает 'b' → "aX".
        feed(&mut sc, "ab\x08X\n");
        assert_eq!(sc.flush(), "aX");
    }

    #[test]
    fn sgr_is_ignored() {
        let mut sc = Screen::new(80);
        feed(&mut sc, "\x1b[31mred\n");
        assert_eq!(sc.flush(), "red");
    }

    #[test]
    fn cursor_position_overwrite() {
        let mut sc = Screen::new(80);
        // Переход на колонку 3 (1-based) и печать X → строка "  X".
        feed(&mut sc, "\x1b[1;3HX\n");
        assert_eq!(sc.flush(), "  X");
    }

    #[test]
    fn clear_screen_resets() {
        let mut sc = Screen::new(80);
        feed(&mut sc, "hello\nworld\n");
        assert_eq!(sc.flush(), "hello\nworld");
        feed(&mut sc, "\x1b[2J");
        feed(&mut sc, "new\n");
        assert_eq!(sc.flush(), "new");
    }

    #[test]
    fn tab_stops() {
        let mut sc = Screen::new(80);
        feed(&mut sc, "a\tb\n");
        // 'a' на 0, таб → 8, 'b' → строка "a" + 7 пробелов + "b".
        assert_eq!(sc.flush(), "a       b");
    }

    #[test]
    fn cursor_left_overwrite() {
        let mut sc = Screen::new(80);
        // "abc" → курсор в 3; 2 влево → кол-во 1; 'X' перезаписывает 'b'.
        feed(&mut sc, "abc\x1b[2DX\n");
        assert_eq!(sc.flush(), "aXc");
    }

    #[test]
    fn erase_to_end_of_line() {
        let mut sc = Screen::new(80);
        // "hello world", курсор 11 → 5 влево (кол 5), очистка до конца → "hello".
        feed(&mut sc, "hello world\x1b[5D\x1b[K\n");
        assert_eq!(sc.flush(), "hello");
    }

    #[test]
    fn erase_whole_line() {
        let mut sc = Screen::new(80);
        feed(&mut sc, "keepit\x1b[2K\n");
        assert_eq!(sc.flush(), "");
    }

    #[test]
    fn pty_roundtrip_echo() {
        // Настоящий round-trip: запускаем /bin/sh в PTY, отправляем команду
        // и проверяем, что вывод вернулся декодированным. Пропускается, если
        // PTY в этом окружении недоступен (не фейклес).
        let pty = match PtyTerminal::spawn("/bin/sh", Path::new("/"), 80, 24) {
            Ok(p) => p,
            Err(_) => return,
        };
        pty.send_line("echo ruststudio-pty").unwrap();
        let mut out = String::new();
        for _ in 0..100 {
            out = pty.drain();
            if out.contains("ruststudio-pty") {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        pty.kill();
        assert!(
            out.contains("ruststudio-pty"),
            "PTY round-trip failed, output: {out:?}"
        );
    }
}
