//! `annals store add | list | check | sweep | upgrade`.

use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use annals_core::credentials::{
    CredentialsConfig, EnvCredentials, FieldLabels, Helper, Host, SecretSource, wrangler_accounts,
};
use annals_core::ops::{
    StoreConfig, SweepRequest, SweepResponse, UpgradeRequest, UpgradeResponse, UpgradeStatus,
    UserConfig,
};
use annals_core::store::{
    Addressing, GitBackend, GitLocation, MARKER, ObjectBackend, Preset, PresetInput, ProjectId,
    S3Location, Store as _, StoreId, default_mirrors, folder_of, open_s3,
};
use anyhow::{Context as _, anyhow, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::context::Global;
use crate::credentials_cmd::{CLOUDFLARE_TOKEN_ENV, TokenArgs};
use crate::github::Repository;
use crate::output;

const DEFAULT_PREFIX: &str = "annals";

#[derive(Subcommand)]
pub enum StoreCommand {
    /// Set up a Store, check that it works, and add it to the User Config
    ///
    /// In a terminal, anything not given as a flag is asked for. Credentials are never written to
    /// the User Config: only where to get them.
    Add(Box<AddArgs>),
    /// Show the Stores and Project mappings of the User Config
    List {
        #[arg(long)]
        json: bool,
    },
    /// Fetch credentials and probe one Store, or all of them
    Check {
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete what no Change Log needs, from every Project of a Store
    ///
    /// That is Revisions that were never committed and are over 24 hours old, leftovers of
    /// interrupted writes, and all but the latest three Checkpoints. It also happens by itself,
    /// at most once a day per Store.
    Sweep {
        /// A Store of the User Config, instead of the repository's
        #[arg(long, value_name = "NAME")]
        store: Option<String>,
        /// Only report what would be deleted
        #[arg(long)]
        dry_run: bool,
    },
    /// Show a Store's layout version and bring it up to this annals's
    ///
    /// Only layout 1 exists, so for now this reports the version and changes nothing. A Store
    /// with a newer layout can only be read, until annals is upgraded. Layouts change only
    /// through this command.
    Upgrade {
        /// A Store of the User Config, instead of the repository's
        #[arg(long, value_name = "NAME")]
        store: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PresetArg {
    R2,
    Aws,
    Minio,
    Tigris,
    Folder,
    Git,
    Github,
}

impl From<PresetArg> for Preset {
    fn from(preset: PresetArg) -> Self {
        match preset {
            PresetArg::R2 => Self::R2,
            PresetArg::Aws => Self::Aws,
            PresetArg::Minio => Self::Minio,
            PresetArg::Tigris => Self::Tigris,
            PresetArg::Folder => Self::Folder,
            PresetArg::Git => Self::Git,
            PresetArg::Github => Self::Github,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Source {
    /// Environment variables
    Env,
    /// A command printing credential_process JSON
    Command,
    AwsProfile,
    R2Token,
    Wrangler,
    #[value(name = "1password")]
    OnePassword,
    Keychain,
}

impl Source {
    fn title(self) -> &'static str {
        match self {
            Self::Env => "env: environment variables",
            Self::Command => "command: a command printing credential_process JSON",
            Self::AwsProfile => "aws-profile: an AWS profile, through the AWS CLI",
            Self::R2Token => "r2-token: a Cloudflare API token",
            Self::Wrangler => "wrangler: your `wrangler login`",
            Self::OnePassword => "1password: a 1Password item",
            Self::Keychain => "keychain: the OS keychain",
        }
    }

    /// The sources that make sense for a provider, the likeliest first.
    fn offered(preset: Preset, wrangler_logged_in: bool) -> Vec<Self> {
        let general = [
            Self::Env,
            Self::AwsProfile,
            Self::OnePassword,
            Self::Keychain,
            Self::Command,
        ];
        if preset != Preset::R2 {
            return general.to_vec();
        }
        let r2 = if wrangler_logged_in {
            [Self::Wrangler, Self::R2Token]
        } else {
            [Self::R2Token, Self::Wrangler]
        };
        r2.into_iter().chain(general).collect()
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum AddressingArg {
    Path,
    Virtual,
}

#[derive(Args)]
pub struct AddArgs {
    /// The Store's name in the User Config
    name: Option<String>,
    #[arg(long)]
    preset: Option<PresetArg>,
    #[arg(long)]
    bucket: Option<String>,
    /// The key prefix in the bucket; empty for its root
    #[arg(long)]
    prefix: Option<String>,
    /// The directory of a folder Store
    #[arg(long)]
    path: Option<PathBuf>,
    /// git: the repository's clone URL. github: owner/name
    #[arg(long, value_name = "URL")]
    remote: Option<String>,
    /// git or github: the branch the Store has to itself [default: annals]
    #[arg(long)]
    branch: Option<String>,
    /// github: create the repository, private, if there is none
    #[arg(long)]
    create_repo: bool,
    /// github: accept a repository that anyone can read
    #[arg(long)]
    allow_public: bool,
    #[arg(long)]
    endpoint: Option<String>,
    #[arg(long)]
    region: Option<String>,
    #[arg(long)]
    addressing: Option<AddressingArg>,
    /// Where the credentials come from
    #[arg(long)]
    credentials: Option<Source>,
    /// The Cloudflare account id
    #[arg(long)]
    account_id: Option<String>,
    /// wrangler: the id (not the secret) of an R2 API token
    #[arg(long)]
    parent_access_key_id: Option<String>,
    /// aws-profile or wrangler: the profile
    #[arg(long)]
    profile: Option<String>,
    /// 1password: the item's id or name
    #[arg(long)]
    item: Option<String>,
    /// 1password: the vault's id or name
    #[arg(long)]
    vault: Option<String>,
    /// 1password: the account to use
    #[arg(long)]
    op_account: Option<String>,
    /// keychain: the entry's name
    #[arg(long)]
    keychain_name: Option<String>,
    /// r2-token or 1password: where the token comes from
    #[command(flatten)]
    token: TokenArgs,
    /// r2-token: use the long-lived keys of the token instead of temporary ones
    #[arg(long)]
    long_lived: bool,
    /// r2-token or wrangler: the lifetime of temporary keys
    #[arg(long)]
    ttl_seconds: Option<u32>,
    /// command: the program and its arguments, one flag each
    #[arg(long, allow_hyphen_values = true)]
    credential_command: Vec<String>,
    /// env: the variable holding the access key id
    #[arg(long)]
    access_key_id_env: Option<String>,
    /// env: the variable holding the secret access key
    #[arg(long)]
    secret_access_key_env: Option<String>,
    /// env: the variable holding a session token
    #[arg(long)]
    session_token_env: Option<String>,
    /// Use this Store for the Project with this id; may be repeated
    #[arg(long)]
    project: Vec<String>,
    /// Use this Store for every Project not mapped elsewhere
    #[arg(long)]
    default: bool,
    /// Replace a Store of the same name
    #[arg(long)]
    force: bool,
}

pub async fn run(global: &Global, command: StoreCommand) -> anyhow::Result<()> {
    match command {
        StoreCommand::Add(args) => add(*args).await,
        StoreCommand::List { json } => list(json),
        StoreCommand::Check { name, json } => check(name.as_deref(), json).await,
        StoreCommand::Sweep { store, dry_run } => sweep(global, store, dry_run).await,
        StoreCommand::Upgrade { store } => upgrade(global, store).await,
    }
}

async fn upgrade(global: &Global, store: Option<String>) -> anyhow::Result<()> {
    let request = UpgradeRequest {
        repo_path: None,
        store,
    };
    let upgraded = global.engine()?.upgrade_store(request).await?;
    if as_json(global.json) {
        println!("{}", serde_json::to_string_pretty(&upgraded)?);
    } else {
        println!("{}", upgrade_message(&upgraded));
    }
    // A Store only a newer annals can use is a failure for scripts, not a report.
    if upgraded.status == UpgradeStatus::NewerLayout {
        bail!("this annals cannot upgrade the Store: upgrade annals instead");
    }
    Ok(())
}

fn upgrade_message(upgraded: &UpgradeResponse) -> String {
    let url = &upgraded.store.url;
    let found = upgraded.layout_version;
    match upgraded.status {
        UpgradeStatus::Current => {
            format!(
                "Store {url} has layout version {found}, the newest this annals knows. Nothing to upgrade."
            )
        }
        UpgradeStatus::NewerLayout => format!(
            "Store {url} has layout version {found}, but this annals only knows up to {}. It is read-only here: upgrade annals.",
            upgraded.supported_layout_version
        ),
    }
}

async fn sweep(global: &Global, store: Option<String>, dry_run: bool) -> anyhow::Result<()> {
    let request = SweepRequest {
        repo_path: None,
        store,
        dry_run,
    };
    let swept = global.engine()?.sweep_store(request).await?;
    output::warn(&swept.warnings);
    if as_json(global.json) {
        println!("{}", serde_json::to_string_pretty(&swept)?);
    } else {
        print!("{}", described(&swept));
    }
    let skipped = swept
        .projects
        .iter()
        .filter(|project| project.skipped.is_some())
        .count();
    if skipped > 0 {
        bail!("{skipped} Project(s) were not swept");
    }
    Ok(())
}

fn described(swept: &SweepResponse) -> String {
    let verb = if swept.dry_run {
        "Would delete"
    } else {
        "Deleted"
    };
    let mut lines = vec![format!("Store {}", swept.store.url)];
    for project in &swept.projects {
        if project.skipped.is_some() {
            lines.push(format!("{}: skipped", project.project));
            continue;
        }
        lines.push(format!(
            "{}: {verb} {} Revision(s) and {} Checkpoint(s)",
            project.project,
            project.revisions.len(),
            project.checkpoints.len()
        ));
        for found in &project.revisions {
            lines.push(format!(
                "  Revision {} of Document {}",
                found.revision, found.document
            ));
        }
    }
    lines.push(format!(
        "{verb} {} leftover staging file(s)",
        swept.staging_files.len()
    ));
    for file in &swept.staging_files {
        lines.push(format!("  {file}"));
    }
    lines.join("\n") + "\n"
}

fn config_path() -> anyhow::Result<PathBuf> {
    UserConfig::default_path()
        .ok_or_else(|| anyhow!("there is no home directory to keep the User Config in. Set HOME"))
}

/// Asks on stderr, when there is someone to ask.
struct Prompt {
    interactive: bool,
}

impl Prompt {
    fn new() -> Self {
        Self {
            interactive: io::stdin().is_terminal() && io::stderr().is_terminal(),
        }
    }

    fn line(question: &str) -> anyhow::Result<String> {
        eprint!("{question} ");
        io::stderr().flush()?;
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer)? == 0 {
            bail!("input ended before the Store was set up; nothing was written");
        }
        Ok(answer.trim().to_owned())
    }

    /// A value that must be had. `default` is used for a blank answer, and without a terminal.
    fn value(
        &self,
        given: Option<String>,
        flag: &str,
        question: &str,
        default: Option<&str>,
    ) -> anyhow::Result<String> {
        if let Some(given) = given {
            return Ok(given);
        }
        if !self.interactive {
            return default
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("{flag} is needed when not run in a terminal"));
        }
        let shown = default.map_or_else(
            || format!("{question}:"),
            |default| format!("{question} [{default}]:"),
        );
        loop {
            let answer = Self::line(&shown)?;
            if !answer.is_empty() {
                return Ok(answer);
            }
            if let Some(default) = default {
                return Ok(default.to_owned());
            }
        }
    }

    fn optional(&self, given: Option<String>, question: &str) -> anyhow::Result<Option<String>> {
        if given.is_some() || !self.interactive {
            return Ok(given);
        }
        let answer = Self::line(&format!("{question} (blank for none):"))?;
        Ok((!answer.is_empty()).then_some(answer))
    }

    /// The first choice is the default.
    fn choose<T: Copy>(
        &self,
        flag: &str,
        question: &str,
        choices: &[(T, String)],
    ) -> anyhow::Result<T> {
        if !self.interactive {
            bail!("{flag} is needed when not run in a terminal");
        }
        eprintln!("{question}:");
        for (number, (_, title)) in choices.iter().enumerate() {
            eprintln!("  {}. {title}", number + 1);
        }
        loop {
            let answer = Self::line("Number [1]:")?;
            let number = if answer.is_empty() {
                Some(1)
            } else {
                answer.parse::<usize>().ok()
            };
            let chosen = number.and_then(|number| choices.get(number.checked_sub(1)?));
            if let Some((choice, _)) = chosen {
                return Ok(*choice);
            }
        }
    }

    fn confirm(&self, question: &str) -> anyhow::Result<bool> {
        if !self.interactive {
            return Ok(false);
        }
        let answer = Self::line(&format!("{question} [y/N]:"))?;
        Ok(matches!(answer.as_str(), "y" | "Y" | "yes"))
    }
}

async fn add(mut args: AddArgs) -> anyhow::Result<()> {
    let prompt = Prompt::new();
    let path = config_path()?;
    let existing = UserConfig::load(Some(&path))?;
    let preset: Preset = match args.preset {
        Some(preset) => preset.into(),
        None => {
            let choices: Vec<_> = Preset::ALL
                .into_iter()
                .map(|preset| (preset, preset.title().to_owned()))
                .collect();
            prompt.choose("--preset", "Where should the Store be kept", &choices)?
        }
    };
    let name = prompt.value(
        args.name.take(),
        "a name",
        "Store name",
        Some(preset.name()),
    )?;
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        || name.is_empty()
    {
        bail!("a Store name holds letters, digits, '-' and '_'");
    }
    if existing.stores.contains_key(&name) && !args.force {
        bail!(
            "{} already has a Store named {name:?}. Choose another name, or pass --force to \
             replace it",
            path.display()
        );
    }
    let mut projects = Vec::new();
    for project in std::mem::take(&mut args.project) {
        projects.push(ProjectId::new(project)?);
    }
    let make_default = args.default;

    let host = Arc::new(Host::current());
    let config = match preset {
        Preset::Folder => add_folder(&prompt, args).await?,
        Preset::Git => add_git(&prompt, args, host).await?,
        Preset::Github => add_github(&prompt, args, host).await?,
        _ => add_bucket(&prompt, preset, args, host).await?,
    };

    let make_default = make_default
        || prompt.confirm("Use this Store for every Project not mapped to another?")?;
    if !make_default && projects.is_empty() {
        let id = prompt.optional(None, "A Project id to use this Store for")?;
        if let Some(id) = id {
            projects.push(ProjectId::new(id)?);
        }
    }
    write_config(&path, &name, &config, &projects, make_default)?;
    println!("Added the Store {name:?} to {}", path.display());
    if !make_default && projects.is_empty() {
        println!(
            "No Project uses it yet: add `<project> = \"{name}\"` under [projects], or set \
             default_store"
        );
    }
    Ok(())
}

async fn add_folder(prompt: &Prompt, args: AddArgs) -> anyhow::Result<StoreConfig> {
    let given = args.path.map(|path| path.display().to_string());
    let folder = std::path::absolute(prompt.value(given, "--path", "Folder", None)?)?;
    let url = format!("file://{}", folder.display());
    let store = ObjectBackend::open_folder(folder).await?;
    store.probe().await?;
    eprintln!("Probe: create-only writes work");
    Ok(StoreConfig {
        url,
        store_id: Some(store.id()),
        endpoint: None,
        region: None,
        addressing: None,
        credentials: None,
    })
}

async fn add_github(
    prompt: &Prompt,
    mut args: AddArgs,
    host: Arc<Host>,
) -> anyhow::Result<StoreConfig> {
    let named = prompt.value(
        args.remote.take(),
        "--remote",
        "GitHub repository (owner/name)",
        None,
    )?;
    let repository = Repository::parse(&named)?;
    let name = repository.full_name();
    let found = match repository.find()? {
        Some(found) => found,
        None => {
            let create = args.create_repo
                || prompt.confirm(&format!("There is no {name}. Create it, private?"))?;
            if !create {
                bail!(
                    "there is no GitHub repository {name} that your `gh` login can see. Pass \
                     --create-repo to create it, private"
                );
            }
            repository.create_private()?;
            eprintln!("Created the private repository {name}");
            repository.find()?.ok_or_else(|| {
                anyhow!("{name} was created, but GitHub does not show it yet. Retry")
            })?
        }
    };
    if found.is_public() && !args.allow_public {
        bail!(
            "{name} is public, so anyone could read what is remembered in it. Use a private \
             repository, or pass --allow-public if that is what you want"
        );
    }
    if !found.can_push() {
        bail!("your `gh` login may not push to {name}. Ask its owner for write access");
    }
    args.remote = Some(found.clone_url());
    add_git(prompt, args, host).await
}

async fn add_git(prompt: &Prompt, args: AddArgs, host: Arc<Host>) -> anyhow::Result<StoreConfig> {
    let remote = prompt.value(
        args.remote,
        "--remote",
        "Clone URL of a private repository",
        None,
    )?;
    let location = GitLocation::from_clone_url(&remote, args.branch.as_deref())?;
    let mut config = StoreConfig {
        url: location.url(),
        store_id: None,
        endpoint: None,
        region: None,
        addressing: None,
        credentials: None,
    };
    let (store_id, _) = verify(&config, host, true).await?;
    config.store_id = Some(store_id);
    eprintln!("Everyone who can read the repository can read what is remembered in it");
    Ok(config)
}

async fn add_bucket(
    prompt: &Prompt,
    preset: Preset,
    mut args: AddArgs,
    host: Arc<Host>,
) -> anyhow::Result<StoreConfig> {
    let bucket = prompt.value(args.bucket.take(), "--bucket", "Bucket", None)?;
    let prefix = prompt.value(
        args.prefix.take(),
        "--prefix",
        "Key prefix in the bucket",
        Some(DEFAULT_PREFIX),
    )?;
    let prefix = prefix.trim_matches('/');
    let url = if prefix.is_empty() {
        format!("s3://{bucket}")
    } else {
        format!("s3://{bucket}/{prefix}")
    };
    S3Location::parse(&url)?;

    // Wrangler is only consulted when it could matter: to offer it, or to find the account.
    let may_ask_wrangler = preset == Preset::R2
        && (args.credentials.is_none() && prompt.interactive
            || args.account_id.is_none()
                && (args.credentials == Some(Source::Wrangler) || prompt.interactive));
    let accounts = if may_ask_wrangler {
        wrangler_accounts(&host).await
    } else {
        None
    };
    if preset == Preset::R2 && args.account_id.is_none() {
        args.account_id = match accounts.as_deref() {
            Some([only]) => {
                eprintln!("Using the Cloudflare account {:?} ({})", only.name, only.id);
                Some(only.id.clone())
            }
            Some(several @ [_, _, ..]) if prompt.interactive => {
                let choices: Vec<_> = several
                    .iter()
                    .map(|account| (account, format!("{} ({})", account.name, account.id)))
                    .collect();
                let chosen = prompt.choose("--account-id", "Cloudflare account", &choices)?;
                Some(chosen.id.clone())
            }
            Some(several @ [_, _, ..]) => {
                let listed: Vec<_> = several
                    .iter()
                    .map(|account| format!("{} ({})", account.id, account.name))
                    .collect();
                bail!(
                    "--account-id is needed: your Wrangler login has several accounts: {}",
                    listed.join(", ")
                );
            }
            _ => Some(prompt.value(None, "--account-id", "Cloudflare account id", None)?),
        };
    }
    let mut endpoint = args.endpoint.take();
    let mut region = args.region.take();
    if preset == Preset::Minio {
        let suggested = preset.suggested_endpoint().filter(|_| prompt.interactive);
        endpoint = Some(prompt.value(endpoint, "--endpoint", "MinIO endpoint", suggested)?);
    }
    if preset == Preset::Aws {
        region = Some(prompt.value(region, "--region", "Region of the bucket", None)?);
    }
    let settings = preset
        .s3_settings(&PresetInput {
            account_id: args.account_id.as_deref(),
            bucket: &bucket,
            endpoint: endpoint.as_deref(),
            region: region.as_deref(),
            addressing: args.addressing.map(|addressing| match addressing {
                AddressingArg::Path => Addressing::Path,
                AddressingArg::Virtual => Addressing::Virtual,
            }),
        })
        .map_err(anyhow::Error::msg)?;

    let source = match args.credentials {
        Some(source) => source,
        None => {
            let choices: Vec<_> = Source::offered(preset, accounts.is_some())
                .into_iter()
                .map(|source| (source, source.title().to_owned()))
                .collect();
            prompt.choose(
                "--credentials",
                "Where do the credentials come from",
                &choices,
            )?
        }
    };
    let credentials = credentials(prompt, source, args)?
        .checked()
        .map_err(anyhow::Error::msg)?;

    let mut config = StoreConfig {
        url,
        store_id: None,
        endpoint: settings.endpoint,
        region: settings.region,
        addressing: (settings.addressing != Addressing::default()).then_some(settings.addressing),
        credentials: Some(credentials),
    };
    let (store_id, _) = verify(&config, host, true).await?;
    config.store_id = Some(store_id);
    Ok(config)
}

fn credentials(
    prompt: &Prompt,
    source: Source,
    args: AddArgs,
) -> anyhow::Result<CredentialsConfig> {
    let helper = match source {
        Source::Env => {
            let defaults = EnvCredentials::default();
            return Ok(CredentialsConfig::Env(EnvCredentials {
                access_key_id: prompt.value(
                    args.access_key_id_env,
                    "--access-key-id-env",
                    "Variable holding the access key id",
                    Some(&defaults.access_key_id),
                )?,
                secret_access_key: prompt.value(
                    args.secret_access_key_env,
                    "--secret-access-key-env",
                    "Variable holding the secret access key",
                    Some(&defaults.secret_access_key),
                )?,
                session_token: prompt
                    .optional(args.session_token_env, "Variable holding a session token")?,
            }));
        }
        Source::Command => {
            let argv = if args.credential_command.is_empty() {
                let line = prompt.value(
                    None,
                    "--credential-command",
                    "Command printing credential_process JSON (split at spaces)",
                    None,
                )?;
                line.split_whitespace().map(str::to_owned).collect()
            } else {
                args.credential_command
            };
            return Ok(CredentialsConfig::Command(argv));
        }
        Source::AwsProfile => Helper::AwsProfile {
            profile: prompt.value(args.profile, "--profile", "AWS profile", Some("default"))?,
        },
        Source::R2Token => Helper::R2Token {
            account_id: account_id(prompt, args.account_id)?,
            token: match args.token.source() {
                Some(source) => source,
                None => SecretSource::Env(prompt.value(
                    None,
                    "--token-env",
                    "Variable holding the Cloudflare API token",
                    Some(CLOUDFLARE_TOKEN_ENV),
                )?),
            },
            temporary: !args.long_lived,
            ttl_seconds: args.ttl_seconds,
        },
        Source::Wrangler => Helper::Wrangler {
            account_id: account_id(prompt, args.account_id)?,
            parent_access_key_id: prompt.value(
                args.parent_access_key_id,
                "--parent-access-key-id",
                "Access key id of an R2 API token for this bucket (the id is not secret)",
                None,
            )?,
            profile: args.profile,
            ttl_seconds: args.ttl_seconds,
        },
        Source::OnePassword => Helper::OnePassword {
            item: prompt.value(args.item, "--item", "1Password item id or name", None)?,
            vault: prompt.optional(args.vault, "Vault id or name")?,
            account: args.op_account,
            token: args.token.source(),
            fields: FieldLabels::default(),
        },
        Source::Keychain => Helper::Keychain {
            name: prompt.value(
                args.keychain_name,
                "--keychain-name",
                "Keychain entry name",
                None,
            )?,
        },
    };
    Ok(CredentialsConfig::Helper(helper))
}

fn account_id(prompt: &Prompt, given: Option<String>) -> anyhow::Result<String> {
    prompt.value(given, "--account-id", "Cloudflare account id", None)
}

/// What checking a Store found out about its credentials.
#[derive(Serialize)]
struct CredentialReport {
    source: String,
    expires: Option<String>,
}

/// Fetches fresh credentials, opens the Store and probes it. With `create` unset, a Store that is
/// not there is a failure and is not made.
async fn verify(
    config: &StoreConfig,
    host: Arc<Host>,
    create: bool,
) -> anyhow::Result<(StoreId, Option<CredentialReport>)> {
    let missing = || {
        anyhow!(
            "there is no Store at {} yet. Set it up with `store add`",
            config.url
        )
    };
    if GitLocation::is_git(&config.url) {
        let mirrors = default_mirrors().ok_or_else(|| {
            anyhow!("there is no home directory to keep a copy of the repository in. Set HOME")
        })?;
        let store = GitBackend::open(&GitLocation::parse(&config.url)?, &mirrors, create)
            .await?
            .ok_or_else(missing)?;
        store.probe().await?;
        store.check_push().await?;
        eprintln!("Probe: the repository can be read and pushed to");
        return Ok((store.id(), None));
    }
    let (store, report) = if config.url.starts_with("s3://") {
        let target = config.s3(host)?;
        let keys = target.credentials.refresh().await?;
        let source = config
            .credentials
            .as_ref()
            .map_or_else(String::new, CredentialsConfig::describe);
        eprintln!("Credentials: got keys from {source}");
        let store = open_s3(
            &target.location,
            &target.settings,
            target.credentials.clone(),
            create,
        )
        .await?
        .ok_or_else(missing)?;
        if let Some(problem) = target.credentials.cache_problem().await {
            eprintln!("Warning: credentials are not being cached: {problem}");
        }
        let report = CredentialReport {
            source,
            expires: keys.expiration.map(|at| at.to_string()),
        };
        (store, Some(report))
    } else {
        let folder = folder_of(&config.url, None)?.ok_or_else(|| {
            anyhow!(
                "{} is not an s3://, git+ssh://, git+https:// or file:// URL",
                config.url
            )
        })?;
        // Opening a folder Store that is not there would create it.
        if !create && !folder.join(MARKER).is_file() {
            return Err(missing());
        }
        (ObjectBackend::open_folder(folder).await?, None)
    };
    store.probe().await?;
    eprintln!("Probe: create-only writes work");
    Ok((store.id(), report))
}

/// Adds the Store while keeping the rest of the file, comments included.
fn write_config(
    path: &Path,
    name: &str,
    config: &StoreConfig,
    projects: &[ProjectId],
    make_default: bool,
) -> anyhow::Result<()> {
    rewrite_config(path, |text| {
        edit_config(text, name, config, projects, make_default)
    })
}

/// Maps a Project to a Store of the User Config, keeping the rest of the file.
pub fn map_project(path: &Path, project: &ProjectId, store: &str) -> anyhow::Result<()> {
    rewrite_config(path, |text| {
        let mut document = parse(text)?;
        table(&mut document, "projects")?.insert(project.as_str(), value(store));
        Ok(document.to_string())
    })
}

fn rewrite_config(
    path: &Path,
    edit: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<()> {
    // Writing through a symlink, as dotfile managers make, instead of replacing it.
    let path = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(error) if error.kind() == io::ErrorKind::NotFound => path.to_owned(),
        Err(error) => return Err(error).context(format!("cannot read {}", path.display())),
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).context(format!("cannot read {}", path.display())),
    };
    let edited = edit(&text)?;
    let directory = path.parent().context("the User Config has no directory")?;
    std::fs::create_dir_all(directory)?;
    let staging = path.with_extension("toml.new");
    std::fs::write(&staging, edited)?;
    // Never put in place something that would not load.
    if let Err(error) = UserConfig::load(Some(&staging)) {
        std::fs::remove_file(&staging)?;
        return Err(error.into());
    }
    std::fs::rename(&staging, &path).context(format!("cannot write {}", path.display()))
}

fn edit_config(
    text: &str,
    name: &str,
    config: &StoreConfig,
    projects: &[ProjectId],
    make_default: bool,
) -> anyhow::Result<String> {
    let mut document = parse(text)?;
    if make_default {
        document["default_store"] = value(name);
    }
    let mut entry = Table::new();
    entry["url"] = value(&config.url);
    if let Some(id) = config.store_id {
        entry["store_id"] = value(id.to_string());
    }
    if let Some(endpoint) = &config.endpoint {
        entry["endpoint"] = value(endpoint);
    }
    if let Some(region) = &config.region {
        entry["region"] = value(region);
    }
    if config.addressing == Some(Addressing::Virtual) {
        entry["addressing"] = value("virtual");
    }
    if let Some(credentials) = &config.credentials {
        let inline = toml::Value::try_from(credentials)?.to_string();
        entry["credentials"] = value(inline.parse::<toml_edit::Value>()?);
    }
    table(&mut document, "stores")?.insert(name, Item::Table(entry));
    if !projects.is_empty() {
        let mapped = table(&mut document, "projects")?;
        for project in projects {
            mapped.insert(project.as_str(), value(name));
        }
    }
    Ok(document.to_string())
}

fn parse(text: &str) -> anyhow::Result<DocumentMut> {
    // The parse error would quote the file.
    text.parse()
        .map_err(|_| anyhow!("the User Config is not valid TOML. Fix it and retry"))
}

fn table<'a>(
    document: &'a mut DocumentMut,
    key: &str,
) -> anyhow::Result<&'a mut dyn toml_edit::TableLike> {
    let item = document.entry(key).or_insert_with(|| {
        let mut table = Table::new();
        // `[stores]` alone would be an empty heading above `[stores.<name>]`.
        table.set_implicit(key == "stores");
        Item::Table(table)
    });
    item.as_table_like_mut()
        .ok_or_else(|| anyhow!("`{key}` in the User Config is not a table. Fix it and retry"))
}

#[derive(Serialize)]
struct ListedStore {
    name: String,
    url: String,
    endpoint: Option<String>,
    region: Option<String>,
    /// The kind of source, never an argument or value of it.
    credentials: Option<String>,
    default: bool,
}

#[derive(Serialize)]
struct Listing {
    config: String,
    stores: Vec<ListedStore>,
    projects: std::collections::BTreeMap<String, String>,
}

/// JSON for a pipe or on request, text for a person.
fn as_json(flag: bool) -> bool {
    flag || !io::stdout().is_terminal()
}

fn list(json: bool) -> anyhow::Result<()> {
    let path = config_path()?;
    let config = UserConfig::load(Some(&path))?;
    let listing = Listing {
        config: path.display().to_string(),
        stores: config
            .stores
            .iter()
            .map(|(name, store)| ListedStore {
                name: name.clone(),
                url: store.url.clone(),
                endpoint: store.endpoint.clone(),
                region: store.region.clone(),
                credentials: store.credentials.as_ref().map(CredentialsConfig::describe),
                default: config.default_store.as_ref() == Some(name),
            })
            .collect(),
        projects: config.projects.clone(),
    };
    if as_json(json) {
        println!("{}", serde_json::to_string_pretty(&listing)?);
        return Ok(());
    }
    if listing.stores.is_empty() {
        println!(
            "No Stores in {}. Every Project uses its In-repo Store; add one with `annals \
             store add`",
            listing.config
        );
    }
    for store in &listing.stores {
        let default = if store.default { " (default)" } else { "" };
        println!("{}{default}\n  url: {}", store.name, store.url);
        for (label, found) in [
            ("endpoint", &store.endpoint),
            ("region", &store.region),
            ("credentials", &store.credentials),
        ] {
            if let Some(found) = found {
                println!("  {label}: {found}");
            }
        }
    }
    if !listing.projects.is_empty() {
        println!("Projects:");
        for (project, store) in &listing.projects {
            println!("  {project} -> {store}");
        }
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Ok,
    Failed,
    Skipped,
}

#[derive(Serialize)]
struct Checked {
    name: String,
    url: String,
    outcome: Outcome,
    store_id: Option<String>,
    credentials: Option<CredentialReport>,
    /// Why it failed or was skipped, or anything else worth knowing.
    detail: Option<String>,
}

async fn check(name: Option<&str>, json: bool) -> anyhow::Result<()> {
    let path = config_path()?;
    let config = UserConfig::load(Some(&path))?;
    let chosen: Vec<_> = match name {
        Some(name) => {
            let store = config.stores.get(name).ok_or_else(|| {
                anyhow!(
                    "{} has no Store named {name:?}. See `annals store list`",
                    path.display()
                )
            })?;
            vec![(name.to_owned(), store.clone())]
        }
        None => config.stores.clone().into_iter().collect(),
    };
    let host = Arc::new(Host::current());
    let mut results = Vec::new();
    for (name, store) in chosen {
        eprintln!("Checking {name} ({})", store.url);
        let mut checked = Checked {
            name,
            url: store.url.clone(),
            outcome: Outcome::Ok,
            store_id: None,
            credentials: None,
            detail: None,
        };
        let relative = store
            .url
            .strip_prefix("file://")
            .is_some_and(|folder| !Path::new(folder).has_root());
        if relative {
            checked.outcome = Outcome::Skipped;
            checked.detail = Some("a relative folder belongs to each repository".to_owned());
        } else {
            match verify(&store, host.clone(), false).await {
                Ok((id, credentials)) => {
                    checked.store_id = Some(id.to_string());
                    checked.credentials = credentials;
                    checked.detail = store.store_id.filter(|known| *known != id).map(|known| {
                        format!(
                            "the User Config says store_id = \"{known}\", but the Store there \
                             is {id}"
                        )
                    });
                }
                Err(error) => {
                    checked.outcome = Outcome::Failed;
                    checked.detail = Some(format!("{error:#}"));
                }
            }
        }
        results.push(checked);
    }
    let failed = results
        .iter()
        .filter(|result| matches!(result.outcome, Outcome::Failed))
        .count();
    if as_json(json) {
        println!("{}", serde_json::to_string_pretty(&results)?);
    } else if results.is_empty() {
        println!("No Stores in {}", path.display());
    } else {
        for result in &results {
            let outcome = match result.outcome {
                Outcome::Ok => "ok",
                Outcome::Failed => "FAILED",
                Outcome::Skipped => "skipped",
            };
            println!("{}: {outcome}", result.name);
            if let Some(expires) = result
                .credentials
                .as_ref()
                .and_then(|found| found.expires.as_ref())
            {
                println!("  credentials expire {expires}");
            }
            if let Some(detail) = &result.detail {
                println!("  {detail}");
            }
        }
    }
    if failed > 0 {
        bail!("{failed} Store(s) failed the check");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_a_store_keeps_the_rest_of_the_config() {
        let before =
            "# mine\ndefault_store = \"old\"\n\n[stores.old]\nurl = \"file:///old\" # kept\n";
        let config = StoreConfig {
            url: "s3://bucket/annals".to_owned(),
            store_id: Some(
                serde_json::from_str("\"00000000-0000-4000-8000-000000000001\"").unwrap(),
            ),
            endpoint: Some("https://t3.storage.dev".to_owned()),
            region: Some("auto".to_owned()),
            addressing: Some(Addressing::Virtual),
            credentials: Some(CredentialsConfig::Helper(Helper::Wrangler {
                account_id: "acct".to_owned(),
                parent_access_key_id: "parent".to_owned(),
                profile: None,
                ttl_seconds: None,
            })),
        };
        let projects = [ProjectId::new("github.com/a/b").unwrap()];
        let after = edit_config(before, "new", &config, &projects, true).unwrap();
        assert!(
            after.contains("# mine") && after.contains("# kept"),
            "{after}"
        );
        let read: UserConfig = toml::from_str(&after).unwrap();
        assert_eq!(read.default_store.as_deref(), Some("new"));
        assert_eq!(read.stores["new"], config);
        assert_eq!(read.stores["old"].url, "file:///old");
        assert_eq!(read.projects["github.com/a/b"], "new");

        let fresh = edit_config("", "new", &config, &[], false).unwrap();
        assert!(fresh.starts_with("[stores.new]"), "{fresh}");
    }

    #[test]
    fn the_upgrade_message_says_what_to_do() {
        let report = |status, layout_version| UpgradeResponse {
            store: annals_core::ops::StoreInfo {
                id: "id".to_owned(),
                url: "file:///store".to_owned(),
            },
            layout_version,
            supported_layout_version: 1,
            status,
        };
        let current = upgrade_message(&report(UpgradeStatus::Current, 1));
        assert!(current.contains("layout version 1") && current.contains("Nothing to upgrade"));
        let newer = upgrade_message(&report(UpgradeStatus::NewerLayout, 2));
        assert!(
            newer.contains("version 2") && newer.contains("upgrade annals"),
            "{newer}"
        );
    }

    #[test]
    fn r2_offers_wrangler_first_only_when_logged_in() {
        let first = |logged_in| Source::offered(Preset::R2, logged_in)[0];
        assert!(first(true) == Source::Wrangler);
        assert!(first(false) == Source::R2Token);
        assert!(!Source::offered(Preset::Aws, true).contains(&Source::Wrangler));
    }
}
