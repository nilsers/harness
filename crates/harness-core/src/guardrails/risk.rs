use std::path::Path;

use tree_sitter::{Node, Parser};

use super::workspace::{path_inside_root, resolve_operand, workspace_root};

pub(super) fn classify_bash_risk(payload: &str, workdir: &Path) -> super::CommandRisk {
    let lower = payload.to_ascii_lowercase();
    if let Some(reason) = ast_bash_risk(payload, workdir) {
        return super::CommandRisk::HighRisk { reason };
    }
    substring_bash_risk(&lower, workdir)
}

pub(super) fn classify_python_risk(payload: &str, workdir: &Path) -> super::CommandRisk {
    let lower = payload.to_ascii_lowercase();
    if let Some(reason) = ast_python_risk(payload, workdir) {
        return super::CommandRisk::HighRisk { reason };
    }
    substring_python_risk(&lower, workdir)
}

const SHARED_REASON: &str = "Access to sensitive credentials or key paths detected";

fn substring_bash_risk(lower: &str, workdir: &Path) -> super::CommandRisk {
    if contains_command_token(lower, "sudo") || contains_command_token(lower, "doas") {
        return super::CommandRisk::HighRisk {
            reason: "Privilege escalation (`sudo`/`doas`) detected",
        };
    }

    if is_destructive_rm(lower, workdir) {
        return super::CommandRisk::HighRisk {
            reason: "Destructive recursive delete (`rm -rf`) detected",
        };
    }

    if contains_command_token(lower, "mkfs")
        || lower.contains("mkfs.")
        || (contains_command_token(lower, "dd") && lower.contains("of="))
    {
        return super::CommandRisk::HighRisk {
            reason: "Raw disk or filesystem write (`mkfs`/`dd`) detected",
        };
    }

    if contains_command_token(lower, "shutdown")
        || contains_command_token(lower, "reboot")
        || lower.contains("kill -9 -1")
        || lower.contains("killall ")
    {
        return super::CommandRisk::HighRisk {
            reason: "System shutdown or mass process kill detected",
        };
    }

    if (lower.contains("curl ") || lower.contains("wget "))
        && (lower.contains("| sh")
            || lower.contains("| bash")
            || lower.contains("| zsh")
            || lower.contains("|sh")
            || lower.contains("|bash"))
    {
        return super::CommandRisk::HighRisk {
            reason: "Remote script piped directly into a shell",
        };
    }

    if lower.contains("git push") && (lower.contains(" --force") || lower.contains(" -f")) {
        return super::CommandRisk::HighRisk {
            reason: "Force-pushing git history (`git push --force`)",
        };
    }

    if lower.contains("git reset") && lower.contains("--hard") {
        return super::CommandRisk::HighRisk {
            reason: "Hard git reset discards uncommitted work (`git reset --hard`)",
        };
    }
    if lower.contains("git clean") && (lower.contains(" -f") || lower.contains("--force")) {
        return super::CommandRisk::HighRisk {
            reason: "Git clean force deletes untracked files (`git clean -f`)",
        };
    }

    if lower.contains("chmod -r 777") || lower.contains("chmod 777 /") {
        return super::CommandRisk::HighRisk {
            reason: "Overly permissive `chmod 777` detected",
        };
    }

    if references_sensitive_path(lower) {
        return super::CommandRisk::HighRisk {
            reason: SHARED_REASON,
        };
    }

    super::CommandRisk::Safe
}

fn substring_python_risk(lower: &str, workdir: &Path) -> super::CommandRisk {
    if lower.contains("shutil.rmtree") && !rmtree_targets_inside_workspace(lower, workdir) {
        return super::CommandRisk::HighRisk {
            reason: "Recursive directory deletion (`shutil.rmtree`) detected",
        };
    }
    if references_sensitive_path(lower) {
        return super::CommandRisk::HighRisk {
            reason: SHARED_REASON,
        };
    }
    if lower.contains("os.system(") || lower.contains("subprocess.") {
        if let super::CommandRisk::HighRisk { reason } = substring_bash_risk(lower, workdir) {
            return super::CommandRisk::HighRisk { reason };
        }
    }
    super::CommandRisk::Safe
}

/// True when a destructive `rm -rf` targets only the workspace.
///
/// Every non-flag operand must resolve inside the workspace root; if any
/// operand escapes (or the workspace cannot be determined), the command
/// stays high-risk.
fn is_destructive_rm(lower: &str, workdir: &Path) -> bool {
    if !contains_command_token(lower, "rm") {
        return false;
    }
    let destructive_flags = lower.contains(" -rf")
        || lower.contains(" -fr")
        || lower.contains("'-rf'")
        || lower.contains("\"-rf\"")
        || lower.contains("'-fr'")
        || lower.contains("\"-fr\"")
        || (lower.contains(" -r") && lower.contains(" -f"))
        || (lower.contains(" --recursive") && lower.contains(" --force"));
    if !destructive_flags {
        return false;
    }
    !rm_targets_inside_workspace(lower, workdir)
}

/// True when every operand of the `rm` invocation resolves inside the workspace.
fn rm_targets_inside_workspace(lower: &str, workdir: &Path) -> bool {
    let root = workspace_root(workdir);
    let mut operands = Vec::new();
    let mut in_rm = false;
    for token in lower.split_whitespace() {
        if token == "rm" {
            in_rm = true;
            continue;
        }
        if !in_rm {
            continue;
        }
        if token.starts_with('-') {
            continue;
        }
        if token.contains('=') || token.starts_with("&&") || token.starts_with("||") {
            break;
        }
        operands.push(token);
    }
    if operands.is_empty() {
        return false;
    }
    operands.iter().all(|operand| {
        let resolved = resolve_operand(operand.trim_matches(|c| c == '\'' || c == '"'), &root);
        path_inside_root(&resolved, &root)
    })
}

/// True when every string-literal argument of `shutil.rmtree` resolves inside
/// the workspace.
fn rmtree_targets_inside_workspace(lower: &str, workdir: &Path) -> bool {
    let root = workspace_root(workdir);
    let Some(idx) = lower.find("shutil.rmtree") else {
        return false;
    };
    let rest = &lower[idx + "shutil.rmtree".len()..];
    let Some(open) = rest.find('(') else {
        return false;
    };
    let args = &rest[open + 1..];
    let close = args.find(')').unwrap_or(args.len());
    let args = &args[..close];

    let mut targets = Vec::new();
    let mut chars = args.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' || c == '\'' {
            let quote = c;
            let mut lit = String::new();
            for c2 in chars.by_ref() {
                if c2 == quote {
                    break;
                }
                lit.push(c2);
            }
            if !lit.is_empty() {
                targets.push(lit);
            }
        }
    }
    if targets.is_empty() {
        return false;
    }
    targets.iter().all(|target| {
        let resolved = resolve_operand(target, &root);
        path_inside_root(&resolved, &root)
    })
}

fn references_sensitive_path(lower: &str) -> bool {
    const SENSITIVE_PATTERNS: &[&str] = &[
        "~/.ssh",
        "/.ssh/",
        "id_rsa",
        "id_ed25519",
        "~/.aws",
        "/.aws/",
        "~/.gnupg",
        "/.gnupg/",
        "/etc/shadow",
        "/etc/sudoers",
    ];
    SENSITIVE_PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn contains_command_token(lower: &str, token: &str) -> bool {
    lower
        .split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    ';' | '&' | '|' | '(' | ')' | '[' | ']' | ',' | '\'' | '"' | '`' | '\n'
                )
        })
        .any(|part| part == token)
}

fn node_text<'a>(node: Node<'a>, src: &'a str) -> &'a str {
    &src[node.start_byte()..node.end_byte()]
}

/// Parses `payload` as bash and returns the first high-risk reason found by
/// the AST walk. `None` means the AST found nothing; dynamic or
/// unresolvable shapes fall back to the substring backstop.
fn ast_bash_risk(payload: &str, workdir: &Path) -> Option<&'static str> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(payload, None)?;
    let mut state = BashAstState {
        payload,
        workdir,
        conservative: false,
        reason: None,
    };
    visit_bash_nodes(tree.root_node(), &mut state);
    if state.conservative {
        return substring_bash_risk(&payload.to_ascii_lowercase(), workdir).high_risk_reason();
    }
    state.reason
}

trait HighRiskReason {
    fn high_risk_reason(self) -> Option<&'static str>;
}

impl HighRiskReason for super::CommandRisk {
    fn high_risk_reason(self) -> Option<&'static str> {
        match self {
            super::CommandRisk::Safe => None,
            super::CommandRisk::HighRisk { reason } => Some(reason),
        }
    }
}

struct BashAstState<'a> {
    payload: &'a str,
    workdir: &'a Path,
    conservative: bool,
    reason: Option<&'static str>,
}

impl<'a> BashAstState<'a> {
    fn flag(&mut self, reason: &'static str) {
        if self.reason.is_none() {
            self.reason = Some(reason);
        }
    }
}

fn visit_bash_nodes(node: Node, state: &mut BashAstState<'_>) -> bool {
    if node.is_error() || node.is_missing() {
        state.conservative = true;
        return state.reason.is_some();
    }
    if node.kind() == "command" {
        check_bash_command(node, state);
        if state.reason.is_some() {
            return true;
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if visit_bash_nodes(child, state) {
            return true;
        }
    }
    false
}

fn check_bash_command(node: Node, state: &mut BashAstState<'_>) {
    let mut name: Option<&str> = None;
    let mut args: Vec<&str> = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "command_name" => name = Some(node_text(child, state.payload).trim()),
            "word" | "number" => args.push(node_text(child, state.payload).trim()),
            "file_redirect" | "heredoc_redirect" => {
                let mut inner = child.walk();
                for op in child.children(&mut inner) {
                    if matches!(op.kind(), ">>" | ">") && args.contains(&"/dev") {
                        state.flag("Writing directly to a device node (`>` to `/dev`) detected");
                    }
                }
            }
            "raw_string"
            | "simple_expansion"
            | "expansion"
            | "transformed_string"
            | "command_substitution"
            | "process_substitution"
            | "regex"
            | "concatenation"
            | "variable_assignment"
            | "translated_string" => {
                state.conservative = true;
            }
            _ => {}
        }
    }

    let Some(name) = name else { return };
    if matches!(name, "sudo" | "doas") {
        state.flag("Privilege escalation (`sudo`/`doas`) detected");
        return;
    }
    if name == "mkfs" || name.starts_with("mkfs.") {
        state.flag("Raw disk or filesystem write (`mkfs`/`dd`) detected");
        return;
    }
    if name == "dd" && args.iter().any(|a| a.starts_with("of=")) {
        state.flag("Raw disk or filesystem write (`mkfs`/`dd`) detected");
        return;
    }
    if matches!(
        name,
        "shutdown" | "reboot" | "killall" | "halt" | "poweroff"
    ) {
        state.flag("System shutdown or mass process kill detected");
        return;
    }
    if name == "kill" && args.contains(&"-9") && args.contains(&"-1") {
        state.flag("System shutdown or mass process kill detected");
        return;
    }
    if name == "eval" || name == "exec" {
        state.flag("Dynamic command execution (`eval`/`exec`) detected");
        return;
    }
    if name == "xargs" && args.contains(&"rm") {
        state.flag("Destructive command via `xargs` detected");
        return;
    }
    if name == "rm" && args.iter().any(|a| is_rm_force_flags(a)) {
        if operands_inside_workspace(&args, state.workdir) {
            return;
        }
        state.flag("Destructive recursive delete (`rm -rf`) detected");
        return;
    }
    if name == "git" {
        if let Some(sub) = args.iter().find(|a| !a.starts_with('-')) {
            match *sub {
                "push" => {
                    if args.iter().any(|a| {
                        *a == "--force" || *a == "-f" || a.starts_with("--force-with-lease")
                    }) {
                        state.flag("Force-pushing git history (`git push --force`)");
                    }
                }
                "reset" => {
                    if args.contains(&"--hard") {
                        state.flag("Hard git reset discards uncommitted work (`git reset --hard`)");
                    }
                }
                "clean" => {
                    if args
                        .iter()
                        .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('f'))
                    {
                        state.flag("Git clean force deletes untracked files (`git clean -f`)");
                    }
                }
                _ => {}
            }
        }
    }
    if name == "chmod" && args.contains(&"777") && args.contains(&"/") {
        state.flag("Overly permissive `chmod 777` detected");
    }
}

fn is_rm_force_flags(arg: &str) -> bool {
    if !arg.starts_with('-') || arg == "-" || arg.starts_with("--") {
        return false;
    }
    let body = &arg[1..];
    body.contains('r') && body.contains('f')
}

fn operands_inside_workspace(args: &[&str], workdir: &Path) -> bool {
    let root = workspace_root(workdir);
    let operands: Vec<&str> = args
        .iter()
        .copied()
        .filter(|a| !a.starts_with('-'))
        .filter(|a| !a.is_empty())
        .collect();
    if operands.is_empty() {
        return false;
    }
    operands.iter().all(|operand| {
        let resolved = resolve_operand(operand.trim_matches(|c| c == '\'' || c == '"'), &root);
        path_inside_root(&resolved, &root)
    })
}

/// Parses `payload` as Python and returns the first high-risk reason found
/// by the AST walk. `None` means the AST found nothing; dynamic shapes fall
/// back to the substring backstop.
fn ast_python_risk(payload: &str, workdir: &Path) -> Option<&'static str> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(payload, None)?;
    let mut state = PythonAstState {
        payload,
        workdir,
        conservative: false,
        reason: None,
        aliases: Vec::new(),
    };
    visit_python_nodes(tree.root_node(), &mut state);
    if state.conservative && state.reason.is_none() {
        return substring_python_risk(&payload.to_ascii_lowercase(), workdir).high_risk_reason();
    }
    state.reason
}

struct PythonAstState<'a> {
    payload: &'a str,
    workdir: &'a Path,
    conservative: bool,
    reason: Option<&'static str>,
    aliases: Vec<(String, String)>,
}

impl<'a> PythonAstState<'a> {
    fn flag(&mut self, reason: &'static str) {
        if self.reason.is_none() {
            self.reason = Some(reason);
        }
    }
}

fn visit_python_nodes(node: Node, state: &mut PythonAstState<'_>) -> bool {
    if node.is_error() || node.is_missing() {
        state.conservative = true;
        return state.reason.is_some();
    }
    match node.kind() {
        "import_statement" | "aliased_import" => {
            collect_python_aliases(node, state.payload, &mut state.aliases);
        }
        "call" => {
            check_python_call(node, state);
            if state.reason.is_some() {
                return true;
            }
        }

        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if visit_python_nodes(child, state) {
            return true;
        }
    }
    false
}

fn collect_python_aliases(node: Node, src: &str, aliases: &mut Vec<(String, String)>) {
    match node.kind() {
        "aliased_import" => {
            let mut cursor = node.walk();
            let mut parts: Vec<&str> = Vec::new();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "dotted_name" | "identifier" => parts.push(node_text(child, src)),
                    _ => {}
                }
            }
            if parts.len() == 2 {
                let real = parts[0].to_string();
                let alias = parts[1].to_string();
                aliases.push((alias, real));
            }
        }
        "import_statement" | "import_from_statement" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                collect_python_aliases(child, src, aliases);
            }
        }
        _ => {}
    }
}

fn check_python_call(node: Node, state: &mut PythonAstState<'_>) -> Option<()> {
    let function = node.child_by_field_name("function")?;
    if function.kind() == "identifier" {
        let name = node_text(function, state.payload);
        if matches!(name, "eval" | "exec") {
            state.flag("Dynamic code execution (`eval`/`exec`) detected");
            return Some(());
        }
        if matches!(name, "getattr" | "__import__") {
            state.flag("Dynamic attribute access (`getattr`/`__import__`) detected");
        }
        return None;
    }
    if function.kind() != "attribute" {
        return None;
    }
    let mut cursor = function.walk();
    let attr = function
        .children(&mut cursor)
        .filter(|c| c.kind() == "identifier")
        .last()?;
    let attr_name = node_text(attr, state.payload).to_ascii_lowercase();
    let obj = function.child_by_field_name("object")?;
    let module = simple_dotted_name(obj, state.payload)?;
    let module = resolve_python_alias(module, state);

    if module == "os"
        && matches!(
            attr_name.as_str(),
            "system" | "popen" | "exec" | "execl" | "execv" | "execve"
        )
    {
        let args = command_strings_in_call(node, state.payload);
        if let Some(reason) = analyze_embedded_command(&args, state.workdir) {
            state.flag(reason);
            return Some(());
        }
        state.conservative = true;
    }
    if module == "subprocess" && !attr_name.is_empty() {
        let args = command_strings_in_call(node, state.payload);
        if let Some(reason) = analyze_embedded_command(&args, state.workdir) {
            state.flag(reason);
            return Some(());
        }
        if args.is_empty() {
            state.flag("Shell execution via `subprocess` with non-literal arguments detected");
            return Some(());
        }
        state.conservative = true;
    }
    if module == "shutil" && attr_name == "rmtree" {
        let Some(first_arg) = first_call_argument(node) else {
            state.conservative = true;
            return None;
        };
        let Some(target) = literal_string(first_arg, state.payload) else {
            state.conservative = true;
            return None;
        };
        let root = workspace_root(state.workdir);
        let resolved = resolve_operand(&target, &root);
        if path_inside_root(&resolved, &root) {
            return None;
        }
        state.flag("Recursive directory deletion (`shutil.rmtree`) detected");
        return Some(());
    }
    None
}

/// Collects string-literal arguments of a call node into command lines.
fn command_strings_in_call(node: Node, src: &str) -> Vec<String> {
    fn walk(node: Node, src: &str, out: &mut Vec<String>) {
        if node.kind() == "string" {
            if let Some(text) = literal_string(node, src) {
                out.push(text);
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk(child, src, out);
        }
    }
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "argument_list" {
            walk(child, src, &mut out);
        }
    }
    out
}

/// Re-runs the bash risk classifier on embedded command strings.
fn analyze_embedded_command(args: &[String], workdir: &Path) -> Option<&'static str> {
    for arg in args {
        if let Some(reason) = ast_bash_risk(arg, workdir) {
            return Some(reason);
        }
        let lower = arg.to_ascii_lowercase();
        if let Some(reason) = substring_bash_risk(&lower, workdir).high_risk_reason() {
            return Some(reason);
        }
    }
    None
}

fn resolve_python_alias(module: &str, state: &PythonAstState<'_>) -> String {
    for (alias, real) in &state.aliases {
        if module == alias {
            return real.clone();
        }
        if let Some(rest) = module.strip_prefix(&format!("{alias}.")) {
            return format!("{real}.{rest}");
        }
    }
    module.to_string()
}

fn simple_dotted_name<'a>(node: Node<'a>, src: &'a str) -> Option<&'a str> {
    let text = node_text(node, src);
    if text
        .chars()
        .all(|c| c.is_alphanumeric() || c == '.' || c == '_')
    {
        Some(text)
    } else {
        None
    }
}

fn first_call_argument<'a>(node: Node<'a>) -> Option<Node<'a>> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "argument_list" {
            let mut inner = child.walk();
            for arg in child.children(&mut inner) {
                if !matches!(
                    arg.kind(),
                    "(" | ")" | "," | "list_splat" | "dictionary_splat"
                ) {
                    return Some(arg);
                }
            }
        }
    }
    None
}

fn literal_string(node: Node, src: &str) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "string_content" {
            return Some(node_text(child, src).to_string());
        }
    }
    None
}
