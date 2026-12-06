//! The `credentials` table of a Store in the User Config. It only ever names where secrets are:
//!
//! ```toml
//! credentials = { env = { access_key_id = "MY_KEY_ID", secret_access_key = "MY_SECRET" } }
//! credentials = { profile = "work" }
//! credentials = { command = ["pass", "show", "mcp-docs/s3"] }
//! credentials = { helper = "wrangler", account_id = "…", parent_access_key_id = "…" }
//! ```

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialsConfig {
    /// Environment variables, referenced by name.
    Env(EnvCredentials),
    /// A command that prints `credential_process` JSON.
    Command(Vec<String>),
    /// A Credential Helper. `{ profile = "…" }` is short for the `aws-profile` helper.
    Helper(Helper),
}

/// The names of the environment variables holding the keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
}

impl Default for EnvCredentials {
    fn default() -> Self {
        Self {
            access_key_id: "AWS_ACCESS_KEY_ID".to_owned(),
            secret_access_key: "AWS_SECRET_ACCESS_KEY".to_owned(),
            session_token: None,
        }
    }
}

/// Where a helper's own secret comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretSource {
    /// The name of an environment variable.
    Env(String),
    /// The account name of an entry under the `mcp-docs` service in the OS keychain.
    Keychain(String),
    /// A command that prints the secret on one line.
    Command(Vec<String>),
}

/// The labels of a 1Password item's fields, matched without regard to case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FieldLabels {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: String,
    pub expiration: String,
}

impl Default for FieldLabels {
    fn default() -> Self {
        Self {
            access_key_id: "access key id".to_owned(),
            secret_access_key: "secret access key".to_owned(),
            session_token: "session token".to_owned(),
            expiration: "expiration".to_owned(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_default(labels: &FieldLabels) -> bool {
    *labels == FieldLabels::default()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "helper", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Helper {
    AwsProfile {
        profile: String,
    },
    /// A Cloudflare API token with R2 permissions.
    R2Token {
        account_id: String,
        token: SecretSource,
        /// Mint temporary credentials limited to the Store, instead of using the keys derived
        /// from the token.
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        temporary: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_seconds: Option<u32>,
    },
    /// The `wrangler login` session, and the id (not the secret) of a parent R2 token.
    Wrangler {
        account_id: String,
        parent_access_key_id: String,
        /// A Wrangler login profile.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_seconds: Option<u32>,
    },
    #[serde(rename = "1password")]
    OnePassword {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vault: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        /// A service account token. Without one, `op` uses whatever it is set up with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<SecretSource>,
        #[serde(default, skip_serializing_if = "is_default")]
        fields: FieldLabels,
    },
    /// The whole `credential_process` JSON, kept in the OS keychain.
    Keychain {
        name: String,
    },
}

impl Helper {
    pub fn name(&self) -> &'static str {
        match self {
            Self::AwsProfile { .. } => "aws-profile",
            Self::R2Token { .. } => "r2-token",
            Self::Wrangler { .. } => "wrangler",
            Self::OnePassword { .. } => "1password",
            Self::Keychain { .. } => "keychain",
        }
    }
}

impl CredentialsConfig {
    /// A name for the source, safe to show: it holds no argument or value.
    pub fn describe(&self) -> String {
        match self {
            Self::Env(names) => format!(
                "the environment variables {} and {}",
                names.access_key_id, names.secret_access_key
            ),
            Self::Command(argv) => format!(
                "the credential command {:?}",
                argv.first().map_or("", String::as_str)
            ),
            Self::Helper(helper) => format!("the {} helper", helper.name()),
        }
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Env(names) => {
                let all = [Some(&names.access_key_id), Some(&names.secret_access_key)];
                for name in all
                    .into_iter()
                    .chain([names.session_token.as_ref()])
                    .flatten()
                {
                    variable_name(name)?;
                }
                Ok(())
            }
            Self::Command(argv) => command(argv),
            Self::Helper(helper) => match helper {
                Helper::AwsProfile { profile } => argument("profile", profile),
                Helper::R2Token {
                    account_id,
                    token,
                    ttl_seconds,
                    ..
                } => {
                    identifier("account_id", account_id)?;
                    secret_source(token)?;
                    ttl(*ttl_seconds)
                }
                Helper::Wrangler {
                    account_id,
                    parent_access_key_id,
                    profile,
                    ttl_seconds,
                } => {
                    identifier("account_id", account_id)?;
                    identifier("parent_access_key_id", parent_access_key_id)?;
                    optional_argument("profile", profile.as_deref())?;
                    ttl(*ttl_seconds)
                }
                Helper::OnePassword {
                    item,
                    vault,
                    account,
                    token,
                    ..
                } => {
                    argument("item", item)?;
                    optional_argument("vault", vault.as_deref())?;
                    optional_argument("account", account.as_deref())?;
                    token.as_ref().map_or(Ok(()), secret_source)
                }
                Helper::Keychain { name } => argument("name", name),
            },
        }
    }

    /// Checks the values that serde cannot.
    pub fn checked(self) -> Result<Self, String> {
        self.validate()?;
        Ok(self)
    }
}

fn secret_source(source: &SecretSource) -> Result<(), String> {
    match source {
        SecretSource::Env(name) => variable_name(name),
        SecretSource::Keychain(name) => argument("keychain", name),
        SecretSource::Command(argv) => command(argv),
    }
}

/// A secret pasted where a variable name belongs is refused without being repeated.
fn variable_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let valid = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(())
    } else {
        Err("`env` takes the names of environment variables, never their values".to_owned())
    }
}

fn command(argv: &[String]) -> Result<(), String> {
    if argv.first().is_some_and(|program| !program.is_empty()) {
        Ok(())
    } else {
        Err("`command` is a list that starts with the program to run".to_owned())
    }
}

/// A value handed to another program must not be able to pass for one of its options.
fn argument(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty() || value.starts_with('-') || value.chars().any(char::is_control) {
        Err(format!("`{field}` is empty or starts with '-'"))
    } else {
        Ok(())
    }
}

fn optional_argument(field: &str, value: Option<&str>) -> Result<(), String> {
    value.map_or(Ok(()), |value| argument(field, value))
}

/// Ids go into URL paths.
fn identifier(field: &str, value: &str) -> Result<(), String> {
    let valid = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if valid {
        Ok(())
    } else {
        Err(format!("`{field}` is an id of letters and digits"))
    }
}

/// The limits of the R2 temporary-credentials API.
fn ttl(seconds: Option<u32>) -> Result<(), String> {
    match seconds {
        Some(seconds) if !(900..=604_800).contains(&seconds) => {
            Err("`ttl_seconds` is between 900 and 604800".to_owned())
        }
        _ => Ok(()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvTable {
    env: EnvCredentials,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileTable {
    profile: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandTable {
    command: Vec<String>,
}

impl<'de> Deserialize<'de> for CredentialsConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Serde quotes a value of the wrong type in its error, and the likeliest wrong value
        // here is a secret pasted where a table naming its source belongs.
        let table = match toml::Value::deserialize(deserializer)? {
            toml::Value::Table(table) => table,
            _ => return Err(D::Error::custom("`credentials` is a table")),
        };
        let pasted = |key: &str| table.get(key).is_some_and(|value| !value.is_table());
        if pasted("token") || pasted("env") && !table.contains_key("helper") {
            return Err(D::Error::custom(
                "`env` and `token` are tables naming where a secret comes from, such as \
                 `token = { env = \"NAME\" }`. A secret is never written in a config file",
            ));
        }
        let literal = [
            "access_key_id",
            "secret_access_key",
            "session_token",
            "token_value",
        ];
        if !table.contains_key("helper") && literal.iter().any(|key| table.contains_key(*key)) {
            return Err(D::Error::custom(
                "credentials are never written in a config file. Name environment variables \
                 with `env = { access_key_id = \"NAME\", secret_access_key = \"NAME\" }`",
            ));
        }
        let read = |error: toml::de::Error| D::Error::custom(error.message());
        let config = if table.contains_key("helper") {
            Self::Helper(table.try_into().map_err(read)?)
        } else if table.contains_key("env") {
            Self::Env(table.try_into::<EnvTable>().map_err(read)?.env)
        } else if table.contains_key("command") {
            Self::Command(table.try_into::<CommandTable>().map_err(read)?.command)
        } else if table.contains_key("profile") {
            let ProfileTable { profile } = table.try_into().map_err(read)?;
            Self::Helper(Helper::AwsProfile { profile })
        } else {
            return Err(D::Error::custom(
                "credentials need one of `env`, `profile`, `command` or `helper`",
            ));
        };
        config.checked().map_err(D::Error::custom)
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Written<'a> {
    Env { env: &'a EnvCredentials },
    Command { command: &'a [String] },
    Helper(&'a Helper),
}

impl Serialize for CredentialsConfig {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Env(env) => Written::Env { env },
            Self::Command(command) => Written::Command { command },
            Self::Helper(helper) => Written::Helper(helper),
        }
        .serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Deserialize, Serialize)]
    struct Holder {
        credentials: CredentialsConfig,
    }

    fn parse(table: &str) -> Result<CredentialsConfig, String> {
        toml::from_str::<Holder>(&format!("credentials = {table}"))
            .map(|holder| holder.credentials)
            .map_err(|error| error.message().to_owned())
    }

    #[test]
    fn every_source_parses_and_writes_back() {
        let tables = [
            r#"{ env = { access_key_id = "A_ID", secret_access_key = "A_SECRET" } }"#,
            r#"{ command = ["pass", "show", "mcp-docs/s3"] }"#,
            r#"{ helper = "aws-profile", profile = "work" }"#,
            r#"{ helper = "r2-token", account_id = "abc", token = { env = "CF_TOKEN" } }"#,
            r#"{ helper = "r2-token", account_id = "abc", token = { keychain = "cf" }, temporary = false }"#,
            r#"{ helper = "wrangler", account_id = "abc", parent_access_key_id = "def", ttl_seconds = 900 }"#,
            r#"{ helper = "1password", item = "i", vault = "v", token = { command = ["x"] } }"#,
            r#"{ helper = "1password", item = "i", fields = { access_key_id = "user" } }"#,
            r#"{ helper = "keychain", name = "my-r2" }"#,
        ];
        for table in tables {
            let config = parse(table).unwrap();
            let written = toml::to_string(&Holder {
                credentials: config.clone(),
            })
            .unwrap();
            let again: Holder = toml::from_str(&written).unwrap();
            assert_eq!(again.credentials, config, "{written}");
        }
        assert_eq!(
            parse(r#"{ profile = "work" }"#),
            parse(r#"{ helper = "aws-profile", profile = "work" }"#)
        );
    }

    #[test]
    fn bad_tables_are_refused_without_repeating_secrets() {
        let secret = "THISISAVERYLONGANDVERYOBVIOUSTEST/SECRET";
        let tables = [
            "{}".to_owned(),
            format!(r#"{{ access_key_id = "a", secret_access_key = "{secret}" }}"#),
            format!(r#"{{ env = {{ access_key_id = "A", secret_access_key = "{secret}" }} }}"#),
            format!(r#"{{ helper = "r2-token", account_id = "a", token = "{secret}" }}"#),
            format!(r#"{{ env = "{secret}" }}"#),
            format!(r#""{secret}""#),
            r#"{ helper = "nope" }"#.to_owned(),
            r#"{ helper = "keychain" }"#.to_owned(),
            r#"{ helper = "keychain", name = "n", extra = 1 }"#.to_owned(),
            r#"{ helper = "aws-profile", profile = "--debug" }"#.to_owned(),
            r#"{ command = [] }"#.to_owned(),
            r#"{ helper = "wrangler", account_id = "a/../b", parent_access_key_id = "p" }"#
                .to_owned(),
            r#"{ helper = "wrangler", account_id = "a", parent_access_key_id = "p", ttl_seconds = 1 }"#
                .to_owned(),
        ];
        for table in tables {
            let reason = parse(&table).unwrap_err();
            assert!(!reason.contains("OBVIOUSTEST"), "{table}: {reason}");
        }
    }
}
