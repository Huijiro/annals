//! The OS keychain. Secrets the user stored are read with the platform's own tool where there is
//! one, so a locked keyring can be timed out and killed; the credential cache, which must not put
//! secrets on a command line, is written in-process on macOS and Windows.

use super::CredentialError;
use super::host::Host;
#[cfg(not(windows))]
use super::process;

/// The keychain service under which users store secrets for mcp-docs.
const SERVICE: &str = "mcp-docs";

/// The secret stored under the `mcp-docs` service for `account`, without its final newline.
#[cfg(not(windows))]
pub(super) async fn read(host: &Host, account: &str) -> Result<String, CredentialError> {
    let argv: Vec<&str> = if cfg!(target_os = "macos") {
        vec![
            "security",
            "find-generic-password",
            "-s",
            SERVICE,
            "-a",
            account,
            "-w",
        ]
    } else {
        vec![
            "secret-tool",
            "lookup",
            "service",
            SERVICE,
            "account",
            account,
        ]
    };
    let from = format!("the keychain entry {account:?}");
    let store_it = if cfg!(target_os = "macos") {
        format!(
            "Store it with `security add-generic-password -s {SERVICE} -a {account} -w`, as one \
             line of ASCII, and unlock the keychain"
        )
    } else {
        format!(
            "Store it with `secret-tool store --label={SERVICE} service {SERVICE} account \
             {account}`, and unlock the keyring"
        )
    };
    let output = process::run(host, &argv, &[], process::TIMEOUT)
        .await
        .map_err(|error| CredentialError::new(&from, error.to_string(), &store_it))?;
    if !output.status.success() {
        return Err(CredentialError::new(from, output.failure(), store_it));
    }
    let secret = String::from_utf8(output.stdout)
        .map_err(|_| CredentialError::new(&from, "it is not text", &store_it))?;
    let secret = secret.trim_end_matches(['\n', '\r']);
    if secret.is_empty() {
        return Err(CredentialError::new(from, "it was not found", store_it));
    }
    Ok(secret.to_owned())
}

/// Windows has no command that prints a stored password, so it is read in-process. `CredReadW`
/// never prompts.
#[cfg(windows)]
pub(super) async fn read(_host: &Host, account: &str) -> Result<String, CredentialError> {
    let from = format!("the keychain entry {account:?}");
    let next =
        format!("Store it in Credential Manager as the generic credential `{SERVICE}:{account}`");
    let target = format!("{SERVICE}:{account}");
    let name = account.to_owned();
    let found =
        blocking(move || keyring::Entry::new_with_target(&target, SERVICE, &name)?.get_password())
            .await;
    found.map_err(|problem| CredentialError::new(from, problem, next))
}

#[cfg(any(target_os = "macos", windows))]
async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> keyring::Result<T> + Send + 'static,
) -> Result<T, String> {
    // An unlock dialog would block the thread for ever; the request gives up on it instead.
    let running = tokio::task::spawn_blocking(task);
    tokio::time::timeout(super::process::TIMEOUT, running)
        .await
        .map_err(|_| "the keychain did not answer; it may be waiting to be unlocked".to_owned())?
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

#[cfg(any(target_os = "macos", windows))]
fn entry(service: &str) -> keyring::Result<keyring::Entry> {
    // On Windows the target names the credential; on macOS it would select a keychain.
    #[cfg(windows)]
    {
        keyring::Entry::new_with_target(service, service, SERVICE)
    }
    #[cfg(not(windows))]
    {
        keyring::Entry::new(service, SERVICE)
    }
}

/// The bytes of one of our own entries, if there is one.
#[cfg(any(target_os = "macos", windows))]
pub(super) async fn get_own(service: String) -> Result<Option<Vec<u8>>, String> {
    blocking(move || match entry(&service)?.get_secret() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error),
    })
    .await
}

#[cfg(any(target_os = "macos", windows))]
pub(super) async fn set_own(service: String, secret: Vec<u8>) -> Result<(), String> {
    blocking(move || entry(&service)?.set_secret(&secret)).await
}

#[cfg(any(target_os = "macos", windows))]
pub(super) async fn delete_own(service: String) -> Result<(), String> {
    blocking(move || match entry(&service)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error),
    })
    .await
}

#[cfg(not(any(target_os = "macos", windows)))]
const NO_KEYCHAIN: &str = "the credential cache uses files on this platform, not a keychain";

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) async fn get_own(_service: String) -> Result<Option<Vec<u8>>, String> {
    Err(NO_KEYCHAIN.to_owned())
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) async fn set_own(_service: String, _secret: Vec<u8>) -> Result<(), String> {
    Err(NO_KEYCHAIN.to_owned())
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) async fn delete_own(_service: String) -> Result<(), String> {
    Err(NO_KEYCHAIN.to_owned())
}
