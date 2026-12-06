//! Installing a hook the way the repository already manages them: husky, lefthook,
//! pre-commit, `core.hooksPath`, or the hooks directory of git itself.
//!
//! What is written is always marked, so that a later run can find and update it, and always
//! does nothing on a machine without annals, since managers' files are committed.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use yaml_serde::Value;

use super::{Hook, io_error};
use crate::run;
use crate::{GitError, Repo};

const LEFTHOOK_FILES: [&str; 4] = [
    "lefthook.yml",
    "lefthook.yaml",
    ".lefthook.yml",
    ".lefthook.yaml",
];
const PRE_COMMIT_FILE: &str = ".pre-commit-config.yaml";
const HUSKY_DIR: &str = ".husky";
const SHEBANG: &str = "#!/bin/sh\n";

/// What runs a repository's hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookManager {
    Husky,
    /// With its config file.
    Lefthook(PathBuf),
    /// With its config file.
    PreCommit(PathBuf),
    /// The directory `core.hooksPath` names.
    HooksPath {
        directory: PathBuf,
        /// Set outside this repository's own config, so that it is shared with others.
        shared: bool,
    },
    /// The `hooks` directory of the git directory all worktrees share.
    Git(PathBuf),
}

impl fmt::Display for HookManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Husky => f.write_str("husky"),
            Self::Lefthook(_) => f.write_str("lefthook"),
            Self::PreCommit(_) => f.write_str("pre-commit"),
            Self::HooksPath { directory, .. } => {
                write!(f, "core.hooksPath ({})", directory.display())
            }
            Self::Git(directory) => write!(f, "{}", directory.display()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookState {
    Absent,
    /// Installed, but not as this version writes it.
    Outdated,
    Current,
    /// It cannot be installed safely; the text says why and what to add by hand.
    Manual(String),
}

/// One hook in one manager: what is there, and what installing would write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookInstall {
    pub hook: Hook,
    pub file: PathBuf,
    pub state: HookState,
    /// The whole new file, when the state is `Absent` or `Outdated`.
    content: Option<String>,
    /// Whether the file is a script git or the manager runs itself.
    script: bool,
    /// Whether the file belongs to the worktree, to be committed with it.
    pub in_worktree: bool,
    /// What else it takes before the manager runs the hook.
    pub follow_up: Option<String>,
}

impl HookInstall {
    /// Writes the file, if there is anything to write.
    pub fn write(&self) -> Result<(), GitError> {
        let Some(content) = &self.content else {
            return Ok(());
        };
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent).map_err(io_error(parent))?;
        }
        fs::write(&self.file, content).map_err(io_error(&self.file))?;
        if self.script {
            make_executable(&self.file).map_err(io_error(&self.file))?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt as _;

    Ok(fs::metadata(path)?.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> io::Result<bool> {
    Ok(true)
}

impl Repo {
    pub fn hook_manager(&self) -> Result<HookManager, GitError> {
        let configured = self.hooks_path()?;
        let husky = configured.as_ref().is_some_and(|(directory, _)| {
            directory
                .components()
                .any(|part| part.as_os_str() == HUSKY_DIR)
        });
        if husky || self.root().join(HUSKY_DIR).is_dir() {
            return Ok(HookManager::Husky);
        }
        let found = |name: &str| Some(self.root().join(name)).filter(|path| path.is_file());
        if let Some(config) = LEFTHOOK_FILES.iter().find_map(|name| found(name)) {
            return Ok(HookManager::Lefthook(config));
        }
        if let Some(config) = found(PRE_COMMIT_FILE) {
            return Ok(HookManager::PreCommit(config));
        }
        Ok(match configured {
            Some((directory, scope)) => HookManager::HooksPath {
                shared: !matches!(scope.as_str(), "local" | "worktree"),
                directory,
            },
            None => HookManager::Git(self.common_dir().join("hooks")),
        })
    }

    /// `core.hooksPath` as an absolute path, with the scope that sets it.
    fn hooks_path(&self) -> Result<Option<(PathBuf, String)>, GitError> {
        let mut command = self.git();
        command.args([
            "config",
            "--show-scope",
            "--path",
            "--get",
            "core.hooksPath",
        ]);
        let Some(line) = run::optional_line(&mut command, "config")? else {
            return Ok(None);
        };
        let (scope, value) = line
            .split_once('\t')
            .ok_or_else(|| run::parse_error("config --show-scope", line.as_bytes()))?;
        if value.is_empty() {
            return Ok(None);
        }
        // Git resolves a relative path against the directory hooks run in, the root.
        Ok(Some((self.root().join(value), scope.to_owned())))
    }

    /// How `hook` stands under `manager`, and what installing it would write.
    pub fn plan_hook(&self, manager: &HookManager, hook: Hook) -> Result<HookInstall, GitError> {
        let shims_installed = || self.common_dir().join("hooks").join(hook.name()).is_file();
        let (file, script, follow_up) = match manager {
            HookManager::Husky => {
                let active = self.hooks_path()?.is_some();
                let follow_up = (!active).then(|| {
                    "husky is not active in this clone yet: install the package dependencies"
                        .to_owned()
                });
                (
                    self.root().join(HUSKY_DIR).join(hook.name()),
                    true,
                    follow_up,
                )
            }
            HookManager::Lefthook(config) => {
                let follow_up = (!shims_installed()).then(|| "run `lefthook install`".to_owned());
                (config.clone(), false, follow_up)
            }
            HookManager::PreCommit(config) => {
                let follow_up = (!shims_installed())
                    .then(|| format!("run `pre-commit install --hook-type {hook}`"));
                (config.clone(), false, follow_up)
            }
            HookManager::HooksPath { directory, .. } | HookManager::Git(directory) => {
                (directory.join(hook.name()), true, None)
            }
        };
        let in_worktree = file.starts_with(self.root()) && !file.starts_with(self.common_dir());
        let mut install = HookInstall {
            hook,
            file,
            state: HookState::Current,
            content: None,
            script,
            in_worktree,
            follow_up,
        };
        if let HookManager::HooksPath { directory, shared } = manager {
            let ours =
                directory.starts_with(self.root()) || directory.starts_with(self.common_dir());
            if *shared && !ours {
                install.state = HookState::Manual(format!(
                    "core.hooksPath points at {}, which other repositories share. Add `annals \
                     hook {hook} \"$@\"` to its {hook} script yourself",
                    directory.display()
                ));
                return Ok(install);
            }
            if directory.exists() && !directory.is_dir() {
                install.state = HookState::Manual(format!(
                    "core.hooksPath is {}, which is not a directory, so hooks are turned off",
                    directory.display()
                ));
                return Ok(install);
            }
        }
        let existing = match fs::read(&install.file) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Some(text),
                Err(_) => {
                    install.state = HookState::Manual(manual(&install.file, hook, "is not text"));
                    return Ok(install);
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(io_error(&install.file)(error)),
        };
        let edited = match manager {
            HookManager::Lefthook(_) => lefthook(existing.as_deref().unwrap_or_default(), hook),
            HookManager::PreCommit(_) => pre_commit(existing.as_deref().unwrap_or_default(), hook),
            _ => {
                // Git skips such a script, and making it executable would turn it on.
                let disabled = match &existing {
                    Some(text) if !matches!(manager, HookManager::Husky) => {
                        !text.contains(&start_marker(hook))
                            && !is_executable(&install.file).map_err(io_error(&install.file))?
                    }
                    _ => false,
                };
                if disabled {
                    Err("is not executable, so git ignores it")
                } else {
                    shell(existing.as_deref(), hook)
                }
            }
        };
        match edited {
            Ok(None) => {}
            Ok(Some(content)) => {
                let installed = existing
                    .as_deref()
                    .is_some_and(|text| text.contains(&start_marker(hook)));
                install.state = if installed {
                    HookState::Outdated
                } else {
                    HookState::Absent
                };
                install.content = Some(content);
            }
            Err(reason) => install.state = HookState::Manual(manual(&install.file, hook, reason)),
        }
        Ok(install)
    }
}

fn manual(file: &Path, hook: Hook, reason: &str) -> String {
    format!(
        "{} {reason}. Make it run `annals hook {hook}` with git's arguments and input yourself",
        file.display()
    )
}

fn start_marker(hook: Hook) -> String {
    format!("# >>> annals {hook} >>>")
}

fn end_marker(hook: Hook) -> String {
    format!("# <<< annals {hook} <<<")
}

/// The lines from the start marker to the end marker, as a range of line numbers.
fn marked(lines: &[&str], hook: Hook) -> Result<Option<(usize, usize)>, &'static str> {
    let at = |marker: String| lines.iter().position(|line| line.trim() == marker);
    match (at(start_marker(hook)), at(end_marker(hook))) {
        (None, None) => Ok(None),
        (Some(start), Some(end)) if start < end => Ok(Some((start, end))),
        _ => Err("has an unmatched annals marker"),
    }
}

/// Whether someone has already added the command themselves.
fn runs_it(text: &str, hook: Hook) -> bool {
    let command = format!("annals hook {hook}");
    text.lines()
        .any(|line| !line.trim_start().starts_with('#') && line.contains(&command))
}

fn spliced(lines: &[&str], from: usize, to: usize, new: &str) -> String {
    let mut text: String = lines[..from].concat();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(new);
    text.push_str(&lines[to..].concat());
    text
}

fn shell_block(hook: Hook) -> String {
    let body = match hook {
        // The block reads git's input, so it hands a copy on to whatever follows it. Only
        // status 1, a deliberate block, stops the push.
        Hook::PrePush => {
            "\
# Managed by `annals setup`: names the Documents that a push leaves stale.
if command -v annals >/dev/null 2>&1; then
  annals_refs=$(cat)
  printf '%s\\n' \"$annals_refs\" | annals hook pre-push \"$@\" || { [ \"$?\" -ne 1 ] || exit 1; }
  if [ -n \"$annals_refs\" ]; then
    exec <<ANNALS_REFS
$annals_refs
ANNALS_REFS
  else
    exec </dev/null
  fi
fi
"
        }
        Hook::PostCommit => {
            "\
# Managed by `annals setup`: a Journal Entry for each commit.
if command -v annals >/dev/null 2>&1; then
  annals hook post-commit || true
fi
"
        }
    };
    format!("{}\n{body}{}\n", start_marker(hook), end_marker(hook))
}

fn is_shell(shebang: &str) -> bool {
    shebang
        .split(['/', ' '])
        .any(|word| matches!(word.trim(), "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash"))
}

/// The new text of a shell script, or `None` if it needs no change. The block goes at the
/// top, because a script may well end in `exit` or `exec`.
fn shell(existing: Option<&str>, hook: Hook) -> Result<Option<String>, &'static str> {
    let block = shell_block(hook);
    let Some(text) = existing else {
        return Ok(Some(format!("{SHEBANG}{block}")));
    };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if let Some((start, end)) = marked(&lines, hook)? {
        let new = spliced(&lines, start, end + 1, &block);
        return Ok((new != text).then_some(new));
    }
    if runs_it(text, hook) {
        return Ok(None);
    }
    let mut at = 0;
    if let Some(first) = lines.first().filter(|line| line.starts_with("#!")) {
        if !is_shell(first) {
            return Err("is not a shell script");
        }
        at = 1;
    }
    // husky 8 re-runs the script from this line, which would run anything above it twice.
    if let Some(sourced) = lines
        .iter()
        .position(|line| !line.trim_start().starts_with('#') && line.contains("husky.sh"))
    {
        at = at.max(sourced + 1);
    }
    Ok(Some(spliced(&lines, at, at, &block)))
}

fn command_of(hook: Hook) -> String {
    let arguments = match hook {
        Hook::PrePush => " {0}",
        Hook::PostCommit => "",
    };
    format!("command -v annals >/dev/null 2>&1 || exit 0; annals hook {hook}{arguments}")
}

/// A YAML list or mapping entry between markers, at `indent`.
fn yaml_block(hook: Hook, indent: usize, lines: &[String]) -> String {
    let pad = " ".repeat(indent);
    std::iter::once(&start_marker(hook))
        .chain(lines)
        .chain(std::iter::once(&end_marker(hook)))
        .map(|line| format!("{pad}{line}\n"))
        .collect()
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn says_something(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty() && !line.starts_with('#')
}

/// The value written on the line of `key:` at `indent`, if the line is that key.
fn key_value<'a>(line: &'a str, indent: usize, key: &str) -> Option<&'a str> {
    if indent_of(line) != indent {
        return None;
    }
    let value = line.trim().strip_prefix(key)?.strip_prefix(':')?.trim();
    Some(if value.starts_with('#') { "" } else { value })
}

/// Where the block under the key on line `at` ends.
fn block_end(lines: &[&str], at: usize) -> usize {
    let indent = indent_of(lines[at]);
    lines[at + 1..]
        .iter()
        .position(|line| {
            says_something(line)
                && indent_of(line) <= indent
                // A list may sit at the same indentation as the key that holds it.
                && !(indent_of(line) == indent && line.trim_start().starts_with("- "))
        })
        .map_or(lines.len(), |offset| at + 1 + offset)
}

/// The indentation of the first line under the key on line `at`.
fn child_indent(lines: &[&str], at: usize) -> Option<usize> {
    lines[at + 1..block_end(lines, at)]
        .iter()
        .find(|line| says_something(line))
        .map(|line| indent_of(line))
}

/// Replaces the command in an installed block, if it is not the current one.
fn update(
    text: &str,
    lines: &[&str],
    (start, end): (usize, usize),
    key: &str,
    command: &str,
) -> Option<String> {
    let new: String = lines
        .iter()
        .enumerate()
        .map(|(number, line)| {
            if number > start && number < end && line.trim_start().starts_with(key) {
                format!("{}{key} {command}\n", " ".repeat(indent_of(line)))
            } else {
                (*line).to_owned()
            }
        })
        .collect();
    (new != text).then_some(new)
}

/// The file with a new top-level `key` at its end, holding `block`. The key stays outside
/// the markers, since others may add to it.
fn appended(lines: &[&str], key: &str, block: &str) -> String {
    spliced(lines, lines.len(), lines.len(), &format!("{key}:\n{block}"))
}

/// Refuses an edit that did not leave the YAML meaning what was intended.
fn checked(new: String, holds: impl Fn(&Value) -> bool) -> Result<Option<String>, &'static str> {
    match yaml_serde::from_str::<Value>(&new) {
        Ok(value) if holds(&value) => Ok(Some(new)),
        _ => Err("is laid out in a way that cannot be edited safely"),
    }
}

fn parses(text: &str) -> Result<(), &'static str> {
    yaml_serde::from_str::<Value>(text)
        .map(|_| ())
        .map_err(|_| "is not valid YAML")
}

/// Whether any string anywhere under `value` is a command that runs the hook.
fn mentions(value: &Value, hook: Hook) -> bool {
    match value {
        Value::String(text) => text.contains(&format!("annals hook {hook}")),
        Value::Sequence(items) => items.iter().any(|item| mentions(item, hook)),
        Value::Mapping(map) => map.iter().any(|(_, item)| mentions(item, hook)),
        _ => false,
    }
}

fn lefthook(text: &str, hook: Hook) -> Result<Option<String>, &'static str> {
    parses(text)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let command = format!("'{}'", command_of(hook));
    if let Some(block) = marked(&lines, hook)? {
        return Ok(update(text, &lines, block, "run:", &command));
    }
    if runs_it(text, hook) {
        return Ok(None);
    }
    let settings = |pad: &str| {
        let mut lines = vec![format!("{pad}run: {command}")];
        if hook == Hook::PrePush {
            lines.push(format!("{pad}use_stdin: true"));
        }
        lines
    };
    let named = || {
        let mut entry = vec!["annals:".to_owned()];
        entry.extend(settings("  "));
        entry
    };
    let wrapped = || {
        let mut under = vec!["commands:".to_owned()];
        under.extend(named().into_iter().map(|line| format!("  {line}")));
        under
    };
    let top = lines
        .iter()
        .position(|line| key_value(line, 0, hook.name()).is_some());
    let new = match top {
        None => appended(&lines, hook.name(), &yaml_block(hook, 2, &wrapped())),
        Some(top) => {
            if key_value(lines[top], 0, hook.name()) != Some("") {
                return Err("writes the hook on one line");
            }
            let child = child_indent(&lines, top).unwrap_or(2);
            let under = |key: &str| {
                (top + 1..block_end(&lines, top))
                    .find(|&at| key_value(lines[at], child, key) == Some(""))
            };
            if let Some(at) = under("commands") {
                let indent = child_indent(&lines, at).unwrap_or(child + 2);
                spliced(&lines, at + 1, at + 1, &yaml_block(hook, indent, &named()))
            } else if let Some(at) = under("jobs") {
                let indent = child_indent(&lines, at).unwrap_or(child + 2);
                let mut job = vec!["- name: annals".to_owned()];
                job.extend(settings("  "));
                spliced(&lines, at + 1, at + 1, &yaml_block(hook, indent, &job))
            } else {
                spliced(
                    &lines,
                    top + 1,
                    top + 1,
                    &yaml_block(hook, child, &wrapped()),
                )
            }
        }
    };
    checked(new, |value| {
        value
            .get(hook.name())
            .is_some_and(|section| mentions(section, hook))
    })
}

fn pre_commit(text: &str, hook: Hook) -> Result<Option<String>, &'static str> {
    parses(text)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let entry = format!("sh -c 'command -v annals >/dev/null 2>&1 || exit 0; annals hook {hook}'");
    if let Some(block) = marked(&lines, hook)? {
        return Ok(update(text, &lines, block, "entry:", &entry));
    }
    if runs_it(text, hook) {
        return Ok(None);
    }
    let repo = [
        "- repo: local".to_owned(),
        "  hooks:".to_owned(),
        format!("    - id: annals-{hook}"),
        format!("      name: annals {hook}"),
        format!("      entry: {entry}"),
        "      language: system".to_owned(),
        format!("      stages: [{hook}]"),
        "      always_run: true".to_owned(),
        "      pass_filenames: false".to_owned(),
        // Without it pre-commit hides what a passing hook says.
        "      verbose: true".to_owned(),
    ];
    let top = lines
        .iter()
        .position(|line| key_value(line, 0, "repos").is_some());
    let new = match top {
        None => appended(&lines, "repos", &yaml_block(hook, 2, &repo)),
        Some(top) => {
            if key_value(lines[top], 0, "repos") != Some("") {
                return Err("writes `repos` on one line");
            }
            let indent = child_indent(&lines, top).unwrap_or(2);
            spliced(&lines, top + 1, top + 1, &yaml_block(hook, indent, &repo))
        }
    };
    checked(new, |value| {
        value
            .get("repos")
            .is_some_and(|repos| mentions(repos, hook))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(text: &str) -> Value {
        yaml_serde::from_str(text).unwrap()
    }

    /// Applying an edit twice changes nothing the second time, and keeps every line.
    fn installs(
        edit: fn(&str, Hook) -> Result<Option<String>, &'static str>,
        before: &str,
    ) -> String {
        let mut text = before.to_owned();
        for hook in Hook::ALL {
            text = edit(&text, hook).unwrap().unwrap();
        }
        for hook in Hook::ALL {
            assert_eq!(edit(&text, hook), Ok(None), "{text}");
        }
        for line in before.lines() {
            assert!(
                text.lines().any(|kept| kept == line),
                "{line:?} lost:\n{text}"
            );
        }
        yaml(&text);
        text
    }

    #[test]
    fn lefthook_gains_a_command_wherever_the_hook_is_written() {
        for before in [
            "",
            "# mine\npre-commit:\n  commands:\n    lint:\n      run: lint\n",
            "pre-push:\n  parallel: true\n  commands:\n    test:\n      run: make test\n",
            "pre-push:\n    commands:\n        test:\n            run: make test\npost-commit:\n  commands:\n    x:\n      run: x\n",
            "pre-push:\n  jobs:\n  - name: test\n    run: make test\n",
            "pre-push:\n  jobs:\n    - run: make test\n",
            "pre-push:\n  parallel: true\n",
        ] {
            let text = installs(lefthook, before);
            let value = yaml(&text);
            for hook in Hook::ALL {
                assert!(mentions(value.get(hook.name()).unwrap(), hook), "{text}");
            }
        }
        assert!(lefthook("pre-push: {parallel: true}\n", Hook::PrePush).is_err());
        assert!(lefthook("a: [\n", Hook::PrePush).is_err());
    }

    #[test]
    fn pre_commit_gains_a_local_repository() {
        for before in [
            "",
            "default_stages: [pre-commit]\n",
            "repos:\n- repo: https://example.invalid/hooks\n  rev: v1\n  hooks:\n  - id: x\n",
            "# mine\nrepos:\n    - repo: local\n      hooks:\n          - id: x\n            name: x\n",
        ] {
            let text = installs(pre_commit, before);
            assert!(text.contains("stages: [pre-push]"), "{text}");
            assert!(text.contains("stages: [post-commit]"), "{text}");
        }
        assert!(pre_commit("repos: []\n", Hook::PrePush).is_err());
    }

    #[test]
    fn an_outdated_yaml_block_has_its_command_replaced() {
        let current = lefthook("", Hook::PrePush).unwrap().unwrap();
        let old = current.replace("annals hook pre-push {0}", "annals hook pre-push");
        assert_eq!(lefthook(&old, Hook::PrePush), Ok(Some(current)));
        let current = pre_commit("", Hook::PrePush).unwrap().unwrap();
        let old = current.replace("|| exit 0; ", "&& ");
        assert_eq!(pre_commit(&old, Hook::PrePush), Ok(Some(current)));
    }

    #[test]
    fn a_shell_script_keeps_what_it_had() {
        let before = "#!/usr/bin/env bash\nset -euo pipefail\nexec git lfs pre-push \"$@\"\n";
        let text = shell(Some(before), Hook::PrePush).unwrap().unwrap();
        assert!(text.starts_with("#!/usr/bin/env bash\n# >>> annals pre-push >>>\n"));
        assert!(text.ends_with("set -euo pipefail\nexec git lfs pre-push \"$@\"\n"));
        assert_eq!(shell(Some(&text), Hook::PrePush), Ok(None));
        let old = text.replace("exec </dev/null", "true");
        assert_eq!(shell(Some(&old), Hook::PrePush), Ok(Some(text)));

        let husky = "#!/usr/bin/env sh\n. \"$(dirname -- \"$0\")/_/husky.sh\"\nnpm test\n";
        let text = shell(Some(husky), Hook::PostCommit).unwrap().unwrap();
        assert!(
            text.contains("husky.sh\"\n# >>> annals post-commit >>>"),
            "{text}"
        );

        // husky 9 hooks are bare commands that its shim runs with `sh -e`.
        let husky = "npm test\n";
        let text = shell(Some(husky), Hook::PrePush).unwrap().unwrap();
        assert!(text.starts_with("# >>> annals pre-push >>>\n"), "{text}");
        assert!(
            text.ends_with("# <<< annals pre-push <<<\nnpm test\n"),
            "{text}"
        );
        assert_eq!(shell(Some(&text), Hook::PrePush), Ok(None));

        assert_eq!(
            shell(Some("annals hook pre-push \"$@\"\n"), Hook::PrePush),
            Ok(None)
        );
        assert!(shell(Some("#!/usr/bin/env python3\n"), Hook::PrePush).is_err());
        assert!(shell(Some("# >>> annals pre-push >>>\n"), Hook::PrePush).is_err());
    }
}
