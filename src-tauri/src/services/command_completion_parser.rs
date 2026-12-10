// Author: Liz
use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
};

use crate::{
    error::{AppError, AppResult},
    models::sftp::{FileEntry, FileKind},
};

pub(crate) const MAX_INPUT_CHARS: usize = 4096;
pub(crate) const MAX_LOCAL_PATH_SCAN_ENTRIES: usize = 10_000;
pub(crate) const MAX_SYSTEM_COMMANDS: usize = 1500;

pub(crate) const LOCAL_BUILTINS: &[&str] = &[
    "cat", "cd", "clear", "cls", "copy", "cp", "del", "dir", "echo", "exit", "git", "ls", "mkdir",
    "move", "mv", "npm", "pwd", "rm", "rmdir", "set", "type", "where",
];

pub(crate) const POSIX_BUILTINS: &[&str] = &[
    "alias", "bg", "break", "cd", "command", "continue", "echo", "eval", "exec", "exit", "export",
    "false", "fg", "jobs", "kill", "printf", "pwd", "read", "return", "set", "shift", "test",
    "times", "trap", "true", "type", "ulimit", "umask", "unalias", "unset", "wait",
];

const PATH_OPERAND_COMMANDS: &[&str] = &[
    "awk", "bash", "bat", "chmod", "chown", "cmp", "code", "cp", "diff", "du", "fd", "file",
    "find", "grep", "jq", "ln", "ls", "mv", "node", "python", "python3", "readlink", "realpath",
    "rg", "rm", "rsync", "scp", "sed", "sftp", "sh", "source", "sqlite3", "stat", "touch", "tree",
    "vi", "vim", "wc", "yq", "zsh", ".",
];
const FILE_OPERAND_COMMANDS: &[&str] = &["cat", "head", "less", "more", "nano", "tail"];
const DIRECTORY_OPERAND_COMMANDS: &[&str] = &["cd", "mkdir", "rmdir"];
const SENSITIVE_COMMAND_MARKERS: &[&str] = &[
    "authorization:",
    " bearer ",
    "api_key",
    "apikey",
    "password",
    "passwd",
    "secret",
    "token=",
    "private_key",
];

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PathQuery {
    pub(crate) token_start: usize,
    pub(crate) lookup_directory: String,
    pub(crate) display_directory: String,
    pub(crate) name_prefix: String,
    pub(crate) quote: Option<char>,
    pub(crate) quote_closed: bool,
    pub(crate) separator: &'static str,
    pub(crate) entry_filter: PathEntryFilter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathEntryFilter {
    Any,
    Directories,
    Files,
}

impl PathEntryFilter {
    pub(crate) fn accepts(self, kind: FileKind) -> bool {
        match self {
            Self::Any | Self::Files => true,
            Self::Directories => matches!(kind, FileKind::Directory | FileKind::Symlink),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PathArgumentTarget {
    entry_filter: PathEntryFilter,
    inline_value_offset: usize,
}

impl PathArgumentTarget {
    const fn new(entry_filter: PathEntryFilter) -> Self {
        Self {
            entry_filter,
            inline_value_offset: 0,
        }
    }

    const fn inline(entry_filter: PathEntryFilter, inline_value_offset: usize) -> Self {
        Self {
            entry_filter,
            inline_value_offset,
        }
    }
}

#[derive(Clone, Debug)]
struct ShellToken {
    start: usize,
    value: String,
    quote: Option<char>,
    quote_closed: bool,
}

pub(crate) struct CommandToken {
    pub(crate) name: String,
    pub(crate) start: usize,
}

fn current_command_segment(prefix: &str) -> (usize, String) {
    let start = command_segment_start(prefix);
    (start, prefix.chars().skip(start).collect())
}

fn is_docker_compose(command: &str, tokens: &[ShellToken]) -> bool {
    command == "docker-compose"
        || (command == "docker"
            && tokens
                .get(1)
                .is_some_and(|token| token.value.eq_ignore_ascii_case("compose")))
}

pub(crate) fn path_query(prefix: &str, cwd: Option<&str>, local: bool) -> Option<PathQuery> {
    let (segment_start, segment) = current_command_segment(prefix);
    let tokens = shell_tokens(&segment, segment_start, local);
    let ends_with_space = prefix.chars().last().is_some_and(char::is_whitespace);
    let target = path_argument_target(&tokens, ends_with_space, local)?;
    let mut token = if ends_with_space {
        ShellToken {
            start: prefix.chars().count(),
            value: String::new(),
            quote: None,
            quote_closed: false,
        }
    } else {
        tokens.last()?.to_owned()
    };
    if target.inline_value_offset > 0 {
        token.start += target.inline_value_offset;
        token.value = token
            .value
            .chars()
            .skip(target.inline_value_offset)
            .collect();
        token.quote = None;
        token.quote_closed = false;
    }
    let command_position_path = token.start == tokens[0].start
        && !ends_with_space
        && looks_like_executable_path_token(&token.value, local);
    if (token.start == tokens[0].start && !command_position_path)
        || contains_unsafe_path_expression(&token.value)
    {
        return None;
    }
    let separator = if local && cfg!(windows) { "\\" } else { "/" };
    let (display_directory, name_prefix) = split_path_token(&token.value, local);
    if !local
        && cwd.is_none()
        && !display_directory.starts_with('/')
        && display_directory != "~"
        && !display_directory.starts_with("~/")
    {
        return None;
    }
    let cwd = cwd
        .map(str::to_string)
        .or_else(|| {
            local
                .then(|| env::current_dir().ok())
                .flatten()
                .map(|path| path.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| ".".to_string());
    let lookup_directory = resolve_lookup_directory(&cwd, &display_directory, local);
    Some(PathQuery {
        token_start: token.start,
        lookup_directory,
        display_directory,
        name_prefix,
        quote: token.quote,
        quote_closed: token.quote_closed,
        separator,
        entry_filter: target.entry_filter,
    })
}

fn path_argument_target(
    tokens: &[ShellToken],
    ends_with_space: bool,
    local: bool,
) -> Option<PathArgumentTarget> {
    let command = tokens.first()?.value.to_ascii_lowercase();
    let current_index = if ends_with_space {
        tokens.len()
    } else {
        tokens.len().checked_sub(1)?
    };
    if current_index == 0 {
        let current = tokens.first()?.value.as_str();
        return (!ends_with_space && looks_like_executable_path_token(current, local))
            .then_some(PathArgumentTarget::new(PathEntryFilter::Any));
    }
    let current = tokens
        .get(current_index)
        .map(|token| token.value.as_str())
        .unwrap_or("");
    let previous = current_index
        .checked_sub(1)
        .and_then(|index| tokens.get(index))
        .map(|token| token.value.as_str());

    let operand_filter = if DIRECTORY_OPERAND_COMMANDS.contains(&command.as_str()) {
        Some(PathEntryFilter::Directories)
    } else if FILE_OPERAND_COMMANDS.contains(&command.as_str()) {
        Some(PathEntryFilter::Files)
    } else if PATH_OPERAND_COMMANDS.contains(&command.as_str()) {
        Some(PathEntryFilter::Any)
    } else {
        None
    };
    if let Some(filter) = operand_filter {
        return (!current.starts_with('-')).then_some(PathArgumentTarget::new(filter));
    }

    let specialized = match command.as_str() {
        "tar" => tar_path_argument_target(current, previous, current_index == 2),
        "zip" => zip_path_argument_target(tokens, current_index, current, previous),
        "unzip" => unzip_path_argument_target(tokens, current_index, current, previous),
        _ if is_docker_compose(&command, tokens) => {
            docker_compose_path_argument_target(current, previous)
        }
        _ => None,
    };
    if specialized.is_some() {
        return specialized;
    }
    (!ends_with_space && !current.starts_with('-') && looks_like_path_token(current, local))
        .then_some(PathArgumentTarget::new(PathEntryFilter::Any))
}

fn looks_like_executable_path_token(value: &str, local: bool) -> bool {
    value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with('/')
        || value.starts_with("~/")
        || (local
            && cfg!(windows)
            && (value.starts_with(".\\")
                || value.starts_with("..\\")
                || value.contains('\\')
                || (value.len() >= 3
                    && value.as_bytes()[0].is_ascii_alphabetic()
                    && value.as_bytes()[1] == b':'
                    && matches!(value.as_bytes()[2], b'\\' | b'/'))))
}

fn looks_like_path_token(value: &str, local: bool) -> bool {
    value == "~"
        || value.starts_with("~/")
        || value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with('/')
        || value.contains('/')
        || (local
            && cfg!(windows)
            && (value.contains('\\') || looks_like_executable_path_token(value, true)))
}

fn tar_path_argument_target(
    current: &str,
    previous: Option<&str>,
    previous_is_initial_option_bundle: bool,
) -> Option<PathArgumentTarget> {
    if let Some(target) = inline_path_option(
        current,
        &[
            ("--file", PathEntryFilter::Files),
            ("--files-from", PathEntryFilter::Files),
            ("--exclude-from", PathEntryFilter::Files),
            ("--directory", PathEntryFilter::Directories),
        ],
    ) {
        return Some(target);
    }
    match previous {
        Some("-C" | "--directory") => {
            return Some(PathArgumentTarget::new(PathEntryFilter::Directories));
        }
        Some("-f" | "--file" | "-T" | "--files-from" | "-X" | "--exclude-from") => {
            return Some(PathArgumentTarget::new(PathEntryFilter::Files));
        }
        Some(option) if previous_is_initial_option_bundle && tar_short_archive_option(option) => {
            return Some(PathArgumentTarget::new(PathEntryFilter::Files));
        }
        Some("--exclude" | "--transform" | "--mtime" | "--owner" | "--group" | "--mode") => {
            return None;
        }
        _ => {}
    }
    (!current.starts_with('-')).then_some(PathArgumentTarget::new(PathEntryFilter::Any))
}

fn zip_path_argument_target(
    tokens: &[ShellToken],
    current_index: usize,
    current: &str,
    previous: Option<&str>,
) -> Option<PathArgumentTarget> {
    match previous {
        Some("-b" | "--temp-path") => {
            return Some(PathArgumentTarget::new(PathEntryFilter::Directories));
        }
        Some("-x" | "--exclude" | "-i" | "--include") => return None,
        _ => {}
    }
    if current.starts_with('-') {
        return None;
    }
    let positional_count = tokens[1..current_index.min(tokens.len())]
        .iter()
        .filter(|token| !token.value.starts_with('-'))
        .count();
    Some(PathArgumentTarget::new(if positional_count == 0 {
        PathEntryFilter::Files
    } else {
        PathEntryFilter::Any
    }))
}

fn unzip_path_argument_target(
    tokens: &[ShellToken],
    current_index: usize,
    current: &str,
    previous: Option<&str>,
) -> Option<PathArgumentTarget> {
    if previous == Some("-d") {
        return Some(PathArgumentTarget::new(PathEntryFilter::Directories));
    }
    if current.starts_with('-') || unzip_archive_seen(tokens, current_index) {
        return None;
    }
    Some(PathArgumentTarget::new(PathEntryFilter::Files))
}

fn docker_compose_path_argument_target(
    current: &str,
    previous: Option<&str>,
) -> Option<PathArgumentTarget> {
    if let Some(target) = inline_path_option(
        current,
        &[
            ("--file", PathEntryFilter::Files),
            ("--env-file", PathEntryFilter::Files),
            ("--project-directory", PathEntryFilter::Directories),
        ],
    ) {
        return Some(target);
    }
    match previous {
        Some("-f" | "--file" | "--env-file") => {
            Some(PathArgumentTarget::new(PathEntryFilter::Files))
        }
        Some("--project-directory") => Some(PathArgumentTarget::new(PathEntryFilter::Directories)),
        _ => None,
    }
}

fn inline_path_option(
    current: &str,
    options: &[(&str, PathEntryFilter)],
) -> Option<PathArgumentTarget> {
    let lowercase = current.to_ascii_lowercase();
    options.iter().find_map(|(option, entry_filter)| {
        let prefix = format!("{option}=");
        lowercase
            .starts_with(&prefix)
            .then_some(PathArgumentTarget::inline(
                *entry_filter,
                prefix.chars().count(),
            ))
    })
}

fn tar_short_archive_option(option: &str) -> bool {
    let option = option.strip_prefix('-').unwrap_or(option);
    option.len() > 1
        && option.ends_with('f')
        && option
            .chars()
            .all(|character| character.is_ascii_alphabetic())
}

fn unzip_archive_seen(tokens: &[ShellToken], current_index: usize) -> bool {
    let mut skip_next = false;
    for token in tokens.iter().take(current_index).skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(token.value.as_str(), "-P" | "-d") {
            skip_next = true;
            continue;
        }
        if !token.value.starts_with('-') {
            return true;
        }
    }
    false
}

pub(crate) fn path_command_waiting_for_argument(prefix: &str) -> bool {
    let (segment_start, segment) = current_command_segment(prefix);
    let tokens = shell_tokens(&segment, segment_start, false);
    let Some(command) = tokens.first().map(|token| token.value.to_ascii_lowercase()) else {
        return false;
    };
    if tokens.len() == 1 {
        return DIRECTORY_OPERAND_COMMANDS.contains(&command.as_str())
            || FILE_OPERAND_COMMANDS.contains(&command.as_str())
            || PATH_OPERAND_COMMANDS.contains(&command.as_str())
            || matches!(command.as_str(), "tar" | "zip" | "unzip");
    }
    let last = tokens.last().map(|token| token.value.as_str());
    match command.as_str() {
        "tar" => last.is_some_and(|option| {
            matches!(
                option,
                "-C" | "--directory"
                    | "-f"
                    | "--file"
                    | "-T"
                    | "--files-from"
                    | "-X"
                    | "--exclude-from"
            ) || tar_short_archive_option(option)
        }),
        "zip" => last.is_some_and(|option| matches!(option, "-b" | "--temp-path")),
        "unzip" => last == Some("-d"),
        _ if is_docker_compose(&command, &tokens) => last.is_some_and(|option| {
            matches!(
                option,
                "-f" | "--file" | "--env-file" | "--project-directory"
            )
        }),
        _ => false,
    }
}

fn shell_tokens(value: &str, offset: usize, local: bool) -> Vec<ShellToken> {
    let chars = value.chars().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        while index < chars.len() && chars[index].is_whitespace() {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }
        let start = index;
        let quote = matches!(chars[index], '\'' | '"').then_some(chars[index]);
        if quote.is_some() {
            index += 1;
        }
        let mut decoded = String::new();
        let mut active_quote = quote;
        let mut quote_closed = false;
        while index < chars.len() {
            let character = chars[index];
            if active_quote == Some(character) {
                active_quote = None;
                quote_closed = true;
                index += 1;
                continue;
            }
            if active_quote.is_none() && matches!(character, '\'' | '"') {
                active_quote = Some(character);
                index += 1;
                continue;
            }
            if active_quote.is_none() && character.is_whitespace() {
                break;
            }
            if character == '\\'
                && index + 1 < chars.len()
                && !local_path_backslash(&chars, index, local)
            {
                index += 1;
                decoded.push(chars[index]);
            } else {
                decoded.push(character);
            }
            index += 1;
        }
        tokens.push(ShellToken {
            start: offset + start,
            value: decoded,
            quote,
            quote_closed,
        });
    }
    tokens
}

fn local_path_backslash(chars: &[char], index: usize, local: bool) -> bool {
    local
        && cfg!(windows)
        && (index == 2 && chars.get(1) == Some(&':')
            || chars
                .get(index + 1)
                .is_some_and(|next| !next.is_whitespace()))
}

fn contains_unsafe_path_expression(value: &str) -> bool {
    value.contains("$(")
        || value.contains("${")
        || value
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '`' | '*' | '?' | ';' | '&' | '|'))
}

fn split_path_token(value: &str, local: bool) -> (String, String) {
    let split = value
        .char_indices()
        .filter(|(_, character)| *character == '/' || (local && *character == '\\'))
        .map(|(index, character)| index + character.len_utf8())
        .next_back()
        .unwrap_or(0);
    (value[..split].to_string(), value[split..].to_string())
}

fn resolve_lookup_directory(cwd: &str, display_directory: &str, local: bool) -> String {
    if local {
        let expanded = expand_local_home(display_directory);
        let path = PathBuf::from(&expanded);
        let resolved = if path.is_absolute() {
            path
        } else {
            PathBuf::from(cwd).join(path)
        };
        return resolved.to_string_lossy().to_string();
    }
    if display_directory.starts_with('/') || display_directory.starts_with('~') {
        return display_directory.trim_end_matches('/').to_string();
    }
    let base = cwd.trim_end_matches('/');
    let mut relative = display_directory.trim_end_matches('/');
    while let Some(stripped) = relative.strip_prefix("./") {
        relative = stripped;
    }
    if relative.is_empty() || relative == "." {
        if base.is_empty() && cwd.starts_with('/') {
            "/".to_string()
        } else {
            base.to_string()
        }
    } else {
        format!("{base}/{relative}")
    }
}

fn expand_local_home(value: &str) -> String {
    if value == "~" || value.starts_with("~/") || value.starts_with("~\\") {
        if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
            return format!("{}{}", home.to_string_lossy(), &value[1..]);
        }
    }
    value.to_string()
}

pub(crate) fn invalid_cwd_value(value: &str) -> bool {
    value.is_empty()
        || value.chars().count() > MAX_INPUT_CHARS
        || value.chars().any(char::is_control)
}

pub(crate) fn resolve_local_cwd(current_cwd: Option<&str>, target: Option<&str>) -> Option<String> {
    let current = current_cwd
        .map(PathBuf::from)
        .or_else(|| env::current_dir().ok())?;
    let candidate = match target {
        None => current,
        Some(target) => {
            let expanded = PathBuf::from(expand_local_home(target));
            if expanded.is_absolute() {
                expanded
            } else {
                current.join(expanded)
            }
        }
    };
    let canonical = fs::canonicalize(candidate).ok()?;
    canonical
        .is_dir()
        .then(|| canonical.to_string_lossy().to_string())
}

pub(crate) fn resolve_remote_cwd_candidate(
    current_cwd: Option<&str>,
    target: Option<&str>,
    home: Option<&str>,
) -> AppResult<String> {
    match target {
        None => home
            .map(str::to_string)
            .ok_or_else(|| AppError::sftp("远端主目录不可用")),
        Some(target) if target == "~" || target.starts_with("~/") => home
            .map(|home| format!("{}{}", home.trim_end_matches('/'), &target[1..]))
            .ok_or_else(|| AppError::sftp("远端主目录不可用")),
        Some(target) if target.starts_with('/') => Ok(target.to_string()),
        Some(target) => Ok(current_cwd
            .map(|current| format!("{}/{}", current.trim_end_matches('/'), target))
            .unwrap_or_else(|| target.to_string())),
    }
}

pub(crate) fn list_local_path_entries(directory: &str) -> Vec<FileEntry> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut result = entries
        .flatten()
        .take(MAX_LOCAL_PATH_SCAN_ENTRIES)
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            Some(FileEntry {
                name: entry.file_name().to_string_lossy().to_string(),
                path: entry.path().to_string_lossy().to_string(),
                kind: if file_type.is_dir() {
                    FileKind::Directory
                } else if file_type.is_file() {
                    FileKind::File
                } else if file_type.is_symlink() {
                    FileKind::Symlink
                } else {
                    FileKind::Other
                },
                size: 0,
                modified_at_ms: None,
                permissions: None,
            })
        })
        .collect::<Vec<_>>();
    sort_path_entries(&mut result);
    result
}

pub(crate) fn sort_path_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|left, right| {
        u8::from(left.kind != FileKind::Directory)
            .cmp(&u8::from(right.kind != FileKind::Directory))
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
    });
}

pub(crate) fn path_name_starts_with(name: &str, prefix: &str, local: bool) -> bool {
    if local && cfg!(windows) {
        name.to_lowercase().starts_with(&prefix.to_lowercase())
    } else {
        name.starts_with(prefix)
    }
}

pub(crate) fn strip_path_prefix_case_aware(name: &str, prefix: &str, local: bool) -> String {
    if local && cfg!(windows) {
        return if path_name_starts_with(name, prefix, true) {
            name.chars().skip(prefix.chars().count()).collect()
        } else {
            name.to_string()
        };
    }
    name.strip_prefix(prefix).unwrap_or(name).to_string()
}

pub(crate) fn is_safe_path_component(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.starts_with('~')
        && !value.chars().any(|ch| {
            ch.is_control()
                || matches!(
                    ch,
                    ';' | '&'
                        | '|'
                        | '$'
                        | '`'
                        | '<'
                        | '>'
                        | '*'
                        | '?'
                        | '{'
                        | '}'
                        | '!'
                        | '^'
                        | '\''
                        | '"'
                )
        })
}

pub(crate) fn render_path_token(
    value: &str,
    quote: Option<char>,
    quote_closed: bool,
    local: bool,
) -> String {
    if let Some(quote) = quote {
        return if quote_closed {
            format!("{quote}{value}{quote}")
        } else {
            format!("{quote}{value}")
        };
    }
    if value
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '(' | ')' | '[' | ']' | '#'))
    {
        let quote = if local && cfg!(windows) { '"' } else { '\'' };
        return format!("{quote}{value}{quote}");
    }
    value.to_string()
}

pub(crate) fn command_token(prefix: &str) -> Option<CommandToken> {
    let (segment_start, segment) = current_command_segment(prefix);
    let trimmed_start = segment
        .chars()
        .take_while(|character| character.is_whitespace())
        .count();
    let command = segment.chars().skip(trimmed_start).collect::<String>();
    if command
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '\\' | '"' | '\''))
    {
        return None;
    }
    Some(CommandToken {
        name: command,
        start: segment_start + trimmed_start,
    })
}

fn command_segment_start(prefix: &str) -> usize {
    let mut segment_start = 0;
    let mut escaped = false;
    for (index, character) in prefix.chars().enumerate() {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if matches!(character, '|' | ';' | '&') {
            segment_start = index + 1;
        }
    }
    segment_start
}

pub(crate) fn scan_local_commands() -> Vec<String> {
    let dirs = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    let pathext = path_extensions();
    let mut commands = LOCAL_BUILTINS
        .iter()
        .map(|command| (*command).to_string())
        .collect::<Vec<_>>();
    commands.extend(scan_commands_in_dirs(&dirs, &pathext));
    normalize_command_names(commands, MAX_SYSTEM_COMMANDS)
}

fn path_extensions() -> Vec<String> {
    let extensions = env::var_os("PATHEXT")
        .map(|value| {
            value
                .to_string_lossy()
                .split(';')
                .map(|part| part.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if extensions.is_empty() {
        ["exe", "cmd", "bat", "com"]
            .into_iter()
            .map(String::from)
            .collect()
    } else {
        extensions
    }
}

fn scan_commands_in_dirs(dirs: &[PathBuf], pathext: &[String]) -> Vec<String> {
    let mut commands = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(command) = command_name_for_path(&path, pathext) {
                    commands.push(command);
                }
            }
        }
    }
    commands
}

fn command_name_for_path(path: &Path, pathext: &[String]) -> Option<String> {
    let file_name = path.file_name()?.to_string_lossy();
    let extension = path
        .extension()
        .map(|value| value.to_string_lossy().to_ascii_lowercase());
    if extension
        .as_deref()
        .is_some_and(|ext| pathext.iter().any(|candidate| candidate == ext))
    {
        return path
            .file_stem()
            .map(|value| value.to_string_lossy().to_string());
    }
    (!cfg!(windows)).then(|| file_name.to_string())
}

pub fn parse_remote_command_output(stdout: &str, limit: usize) -> Vec<String> {
    normalize_command_names(
        stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        limit,
    )
}

pub(crate) fn normalize_command_names(commands: Vec<String>, limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = commands
        .into_iter()
        .map(|command| command.trim().to_string())
        .filter(|command| is_cacheable_command_name(command))
        .filter(|command| seen.insert(command.to_ascii_lowercase()))
        .collect::<Vec<_>>();
    normalized.sort_by_key(|command| command.to_ascii_lowercase());
    normalized.truncate(limit);
    normalized
}

fn is_cacheable_command_name(command: &str) -> bool {
    !command.is_empty()
        && command.chars().count() <= 128
        && command.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | ':' | '+')
        })
}

pub(crate) fn is_sensitive_command(command: &str) -> bool {
    let normalized = command.to_ascii_lowercase();
    SENSITIVE_COMMAND_MARKERS
        .iter()
        .any(|marker| normalized.contains(marker))
}

pub(crate) fn command_starts_with(command: &str, prefix: &str) -> bool {
    if cfg!(windows) {
        command
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase())
    } else {
        command.starts_with(prefix)
    }
}

pub(crate) fn historical_command_uses_path(command: &str, candidate: &str) -> bool {
    let command = command.trim();
    let candidate = candidate.trim();
    let directory_candidate = candidate.ends_with('/') || candidate.ends_with('\\');
    if command == candidate.trim_end_matches(['/', '\\'])
        || (directory_candidate && command.starts_with(candidate))
    {
        return true;
    }
    command.strip_prefix(candidate).is_some_and(|remainder| {
        remainder.is_empty() || remainder.chars().next().is_some_and(char::is_whitespace)
    })
}

pub(crate) fn char_prefix(value: &str, chars: usize) -> String {
    value.chars().take(chars).collect()
}

pub(crate) fn recency_bonus(index: usize) -> f64 {
    (100usize.saturating_sub(index).min(100) as f64) / 1000.0
}
