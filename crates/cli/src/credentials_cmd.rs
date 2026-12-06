//! `mcp-docs credentials <helper>`: hidden commands printing AWS `credential_process` JSON, so
//! that other AWS tools can use the Credential Helpers too.

use clap::{Args, Subcommand};
use mcp_docs_core::credentials::{
    CredentialsConfig, FieldLabels, Helper, Host, Scope, SecretSource, fetch,
};

#[derive(Subcommand)]
pub enum CredentialsCommand {
    /// Keys of an AWS profile, from the AWS CLI
    AwsProfile {
        #[arg(long)]
        profile: String,
    },
    /// Keys from a Cloudflare API token: temporary ones with --bucket, else those derived from it
    R2Token {
        #[arg(long)]
        account_id: String,
        #[command(flatten)]
        token: TokenArgs,
        /// Limit temporary keys to this bucket
        #[arg(long)]
        bucket: Option<String>,
        #[arg(long, default_value = "", requires = "bucket")]
        prefix: String,
        #[arg(long, requires = "bucket")]
        ttl_seconds: Option<u32>,
    },
    /// Temporary R2 keys minted with the Wrangler login
    Wrangler {
        #[arg(long)]
        account_id: String,
        /// The id (not the secret) of an R2 API token
        #[arg(long)]
        parent_access_key_id: String,
        #[arg(long)]
        bucket: String,
        #[arg(long, default_value = "")]
        prefix: String,
        /// A Wrangler login profile
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        ttl_seconds: Option<u32>,
    },
    /// Keys kept in a 1Password item
    #[command(name = "1password")]
    OnePassword {
        #[arg(long)]
        item: String,
        #[arg(long)]
        vault: Option<String>,
        #[arg(long)]
        account: Option<String>,
        /// A service account token, if `op` is not already set up
        #[command(flatten)]
        token: TokenArgs,
        #[arg(long)]
        access_key_id_label: Option<String>,
        #[arg(long)]
        secret_access_key_label: Option<String>,
        #[arg(long)]
        session_token_label: Option<String>,
        #[arg(long)]
        expiration_label: Option<String>,
    },
    /// credential_process JSON kept in the OS keychain
    Keychain {
        #[arg(long)]
        name: String,
    },
}

/// Where a helper's own secret comes from.
#[derive(Args, Default)]
pub struct TokenArgs {
    /// The environment variable holding the token
    #[arg(long, group = "token_source")]
    pub token_env: Option<String>,
    /// The `mcp-docs` keychain entry holding the token
    #[arg(long, group = "token_source")]
    pub token_keychain: Option<String>,
    /// A command printing the token; repeat for each argument
    #[arg(long, group = "token_source", allow_hyphen_values = true)]
    pub token_command: Vec<String>,
}

impl TokenArgs {
    pub fn source(self) -> Option<SecretSource> {
        if !self.token_command.is_empty() {
            return Some(SecretSource::Command(self.token_command));
        }
        self.token_env
            .map(SecretSource::Env)
            .or_else(|| self.token_keychain.map(SecretSource::Keychain))
    }
}

pub const CLOUDFLARE_TOKEN_ENV: &str = "CLOUDFLARE_API_TOKEN";

pub async fn run(command: CredentialsCommand) -> anyhow::Result<()> {
    let (helper, scope) = match command {
        CredentialsCommand::AwsProfile { profile } => (Helper::AwsProfile { profile }, None),
        CredentialsCommand::R2Token {
            account_id,
            token,
            bucket,
            prefix,
            ttl_seconds,
        } => {
            let helper = Helper::R2Token {
                account_id,
                token: token
                    .source()
                    .unwrap_or_else(|| SecretSource::Env(CLOUDFLARE_TOKEN_ENV.to_owned())),
                temporary: bucket.is_some(),
                ttl_seconds,
            };
            (helper, bucket.map(|bucket| scope(bucket, &prefix)))
        }
        CredentialsCommand::Wrangler {
            account_id,
            parent_access_key_id,
            bucket,
            prefix,
            profile,
            ttl_seconds,
        } => {
            let helper = Helper::Wrangler {
                account_id,
                parent_access_key_id,
                profile,
                ttl_seconds,
            };
            (helper, Some(scope(bucket, &prefix)))
        }
        CredentialsCommand::OnePassword {
            item,
            vault,
            account,
            token,
            access_key_id_label,
            secret_access_key_label,
            session_token_label,
            expiration_label,
        } => {
            let defaults = FieldLabels::default();
            let helper = Helper::OnePassword {
                item,
                vault,
                account,
                token: token.source(),
                fields: FieldLabels {
                    access_key_id: access_key_id_label.unwrap_or(defaults.access_key_id),
                    secret_access_key: secret_access_key_label
                        .unwrap_or(defaults.secret_access_key),
                    session_token: session_token_label.unwrap_or(defaults.session_token),
                    expiration: expiration_label.unwrap_or(defaults.expiration),
                },
            };
            (helper, None)
        }
        CredentialsCommand::Keychain { name } => (Helper::Keychain { name }, None),
    };
    let config = CredentialsConfig::Helper(helper)
        .checked()
        .map_err(anyhow::Error::msg)?;
    let keys = fetch(&Host::current(), &config, scope.as_ref()).await?;
    println!("{}", keys.to_process_json());
    Ok(())
}

fn scope(bucket: String, prefix: &str) -> Scope {
    Scope {
        bucket,
        prefix: prefix.trim_matches('/').to_owned(),
    }
}
