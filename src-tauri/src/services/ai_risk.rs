// Author: Liz
use crate::models::ai::RiskLevel;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRisk {
    pub risk_level: RiskLevel,
    pub reason: String,
    pub expected_effect: String,
}

pub fn classify_command(command: &str) -> CommandRisk {
    let (risk_level, reason, effect) = match classify_script(command, 0) {
        RiskLevel::Critical => (
            RiskLevel::Critical,
            "命令可能破坏文件系统或磁盘数据",
            "可能删除或格式化关键数据",
        ),
        RiskLevel::High => (
            RiskLevel::High,
            "命令可能删除数据或修改系统安全状态、服务可用性",
            "请核对目标、影响及恢复办法",
        ),
        RiskLevel::Low => (RiskLevel::Low, "只读查询命令", "仅显示当前环境信息"),
        RiskLevel::Medium => (
            RiskLevel::Medium,
            "常规操作或无法完全判断的命令",
            "可能影响当前会话或目标路径",
        ),
    };
    CommandRisk {
        risk_level,
        reason: reason.into(),
        expected_effect: effect.into(),
    }
}

#[derive(Debug, Clone)]
struct ShellToken {
    text: String,
    unquoted_redirect_at: Option<usize>,
}

#[derive(Debug, Clone)]
struct ShellCommand {
    tokens: Vec<ShellToken>,
    piped_to_next: bool,
}

fn classify_script(script: &str, depth: usize) -> RiskLevel {
    if depth >= 8 {
        return RiskLevel::High;
    }
    let (commands, expansions) = shell_commands(script);
    let mut max_risk = commands
        .iter()
        .map(|command| classify_tokens(&command.tokens, depth))
        .chain(
            expansions
                .iter()
                .map(|script| classify_script(script, depth + 1)),
        )
        .max_by_key(risk_rank)
        .unwrap_or(RiskLevel::Medium);

    for window in commands.windows(2) {
        if window[0].piped_to_next {
            let source = effective_command_name(&window[0].tokens);
            let sink = effective_command_name(&window[1].tokens);
            if matches!(source.as_deref(), Some("curl" | "wget"))
                && matches!(
                    sink.as_deref(),
                    Some(
                        "sh" | "bash"
                            | "zsh"
                            | "dash"
                            | "ksh"
                            | "python"
                            | "python3"
                            | "python2"
                            | "perl"
                    )
                )
            {
                max_risk = max_risk_level(max_risk, RiskLevel::High);
            }
        }
    }
    max_risk
}

fn max_risk_level(left: RiskLevel, right: RiskLevel) -> RiskLevel {
    if risk_rank(&left) >= risk_rank(&right) {
        left
    } else {
        right
    }
}

fn output_redirect_risk(tokens: &[ShellToken]) -> Option<RiskLevel> {
    let mut floor: Option<RiskLevel> = None;
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if let Some(op_index) = token.unquoted_redirect_at {
            let tail = &token.text[op_index..];
            // Detect any output redirection operator: >, >>, >|, <>, 1>, &>, 2>, etc.
            if tail.contains('>') {
                let after_gt = tail
                    .find('>')
                    .map(|pos| &tail[pos..])
                    .unwrap_or(tail)
                    .trim_start_matches(['>', '|', '&']);
                let target = if !after_gt.is_empty() {
                    Some(after_gt)
                } else {
                    tokens.get(index + 1).map(|next| next.text.as_str())
                };
                let level = if target.is_some_and(is_sensitive_redirect_target) {
                    RiskLevel::High
                } else {
                    RiskLevel::Medium
                };
                floor = Some(match floor {
                    Some(existing) => max_risk_level(existing, level),
                    None => level,
                });
            }
        }
        index += 1;
    }
    floor
}

fn normalize_posix_path_for_risk(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return trimmed.to_string();
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in trimmed.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn is_sensitive_redirect_target(target: &str) -> bool {
    let target = target.trim();
    if target.is_empty() || target.starts_with('&') {
        return false;
    }
    let normalized = normalize_posix_path_for_risk(target);
    if matches!(
        normalized.as_str(),
        "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/fd/1" | "/dev/fd/2"
    ) {
        return false;
    }
    [
        "/etc", "/boot", "/dev", "/sys", "/proc", "/root", "/usr", "/bin", "/sbin",
    ]
    .iter()
    .any(|prefix| {
        normalized == *prefix
            || normalized
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn is_critical_rm_target(target: &str) -> bool {
    let trimmed = target.trim();
    if matches!(trimmed, "/" | "/*" | "/.") {
        return true;
    }
    let normalized = normalize_posix_path_for_risk(trimmed);
    if normalized == "/" {
        return true;
    }
    ["/etc", "/boot", "/bin", "/sbin", "/usr"]
        .iter()
        .any(|prefix| {
            normalized == *prefix
                || normalized
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
}

fn effective_command_name(tokens: &[ShellToken]) -> Option<String> {
    let mut slice = tokens;
    while let Some(token) = slice.first() {
        let word = token.text.as_str();
        let name = command_name(word);
        if token.unquoted_redirect_at.is_some()
            && word
                .find(['<', '>'])
                .is_some_and(|index| {
                    word[..index]
                        .chars()
                        .all(|c| c.is_ascii_digit() || c == '&')
                })
        {
            let op_index = word.find(['<', '>']).unwrap_or(0);
            let target = word[op_index..].trim_start_matches(['<', '>', '|', '&']);
            slice = &slice[if target.is_empty() {
                slice.len().min(2)
            } else {
                1
            }..];
        } else if name == "timeout" {
            slice = &slice[1..];
            let texts: Vec<String> = slice.iter().map(|t| t.text.clone()).collect();
            let index = positional_index(&texts, &["-k", "--kill-after", "-s", "--signal"]);
            slice = &slice[(index + 1).min(slice.len())..];
        } else if matches!(
            name,
            "if" | "then" | "elif" | "else" | "do" | "while" | "until" | "!" | "time"
        ) || word.split_once('=').is_some_and(|(lhs, _)| {
            !lhs.is_empty() && lhs.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }) {
            slice = &slice[1..];
        } else if matches!(name, "sudo" | "env" | "command" | "exec" | "nohup") {
            slice = &slice[1..];
            while let Some(option) = slice.first().filter(|token| token.text.starts_with('-')) {
                let takes_value = matches!(
                    option.text.as_str(),
                    "-u" | "-g"
                        | "-h"
                        | "-p"
                        | "-C"
                        | "-T"
                        | "--user"
                        | "--group"
                        | "--host"
                        | "--chdir"
                );
                slice = &slice[1..];
                if takes_value && !slice.is_empty() {
                    slice = &slice[1..];
                }
            }
        } else {
            break;
        }
    }
    slice
        .first()
        .map(|token| command_name(&token.text).to_ascii_lowercase())
}

fn classify_tokens(tokens: &[ShellToken], depth: usize) -> RiskLevel {
    if depth >= 8 {
        return RiskLevel::High;
    }
    let redirect_floor = output_redirect_risk(tokens);
    let mut stripped_words = Vec::with_capacity(tokens.len());
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if let Some(op_index) = token.unquoted_redirect_at {
            let prefix = &token.text[..op_index];
            let is_standalone_redirect =
                prefix.chars().all(|c| c.is_ascii_digit() || c == '&');
            let target_in_token = token.text[op_index..].trim_start_matches(['<', '>', '|', '&']);
            if is_standalone_redirect {
                index += if target_in_token.is_empty() { 2 } else { 1 };
                continue;
            }
            // Attached redirect like `echo hi>/etc/passwd`: keep the non-redirect prefix word.
            stripped_words.push(prefix.to_string());
            if target_in_token.is_empty() {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        stripped_words.push(token.text.clone());
        index += 1;
    }
    let base = classify_words(&stripped_words, depth);
    match redirect_floor {
        Some(floor) => max_risk_level(base, floor),
        None => base,
    }
}

fn classify_words(words: &[String], depth: usize) -> RiskLevel {
    if depth >= 8 {
        return RiskLevel::High;
    }
    let mut words = words;
    while let Some(word) = words.first() {
        let name = command_name(word);
        if let Some(operator) = word
            .find(['<', '>'])
            .filter(|index| word[..*index].chars().all(|c| c.is_ascii_digit()))
        {
            let target = word[operator..].trim_start_matches(['<', '>']);
            words = &words[if target.is_empty() {
                words.len().min(2)
            } else {
                1
            }..];
        } else if name == "timeout" {
            words = &words[1..];
            let index = positional_index(words, &["-k", "--kill-after", "-s", "--signal"]);
            words = &words[(index + 1).min(words.len())..];
        } else if matches!(
            name,
            "if" | "then" | "elif" | "else" | "do" | "while" | "until" | "!" | "time"
        ) || word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }) {
            words = &words[1..];
        } else if matches!(name, "sudo" | "env" | "command" | "exec" | "nohup") {
            let wrapper = name;
            words = &words[1..];
            if wrapper == "command"
                && words
                    .first()
                    .is_some_and(|word| matches!(word.as_str(), "-v" | "-V"))
            {
                return RiskLevel::Medium;
            }
            while let Some(option) = words.first().filter(|word| word.starts_with('-')) {
                if wrapper == "env" {
                    if option == "-S" || option == "--split-string" {
                        words = &words[1..];
                        if let Some(payload) = words.first() {
                            return classify_script(payload, depth + 1);
                        }
                        return RiskLevel::Medium;
                    }
                    if let Some(payload) = option.strip_prefix("--split-string=") {
                        return classify_script(payload, depth + 1);
                    }
                    if let Some(payload) = option
                        .strip_prefix("-S")
                        .filter(|rest| !rest.is_empty())
                    {
                        return classify_script(payload, depth + 1);
                    }
                }
                if option == "--" {
                    words = &words[1..];
                    break;
                }
                let takes_value = matches!(
                    option.as_str(),
                    "-u" | "-g"
                        | "-h"
                        | "-p"
                        | "-C"
                        | "-T"
                        | "--user"
                        | "--group"
                        | "--host"
                        | "--chdir"
                );
                words = &words[1..];
                if takes_value && !words.is_empty() {
                    words = &words[1..];
                }
            }
        } else {
            break;
        }
    }
    let Some((name, args)) = words.split_first() else {
        return RiskLevel::Medium;
    };
    let name = command_name(name).to_ascii_lowercase();
    let has = |values: &[&str]| args.iter().any(|arg| values.contains(&arg.as_str()));
    let action_index = positional_index(
        args,
        match name.as_str() {
            "systemctl" => &[
                "-H",
                "--host",
                "-M",
                "--machine",
                "-p",
                "--property",
                "-t",
                "--type",
                "--state",
                "--job-mode",
                "--root",
                "--image",
            ],
            "docker" => &["-H", "--host", "--context", "--config", "-l", "--log-level"],
            "kubectl" => &[
                "-n",
                "--namespace",
                "--context",
                "--kubeconfig",
                "--server",
                "--user",
                "--cluster",
            ],
            _ => &[],
        },
    );
    let action = args
        .get(action_index)
        .map(String::as_str)
        .unwrap_or_default();
    if matches!(
        name.as_str(),
        "python"
            | "python3"
            | "python2"
            | "perl"
            | "ruby"
            | "node"
            | "nodejs"
            | "pwsh"
            | "powershell"
    ) {
        // Interpreter payloads are opaque: retain conservative checks for explicit
        // dangerous operations, rather than treating arbitrary program text as shell.
        let payload = args.join(" ").to_ascii_lowercase();
        if ["rm -rf /", "mkfs", "dd if=/dev/zero", "diskpart", "format "]
            .iter()
            .any(|word| payload.contains(word))
        {
            return RiskLevel::Critical;
        }
        if [
            "reboot",
            "shutdown",
            "poweroff",
            "rm -rf",
            "rm -fr",
            "userdel",
            "systemctl stop",
            "systemctl disable",
            "shutil.rmtree",
            "iptables -f",
            "iptables -a",
            "ufw allow",
            "docker rm",
            "kubectl delete",
        ]
        .iter()
        .any(|word| payload.contains(word))
        {
            return RiskLevel::High;
        }
    }
    if name == "find" {
        if has(&["-delete"]) {
            return RiskLevel::High;
        }
        if let Some(index) = args
            .iter()
            .position(|arg| matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir"))
        {
            return classify_words(&args[index + 1..], depth + 1);
        }
    }
    if name == "xargs" || name == "busybox" {
        let index = positional_index(
            args,
            if name == "xargs" {
                &[
                    "-I",
                    "-i",
                    "--replace",
                    "-n",
                    "--max-args",
                    "-P",
                    "--max-procs",
                    "-L",
                    "--max-lines",
                    "-s",
                    "--max-chars",
                    "-d",
                    "--delimiter",
                    "-E",
                    "--eof",
                ]
            } else {
                &[]
            },
        );
        return classify_words(&args[index..], depth + 1);
    }
    if matches!(name.as_str(), "sh" | "bash" | "dash" | "zsh" | "ksh") {
        if let Some(index) = args
            .iter()
            .take_while(|arg| arg.as_str() != "--")
            .position(|arg| {
                arg == "-c"
                    || (!arg.starts_with("--") && arg.starts_with('-') && arg[1..].contains('c'))
            })
        {
            let script_index = if args.get(index + 1).map(String::as_str) == Some("--") {
                index + 2
            } else {
                index + 1
            };
            if let Some(script) = args.get(script_index) {
                return classify_script(script, depth + 1);
            }
        }
    }
    if name == "eval" {
        return classify_script(&args.join(" "), depth + 1);
    }
    if name.starts_with("mkfs")
        || matches!(name.as_str(), "format" | "diskpart")
        || (name == "dd"
            && args.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "if=/dev/zero" | "if=/dev/random" | "if=/dev/urandom" | "if=/dev/null"
                ) || arg.starts_with("of=/dev/")
            }))
    {
        return RiskLevel::Critical;
    }
    if name == "rm" {
        let recursive = has(&["--recursive"])
            || args.iter().any(|arg| {
                arg.starts_with('-') && !arg.starts_with("--") && arg.contains(['r', 'R'])
            });
        let targets_root = args
            .iter()
            .filter(|arg| !arg.starts_with('-'))
            .any(|arg| matches!(arg.as_str(), "/" | "/*" | "/.") || normalize_posix_path_for_risk(arg) == "/");
        if recursive {
            return if targets_root {
                RiskLevel::Critical
            } else {
                RiskLevel::High
            };
        }
        if args
            .iter()
            .filter(|arg| !arg.starts_with('-'))
            .any(|arg| is_critical_rm_target(arg))
        {
            return RiskLevel::High;
        }
    }
    if matches!(name.as_str(), "rd" | "rmdir")
        && args.iter().any(|arg| arg.eq_ignore_ascii_case("/s"))
    {
        return RiskLevel::High;
    }
    if matches!(
        name.as_str(),
        "userdel" | "deluser" | "shutdown" | "reboot" | "poweroff" | "halt"
    ) || (name == "chmod"
        && (has(&["-R", "--recursive"])
            || args.iter().any(|arg| {
                arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('R')
            }))
        && args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "777" | "0777" | "a+rwx" | "ugo+rwx" | "a=rwx" | "ugo=rwx"
            )
        }))
        || (name == "systemctl"
            && matches!(
                action,
                "stop" | "disable" | "mask" | "reboot" | "poweroff" | "halt"
            ))
        || (name == "service"
            && args.get(action_index + 1).is_some_and(|action| {
                matches!(
                    action.as_str(),
                    "start" | "stop" | "restart" | "reload" | "force-reload"
                )
            }))
        || (name == "ufw" && matches!(action, "allow" | "delete" | "disable" | "reset"))
        || (name == "netsh"
            && has(&["advfirewall"])
            && has(&["add", "delete", "set", "reset", "import"]))
        || (name == "kubectl" && action == "delete")
        || (name == "docker"
            && (matches!(action, "rm" | "rmi")
                || (action == "container"
                    && args.get(action_index + 1).is_some_and(|arg| arg == "rm"))
                || (action == "compose" && {
                    let compose_args = &args[action_index + 1..];
                    compose_args
                        .get(positional_index(
                            compose_args,
                            &[
                                "-f",
                                "--file",
                                "-p",
                                "--project-name",
                                "--env-file",
                                "--profile",
                                "--project-directory",
                            ],
                        ))
                        .is_some_and(|arg| arg == "down")
                })))
        || (name == "firewall-cmd"
            && args.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "--reload" | "--complete-reload" | "--runtime-to-permanent"
                ) || [
                    "--add-",
                    "--remove-",
                    "--new-",
                    "--delete-",
                    "--set-",
                    "--change-interface",
                ]
                .iter()
                .any(|prefix| arg.starts_with(prefix))
            }))
        || (matches!(name.as_str(), "iptables" | "ip6tables")
            && has(&[
                "-A",
                "-D",
                "-I",
                "-R",
                "-F",
                "-X",
                "-P",
                "-N",
                "-E",
                "-Z",
                "--append",
                "--delete",
                "--insert",
                "--replace",
                "--flush",
                "--zero",
                "--policy",
                "--new-chain",
                "--delete-chain",
                "--rename-chain",
            ]))
    {
        return RiskLevel::High;
    }
    if name == "date" {
        let mutates_clock = args.iter().any(|arg| {
            arg == "-s"
                || arg == "--set"
                || arg.starts_with("--set=")
                || (!arg.starts_with("--") && arg.starts_with('-') && arg[1..].contains('s'))
        });
        return if mutates_clock {
            RiskLevel::Medium
        } else {
            RiskLevel::Low
        };
    }
    if name == "hostname" {
        let mutates_hostname = args.iter().any(|arg| {
            !arg.starts_with('-')
                || arg == "-F"
                || arg == "--file"
                || arg.starts_with("--file=")
        });
        return if mutates_hostname {
            RiskLevel::Medium
        } else {
            RiskLevel::Low
        };
    }
    if matches!(name.as_str(), "pwd" | "ls" | "whoami") {
        RiskLevel::Low
    } else {
        RiskLevel::Medium
    }
}

fn command_name(token: &str) -> &str {
    token.rsplit(['/', '\\']).next().unwrap_or(token)
}
fn positional_index(args: &[String], value_options: &[&str]) -> usize {
    let mut index = 0;
    while let Some(option) = args.get(index).filter(|arg| arg.starts_with('-')) {
        index += if value_options.contains(&option.as_str()) {
            2
        } else {
            1
        };
    }
    index.min(args.len())
}
fn risk_rank(level: &RiskLevel) -> u8 {
    match level {
        RiskLevel::Low => 0,
        RiskLevel::Medium => 1,
        RiskLevel::High => 2,
        RiskLevel::Critical => 3,
    }
}

// A risk heuristic, not a shell sandbox. Keep quoted data/comments out of command
// matching, but assess executable substitutions and shell -c/eval contents separately.
fn shell_commands(script: &str) -> (Vec<ShellCommand>, Vec<String>) {
    let chars: Vec<char> = script.chars().collect();
    let mut commands = Vec::new();
    let mut expansions = Vec::new();
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut unquoted_redirect_at: Option<usize> = None;
    let mut quote = None;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '\\' && quote != Some('\'') {
            if let Some(next) = chars.get(index + 1) {
                if *next != '\n' && *next != '\r' {
                    word.push(*next);
                }
                index += 2;
                continue;
            }
        }
        if quote != Some('\'') && (c == '`' || (c == '$' && chars.get(index + 1) == Some(&'('))) {
            let start = index + if c == '`' { 1 } else { 2 };
            let end = expansion_end(&chars, start, if c == '`' { '`' } else { ')' });
            expansions.push(chars[start..end].iter().collect());
            word.push_str("__expansion__");
            index = (end + 1).min(chars.len());
            continue;
        }
        if let Some(delimiter) = quote {
            if c == delimiter {
                quote = None;
            } else {
                word.push(c);
            }
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if c == '#' && word.is_empty() {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        } else if c == '&' && chars.get(index + 1) == Some(&'>') {
            if !word.is_empty() && unquoted_redirect_at.is_none() {
                tokens.push(ShellToken {
                    text: std::mem::take(&mut word),
                    unquoted_redirect_at: None,
                });
            }
            unquoted_redirect_at.get_or_insert(word.len());
            word.push('&');
            word.push('>');
            index += 2;
            continue;
        } else if c == '>' && chars.get(index + 1) == Some(&'|') {
            unquoted_redirect_at.get_or_insert(word.len());
            word.push('>');
            word.push('|');
            index += 2;
            continue;
        } else if matches!(c, '<' | '>') {
            unquoted_redirect_at.get_or_insert(word.len());
            word.push(c);
        } else if c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '{' | '}') {
            if !word.is_empty() {
                tokens.push(ShellToken {
                    text: std::mem::take(&mut word),
                    unquoted_redirect_at: unquoted_redirect_at.take(),
                });
            }
            let is_logical_or = c == '|' && chars.get(index + 1) == Some(&'|');
            let is_pipe = c == '|' && !is_logical_or;
            if is_logical_or {
                index += 1;
            }
            if matches!(c, '\n' | '\r' | ';' | '|' | '&' | '(' | ')' | '{' | '}')
                && !tokens.is_empty()
            {
                commands.push(ShellCommand {
                    tokens: std::mem::take(&mut tokens),
                    piped_to_next: is_pipe,
                });
            }
        } else {
            word.push(c);
        }
        index += 1;
    }
    if !word.is_empty() {
        tokens.push(ShellToken {
            text: word,
            unquoted_redirect_at,
        });
    }
    if !tokens.is_empty() {
        commands.push(ShellCommand {
            tokens,
            piped_to_next: false,
        });
    }
    (commands, expansions)
}

fn expansion_end(chars: &[char], start: usize, terminator: char) -> usize {
    let mut nesting: usize = 0;
    let mut quote = None;
    let mut index = start;
    while index < chars.len() {
        let c = chars[index];
        if c == '\\' && quote != Some('\'') {
            index += 2;
            continue;
        }
        if quote.is_none() && c == terminator && nesting == 0 {
            return index;
        }
        if let Some(delimiter) = quote {
            if c == delimiter {
                quote = None;
            }
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if c == '(' {
            nesting += 1;
        } else if c == ')' {
            nesting = nesting.saturating_sub(1);
        }
        index += 1;
    }
    chars.len()
}
