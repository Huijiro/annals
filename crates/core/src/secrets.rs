//! Finding secrets before they are written, since a Store's history keeps everything. Only
//! patterns that are hardly ever anything else are built in; a repository adds its own in the
//! `.gitleaks.toml` that gitleaks reads (<https://github.com/gitleaks/gitleaks>). What was
//! found is never repeated, only where it is and which rule it broke.

use std::io;
use std::path::Path;
use std::sync::OnceLock;

use regex::{Captures, Regex, RegexBuilder};
use serde::Deserialize;

pub const GITLEAKS_CONFIG: &str = ".gitleaks.toml";
/// Anywhere on a line, says that what is on it is no secret.
pub const ALLOW: &str = "gitleaks:allow";

/// The entropy, in bits per character, below which a match is a placeholder.
const PLACEHOLDER: f64 = 3.0;
const REGEX_SIZE_LIMIT: usize = 20 << 20;

/// The ids are those of gitleaks where it has the rule, so that `disabledRules` works.
const BUILT_IN: &[(&str, &str)] = &[
    (
        "private-key",
        r"(?i)-----BEGIN[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----[\s\S-]{64,}?KEY(?: BLOCK)?-----",
    ),
    (
        "aws-access-token",
        r"\b((?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z2-7]{16})\b",
    ),
    ("github-pat", r"\bghp_[0-9a-zA-Z]{36}\b"),
    ("github-oauth", r"\bgho_[0-9a-zA-Z]{36}\b"),
    ("github-app-token", r"\bgh[us]_[0-9a-zA-Z]{36}\b"),
    ("github-refresh-token", r"\bghr_[0-9a-zA-Z]{36}\b"),
    ("github-fine-grained-pat", r"\bgithub_pat_\w{82}\b"),
    ("gitlab-pat", r"\bglpat-[\w-]{20}"),
    ("slack-token", r"\bxox[abeoprs]-[0-9A-Za-z-]{20,}"),
    ("slack-app-token", r"\bxapp-\d-[A-Z0-9]+-\d+-[a-z0-9]{20,}"),
    (
        "slack-webhook-url",
        r"hooks\.slack\.com/(?:services|workflows|triggers)/[A-Za-z0-9+/]{43,56}",
    ),
    (
        "stripe-access-token",
        r"\b[rs]k_(?:test|live|prod)_[a-zA-Z0-9]{10,99}\b",
    ),
    (
        "anthropic-api-key",
        r"\bsk-ant-[a-z]+\d{2}-[a-zA-Z0-9_-]{80,}",
    ),
    (
        "openai-api-key",
        r"\bsk-(?:(?:proj|svcacct|admin)-[A-Za-z0-9_-]{40,}|[a-zA-Z0-9]{20}T3BlbkFJ[a-zA-Z0-9]{20})",
    ),
    ("gcp-api-key", r"\bAIza[\w-]{35}"),
    ("npm-access-token", r"\bnpm_[a-zA-Z0-9]{36}\b"),
    ("pypi-upload-token", r"\bpypi-AgEIcHlwaS5vcmc[\w-]{50,}"),
    ("huggingface-access-token", r"\bhf_[a-zA-Z]{34}\b"),
    ("sendgrid-api-token", r"\bSG\.[\w-]{22}\.[\w-]{43}"),
    (
        "1password-service-account-token",
        r"\bops_eyJ[a-zA-Z0-9+/]{250,}={0,3}",
    ),
    (
        "jwt",
        r"\bey[a-zA-Z0-9]{17,}\.ey[a-zA-Z0-9/\\_-]{17,}\.[a-zA-Z0-9/\\_-]{10,}={0,2}",
    ),
    // As in a database URL. Short passwords there are mostly examples.
    (
        "url-password",
        r#"\b[a-z][a-z0-9+.-]*://[^\s:/@"'<>]+:([^\s:/@"'<>${}]{16,})@[^\s/"'<>]+"#,
    ),
];

/// Where a secret is, without the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule: String,
    /// Counted from 1.
    pub line: usize,
}

#[derive(Debug, Clone)]
struct Rule {
    id: String,
    regex: Regex,
    group: Option<usize>,
    entropy: Option<f64>,
    allow: Vec<Allow>,
}

#[derive(Debug, Clone, Copy, Default)]
enum Target {
    #[default]
    Secret,
    Match,
    Line,
}

#[derive(Debug, Clone, Default)]
struct Allow {
    regexes: Vec<Regex>,
    target: Target,
    /// In lower case.
    stopwords: Vec<String>,
    paths: Vec<Regex>,
}

/// The rules for one repository.
#[derive(Debug, Clone)]
pub struct Secrets {
    rules: Vec<Rule>,
    allow: Vec<Allow>,
    /// What of the repository's own rules cannot be used, and so is not checked.
    pub problems: Vec<String>,
}

fn built_in() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        BUILT_IN
            .iter()
            .filter_map(|(id, pattern)| {
                Some(Rule {
                    id: (*id).to_owned(),
                    // A test makes sure that none is dropped.
                    regex: compile(pattern).ok()?,
                    group: None,
                    entropy: Some(PLACEHOLDER),
                    allow: Vec::new(),
                })
            })
            .collect()
    })
}

fn compile(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
}

impl Secrets {
    /// The built-in rules, and those of the repository at `root` if it has any.
    pub fn of(root: &Path) -> Self {
        let mut secrets = Self {
            rules: built_in().to_vec(),
            allow: Vec::new(),
            problems: Vec::new(),
        };
        let text = match std::fs::read_to_string(root.join(GITLEAKS_CONFIG)) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return secrets,
            Err(error) => {
                secrets.problems.push(format!("cannot be read: {error}"));
                return secrets;
            }
        };
        match toml::from_str::<Config>(&text) {
            Ok(config) => secrets.add(config),
            // The message may quote the line, but the file is committed.
            Err(error) => secrets
                .problems
                .push(format!("is not valid: {}", error.message())),
        }
        secrets
    }

    fn add(&mut self, config: Config) {
        let disabled = config.extend.disabled_rules;
        self.rules.retain(|rule| !disabled.contains(&rule.id));
        self.allow = self.allows("its allowlist", config.allowlist, config.allowlists);
        for rule in config.rules {
            // A rule about file names says nothing about text.
            let Some(pattern) = rule.regex else { continue };
            let regex = match compile(&pattern) {
                Ok(regex) => regex,
                Err(_) => {
                    self.problems.push(format!(
                        "has a rule {:?} whose regex annals cannot use",
                        rule.id
                    ));
                    continue;
                }
            };
            let allow = self.allows(
                &format!("the allowlist of {:?}", rule.id),
                rule.allowlist,
                rule.allowlists,
            );
            self.rules.retain(|known| known.id != rule.id);
            self.rules.push(Rule {
                id: rule.id,
                regex,
                group: rule.secret_group.filter(|group| *group > 0),
                entropy: rule.entropy.filter(|entropy| *entropy > 0.0),
                allow,
            });
        }
    }

    fn allows(&mut self, of: &str, one: Option<AllowConfig>, more: Vec<AllowConfig>) -> Vec<Allow> {
        one.into_iter()
            .chain(more)
            // Every condition of such a list has to hold, commits included, which a text that
            // is not in git has none of.
            .filter(|list| !list.condition.eq_ignore_ascii_case("and"))
            .map(|list| {
                let mut regexes = |patterns: Vec<String>| {
                    patterns
                        .iter()
                        .filter_map(|pattern| match compile(pattern) {
                            Ok(regex) => Some(regex),
                            Err(_) => {
                                self.problems
                                    .push(format!("has a regex in {of} that annals cannot use"));
                                None
                            }
                        })
                        .collect()
                };
                Allow {
                    regexes: regexes(list.regexes),
                    paths: regexes(list.paths),
                    target: match list.regex_target.as_str() {
                        "match" => Target::Match,
                        "line" => Target::Line,
                        _ => Target::Secret,
                    },
                    stopwords: list.stopwords.iter().map(|s| s.to_lowercase()).collect(),
                }
            })
            .collect()
    }

    /// The first secret in a text. `path` is the file it comes from, if it does.
    pub fn find(&self, text: &str, path: Option<&str>) -> Option<Finding> {
        if path.is_some_and(|path| allows_path(&self.allow, path)) {
            return None;
        }
        self.rules
            .iter()
            .filter(|rule| path.is_none_or(|path| !allows_path(&rule.allow, path)))
            .filter_map(|rule| {
                rule.regex
                    .captures_iter(text)
                    .find(|found| self.is_secret(rule, text, found))
                    .and_then(|found| found.get(0))
                    .map(|found| (found.start(), rule))
            })
            .min_by_key(|(start, _)| *start)
            .map(|(start, rule)| Finding {
                rule: rule.id.clone(),
                line: text[..start].matches('\n').count() + 1,
            })
    }

    fn is_secret(&self, rule: &Rule, text: &str, found: &Captures<'_>) -> bool {
        let Some(whole) = found.get(0) else {
            return false;
        };
        // Without a group of its own, a secret is the first group that has anything in it.
        let secret = match rule.group {
            Some(group) => found.get(group),
            None => found
                .iter()
                .skip(1)
                .flatten()
                .find(|group| !group.is_empty()),
        }
        .unwrap_or(whole)
        .as_str();
        if rule.entropy.is_some_and(|least| entropy(secret) <= least) {
            return false;
        }
        let start = text[..whole.start()].rfind('\n').map_or(0, |at| at + 1);
        let end = text[whole.end()..]
            .find('\n')
            .map_or(text.len(), |at| whole.end() + at);
        let line = &text[start..end];
        if line.contains(ALLOW) {
            return false;
        }
        !self.allow.iter().chain(&rule.allow).any(|allow| {
            let target = match allow.target {
                Target::Secret => secret,
                Target::Match => whole.as_str(),
                Target::Line => line,
            };
            let lower = secret.to_lowercase();
            allow.regexes.iter().any(|regex| regex.is_match(target))
                || allow.stopwords.iter().any(|word| lower.contains(word))
        })
    }
}

fn allows_path(lists: &[Allow], path: &str) -> bool {
    lists
        .iter()
        .flat_map(|allow| &allow.paths)
        .any(|regex| regex.is_match(path))
}

/// Shannon entropy, in bits per character.
fn entropy(text: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    for c in text.chars() {
        *counts.entry(c).or_insert(0u32) += 1;
    }
    let total = f64::from(counts.values().sum::<u32>());
    counts
        .values()
        .map(|&count| {
            let share = f64::from(count) / total;
            -share * share.log2()
        })
        .sum()
}

/// The parts of a gitleaks config that say something about text. The rest is ignored.
#[derive(Debug, Default, Deserialize)]
struct Config {
    #[serde(default)]
    extend: Extend,
    #[serde(default)]
    rules: Vec<RuleConfig>,
    allowlist: Option<AllowConfig>,
    #[serde(default)]
    allowlists: Vec<AllowConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct Extend {
    #[serde(default, rename = "disabledRules")]
    disabled_rules: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RuleConfig {
    id: String,
    regex: Option<String>,
    #[serde(rename = "secretGroup")]
    secret_group: Option<usize>,
    entropy: Option<f64>,
    allowlist: Option<AllowConfig>,
    #[serde(default)]
    allowlists: Vec<AllowConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct AllowConfig {
    #[serde(default)]
    condition: String,
    #[serde(default)]
    regexes: Vec<String>,
    #[serde(default, rename = "regexTarget")]
    regex_target: String,
    #[serde(default)]
    stopwords: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made here, so that no scanner finds one in this file.
    fn made(prefix: &str, length: usize) -> String {
        let alphabet = "aB3dE5fG7hJ9kLmN2pQrS4tUvW6xYz";
        let tail: String = alphabet.chars().cycle().take(length).collect();
        format!("{prefix}{tail}")
    }

    fn with(config: &str) -> Secrets {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(GITLEAKS_CONFIG), config).unwrap();
        Secrets::of(root.path())
    }

    fn rule(secrets: &Secrets, text: &str) -> Option<String> {
        secrets.find(text, None).map(|found| found.rule)
    }

    #[test]
    fn well_known_secrets_are_found_by_line() {
        assert_eq!(built_in().len(), BUILT_IN.len(), "every pattern compiles");
        let secrets = Secrets::of(Path::new("/nonexistent"));
        for (secret, id) in [
            (made("ghp_", 36), "github-pat"),
            (made("sk-ant-api03-", 90), "anthropic-api-key"),
            (made("sk_live_", 24), "stripe-access-token"),
            (
                format!("postgres://app:{}@db.example/x", made("", 20)),
                "url-password",
            ),
            (
                format!(
                    "-----BEGIN {0} KEY-----\n{1}\n-----END {0} KEY-----",
                    "PRIVATE",
                    made("", 120)
                ),
                "private-key",
            ),
        ] {
            let found = secrets
                .find(&format!("# Title\n\nUse {secret} here\n"), None)
                .unwrap_or_else(|| panic!("{id}"));
            assert_eq!((found.rule.as_str(), found.line), (id, 3));
        }
    }

    #[test]
    fn placeholders_and_allowed_lines_are_not_secrets() {
        let secrets = Secrets::of(Path::new("/nonexistent"));
        for text in [
            format!("ghp_{}", "x".repeat(36)),
            "postgres://user:password@localhost/db".to_owned(),
            "postgres://user:${DATABASE_PASSWORD_HERE}@localhost/db".to_owned(),
            format!("{} <!-- {ALLOW} -->", made("ghp_", 36)),
            "set GITHUB_TOKEN to a ghp_ token".to_owned(),
        ] {
            assert_eq!(rule(&secrets, &text), None, "{text}");
        }
    }

    #[test]
    fn a_repository_brings_its_own_rules() {
        let secrets = with(
            r#"
            title = "x"
            [extend]
            useDefault = true
            disabledRules = ["github-pat"]
            [allowlist]
            paths = ['''^fixtures/''']
            stopwords = ["sample"]
            [[rules]]
            id = "device-token"
            regex = '''\bdev_[A-Za-z0-9_-]{20}\b'''
            keywords = ["dev_"]
            [[rules]]
            id = "by-name"
            path = '''\.pem$'''
            [[rules]]
            id = "broken"
            regex = '''(?!x)'''
            "#,
        );
        let token = made("dev_", 20);
        assert_eq!(rule(&secrets, &token).as_deref(), Some("device-token"));
        assert!(secrets.find(&token, Some("docs/a.md")).is_some());
        assert_eq!(secrets.find(&token, Some("fixtures/a.md")), None);
        assert_eq!(rule(&secrets, "dev_sample7hJ9kLmN2pQrS4"), None);
        assert_eq!(rule(&secrets, &made("ghp_", 36)), None);
        assert_eq!(secrets.problems.len(), 1, "{:?}", secrets.problems);
        assert!(secrets.problems[0].contains("broken"));

        let invalid = with("rules = 3");
        assert_eq!(invalid.problems.len(), 1);
        assert!(rule(&invalid, &made("ghp_", 36)).is_some());
    }
}
