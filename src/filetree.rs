//! Дерево файлов проекта (обозреватель).
//!
//! Строит структуру каталогов и файлов, исключая сборочные и виртуальные
//! каталоги. Все операции на `std`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Одна запись `.gitignore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnorePattern {
    /// Негационная запись (`!pattern`) — включает файл обратно.
    pub negated: bool,
    /// Применяется только к каталогам (поражение на `/`).
    pub dir_only: bool,
    /// Привязана к корню (поражение на `/` в начале).
    pub anchored: bool,
    /// Масква (поддержка `*`, `?`, `**`).
    pub pattern: String,
}

/// Разобрать текст `.gitignore` в список правил.
pub fn parse_gitignore(text: &str) -> Vec<IgnorePattern> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, line) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let dir_only = line.ends_with('/');
        let mut pat = line.to_string();
        if dir_only {
            pat.pop(); // убираем завершающий '/'
        }
        // По правилам git: наличие '/' (кроме завершающего) привязывает
        // маскву к корню проекта.
        let anchored = pat.contains('/');
        if pat.starts_with('/') {
            pat.remove(0);
        }
        if pat.is_empty() {
            continue;
        }
        out.push(IgnorePattern {
            negated,
            dir_only,
            anchored,
            pattern: pat,
        });
    }
    out
}

/// Проверить, игнорируется ли путь правилами `.gitignore`.
///
/// `rel` — путь относительно корня (с разделителями `/`). Последнее
/// правило, которое совпадает, определяет результат (негации перехватывают).
pub fn is_ignored(rel: &str, is_dir: bool, patterns: &[IgnorePattern]) -> bool {
    let mut ignored = false;
    for p in patterns {
        if pattern_matches(p, rel, is_dir) {
            ignored = !p.negated;
        }
    }
    ignored
}

/// Проверить совпадение одного правила с путём.
fn pattern_matches(p: &IgnorePattern, rel: &str, is_dir: bool) -> bool {
    let pat: Vec<char> = p.pattern.chars().collect();
    if p.dir_only && !is_dir {
        // Для файла: любая родительская компонента-каталог.
        let comps: Vec<&str> = rel.split('/').collect();
        return comps
            .iter()
            .take(comps.len().saturating_sub(1))
            .any(|comp| glob_match(&pat, &comp.chars().collect::<Vec<_>>()));
    }
    if p.anchored {
        glob_match(&pat, &rel.chars().collect::<Vec<_>>())
    } else {
        // Непривязанное правило совпадает с любой компонентой пути.
        rel.split('/').any(|comp| {
            let c: Vec<char> = comp.chars().collect();
            glob_match(&pat, &c)
        })
    }
}

/// Сопоставить маскву с текстом (`*`, `?`, `**`).
fn glob_match(pat: &[char], text: &[char]) -> bool {
    if pat.is_empty() {
        return text.is_empty();
    }
    if pat[0] == '*' {
        if pat.len() > 1 && pat[1] == '*' {
            // «**» — пропускает любые символы (включая '/').
            // «**/» также совпадает с началом пути (пустой пропуск).
            let rest_start = if pat.len() > 2 && pat[2] == '/' { 3 } else { 2 };
            for skip in 0..=text.len() {
                if glob_match(&pat[rest_start..], &text[skip..]) {
                    return true;
                }
            }
            return false;
        }
        // Одна «*» — не переходит через '/'.
        for skip in 0..=text.len() {
            if skip < text.len() && text[skip] == '/' {
                break;
            }
            if glob_match(&pat[1..], &text[skip..]) {
                return true;
            }
        }
        false
    } else if pat[0] == '?' {
        if text.is_empty() {
            false
        } else {
            glob_match(&pat[1..], &text[1..])
        }
    } else {
        if text.is_empty() || text[0] != pat[0] {
            false
        } else {
            glob_match(&pat[1..], &text[1..])
        }
    }
}

///Один элемент дерева файлов.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileNode {
    /// Каталог.
    Directory {
        /// Имя каталога.
        name: String,
        /// Полный путь.
        path: PathBuf,
        /// Дочерние элементы (имя -> узел).
        children: BTreeMap<String, FileNode>,
        /// Развёрнут ли каталог.
        expanded: bool,
    },
    /// Файл.
    File {
        /// Имя файла.
        name: String,
        /// Полный путь.
        path: PathBuf,
        /// Размер в байтах.
        size: u64,
    },
}

impl FileNode {
    /// Имя узла.
    pub fn name(&self) -> &str {
        match self {
            FileNode::Directory { name, .. } => name,
            FileNode::File { name, .. } => name,
        }
    }

    /// Полный путь.
    pub fn path(&self) -> &Path {
        match self {
            FileNode::Directory { path, .. } => path,
            FileNode::File { path, .. } => path,
        }
    }

    /// Является ли узел каталогом.
    pub fn is_dir(&self) -> bool {
        matches!(self, FileNode::Directory { .. })
    }

    /// Развёрнут ли каталог (для файлов всегда `false`).
    pub fn is_expanded(&self) -> bool {
        matches!(self, FileNode::Directory { expanded: true, .. })
    }
}

/// Дерево файлов.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTree {
    /// Корневой каталог.
    root: PathBuf,
    /// Дерево (имя -> узел) для корня.
    root_children: BTreeMap<String, FileNode>,
}

impl FileTree {
    /// Построить дерево файлов для каталога `root`.
    ///
    /// Если в корне есть `.gitignore` — его правила применяются.
    pub fn build(root: impl Into<PathBuf>) -> Self {
        Self::build_with_hidden(root, false)
    }

    /// Построить дерево файлов с опцией отображения скрытых файлов.
    pub fn build_with_hidden(root: impl Into<PathBuf>, show_hidden: bool) -> Self {
        let root = root.into();
        let patterns = load_gitignore(&root);
        let mut root_children = BTreeMap::new();
        if root.is_dir() {
            collect_dir(&root, &root, &patterns, &mut root_children, show_hidden);
        }
        FileTree {
            root,
            root_children,
        }
    }

    /// Корневой каталог.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Дочерние элементы корня.
    pub fn root_children(&self) -> &BTreeMap<String, FileNode> {
        &self.root_children
    }

    /// Подсчитать число файлов в дереве (без каталогов).
    pub fn count_files(&self) -> usize {
        fn count(node: &FileNode) -> usize {
            match node {
                FileNode::Directory { children, .. } => {
                    children.values().map(count).sum()
                }
                FileNode::File { .. } => 1,
            }
        }
        self.root_children.values().map(count).sum()
    }

    /// Найти узел по пути.
    ///
    /// `path` — путь **относительно корня проекта** (его компоненты
    /// сопоставляются с узлами дерева). Путь может указывать на каталог
    /// или файл. Возвращается именно узел, соответствующий последнему
    /// компоненту пути (а не его потомок). Файл допустим только как
    /// последний компонент.
    pub fn find(&self, path: &Path) -> Option<&FileNode> {
        let comps: Vec<String> = path
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        let mut current = &self.root_children;
        let mut node: Option<&FileNode> = None;
        for (idx, name) in comps.iter().enumerate() {
            let n = current.get(name)?;
            node = Some(n);
            match n {
                FileNode::Directory { children, .. } => current = children,
                FileNode::File { .. } => {
                    // Файл — это лист: дальше по пути спускаться нельзя.
                    if idx + 1 < comps.len() {
                        return None;
                    }
                    return node;
                }
            }
        }
        node
    }

    /// Переключить состояние развёртывания каталога.
    pub fn toggle_expanded(node: &mut FileNode) {
        if let FileNode::Directory { expanded, .. } = node {
            *expanded = !*expanded;
        }
    }

    /// Снимок корневых узлов (клонирование) — для отрисовки без заимствования.
    pub fn snapshot(&self) -> Vec<FileNode> {
        self.root_children.values().cloned().collect()
    }

    /// Переключить развёртывание каталога по пути имен
    /// (например, `["src", "editor"]` для вложенного каталога).
    /// Возвращает `true`, если каталог найден и переключён.
    pub fn toggle_by_path(&mut self, path: &[String]) -> bool {
        if path.is_empty() {
            return false;
        }
        let mut current = &mut self.root_children;
        for name in &path[..path.len() - 1] {
            match current.get_mut(name) {
                Some(FileNode::Directory { children, .. }) => current = children,
                _ => return false,
            }
        }
        let last = &path[path.len() - 1];
        match current.get_mut(last) {
            Some(FileNode::Directory { expanded, .. }) => {
                *expanded = !*expanded;
                true
            }
            _ => false,
        }
    }

    /// Развернуть все каталоги по пути (для визуального поиска файла).
    ///
    /// `path` — компоненты пути относительно корня (например,
    /// `["src", "editor"]`). Возвращает `true`, если путь найден.
    pub fn expand_path(&mut self, path: &[String]) -> bool {
        if path.is_empty() {
            return false;
        }
        let mut current = &mut self.root_children;
        for name in &path[..path.len() - 1] {
            match current.get_mut(name) {
                Some(FileNode::Directory {
                    children, expanded, ..
                }) => {
                    *expanded = true;
                    current = children;
                }
                _ => return false,
            }
        }
        let last = &path[path.len() - 1];
        match current.get_mut(last) {
            Some(FileNode::Directory { expanded, .. }) => {
                *expanded = true;
                true
            }
            _ => false,
        }
    }

    /// Выставить состояние развёртывания каталога по пути (без переключения).
    /// Возвращает `true`, если каталог найден.
    pub fn set_expanded_by_path(&mut self, path: &[String], expanded: bool) -> bool {
        if path.is_empty() {
            return false;
        }
        let mut current = &mut self.root_children;
        for name in &path[..path.len() - 1] {
            match current.get_mut(name) {
                Some(FileNode::Directory { children, .. }) => current = children,
                _ => return false,
            }
        }
        let last = &path[path.len() - 1];
        match current.get_mut(last) {
            Some(FileNode::Directory { expanded: e, .. }) => {
                *e = expanded;
                true
            }
            _ => false,
        }
    }

    /// Плоский список видимых узлов в порядке обхода (для навигации
    /// стрелками): корневые узлы, затем развёрнутые каталоги рекурсивно.
    /// Пути сохраняются в виде векторов имён компонент.
    pub fn visible_nodes(&self, filter: &str) -> Vec<(Vec<String>, FileNode)> {
        let mut out = Vec::new();
        for node in self.root_children.values() {
            self.collect_visible(node, Vec::new(), filter, &mut out);
        }
        out
    }

    /// Рекурсивная часть: добавляет узел, если он совпадает с фильтром,
    /// и спускается в развёрнутые каталоги.
    fn collect_visible(
        &self,
        node: &FileNode,
        path: Vec<String>,
        filter: &str,
        out: &mut Vec<(Vec<String>, FileNode)>,
    ) {
        if !node_matches(node, filter) {
            return;
        }
        let mut child_path = path.clone();
        child_path.push(node.name().to_string());
        out.push((child_path.clone(), node.clone()));
        if let FileNode::Directory {
            children, expanded, ..
        } = node
        {
            if *expanded {
                for child in children.values() {
                    self.collect_visible(child, child_path.clone(), filter, out);
                }
            }
        }
    }
}

/// Проверить, содержит ли узел или его потомки подстроку `query`
/// (без учёта регистра). Используется для фильтрации обозревателя.
pub fn node_matches(node: &FileNode, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    match node {
        FileNode::File { name, .. } => name.to_lowercase().contains(&q),
        FileNode::Directory { children, .. } => {
            if node.name().to_lowercase().contains(&q) {
                return true;
            }
            children.values().any(|c| node_matches(c, query))
        }
    }
}

/// Собрать каталог в BTreeMap.
/// Загружать правила `.gitignore` из корня проекта.
fn load_gitignore(root: &Path) -> Vec<IgnorePattern> {
    match std::fs::read_to_string(root.join(".gitignore")) {
        Ok(text) => parse_gitignore(&text),
        Err(_) => Vec::new(),
    }
}

fn collect_dir(
    dir: &Path,
    root: &Path,
    patterns: &[IgnorePattern],
    out: &mut BTreeMap<String, FileNode>,
    show_hidden: bool,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        // Относительный путь для правил .gitignore.
        let rel = path
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| name.clone());
        if is_ignored(&rel, path.is_dir(), patterns) {
            continue;
        }
        if path.is_dir() {
            if is_excluded_dir(&name) {
                continue;
            }
            let mut children = BTreeMap::new();
            collect_dir(&path, root, patterns, &mut children, show_hidden);
            out.insert(
                name.clone(),
                FileNode::Directory {
                    name,
                    path,
                    children,
                    expanded: false,
                },
            );
        } else if path.is_file() {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.insert(
                name.clone(),
                FileNode::File { name, path, size },
            );
        }
    }
}

/// Проверить, исключается ли каталог.
fn is_excluded_dir(name: &str) -> bool {
    matches!(
        name,
        "target" | "__pycache__" | "node_modules" | ".venv" | "venv" | "dist" | "build" | ".git"
    )
}

/// Фильтровать список файлов по подстроке в имени (без учёта регистра).
pub fn filter_files_by_name(files: &[PathBuf], query: &str) -> Vec<PathBuf> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return files.to_vec();
    }
    files
        .iter()
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_lowercase().contains(&q))
                .unwrap_or(false)
        })
        .cloned()
        .collect()
}

/// Получить список файлов в каталоге (рекурсивно) — например, для
/// автосохранения или поиска.
pub fn list_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                if is_excluded_dir(&name) {
                    continue;
                }
                stack.push(path);
            } else if path.is_file() {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}
