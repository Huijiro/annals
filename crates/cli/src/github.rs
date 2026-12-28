//! A git Store in a GitHub repository, found or made through the `gh` command.

use std::process::{Command, Output, Stdio};

use anyhow::{Context as _, bail};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    owner: String,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub name_with_owner: String,
    visibility: String,
    viewer_permission: String,
}

impl Found {
    pub fn is_public(&self) -> bool {
        // An internal repository is seen by a whole enterprise, but by no stranger.
        self.visibility.eq_ignore_ascii_case("public")
    }

    pub fn can_push(&self) -> bool {
        matches!(
            self.viewer_permission.to_ascii_uppercase().as_str(),
            "ADMIN" | "MAINTAIN" | "WRITE"
        )
    }

    pub fn clone_url(&self) -> String {
        format!("https://github.com/{}.git", self.name_with_owner)
    }
}

impl Repository {
    /// `owner/name`, or the repository's address in any of its spellings.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let path = [
            "https://github.com/",
            "ssh://git@github.com/",
            "git@github.com:",
            "github.com/",
        ]
        .iter()
        .find_map(|prefix| text.trim().strip_prefix(prefix))
        .unwrap_or(text.trim());
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let valid = |part: &str| {
            !part.is_empty()
                && !part.starts_with(['-', '.'])
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        match path.split_once('/') {
            Some((owner, name)) if valid(owner) && valid(name) => Ok(Self {
                owner: owner.to_owned(),
                name: name.to_owned(),
            }),
            _ => bail!("{text:?} is not a GitHub repository; give it as owner/name"),
        }
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// `None` when there is no such repository, or none this login can see.
    pub fn find(&self) -> anyhow::Result<Option<Found>> {
        let output = gh(&[
            "repo",
            "view",
            &self.full_name(),
            "--json",
            "nameWithOwner,visibility,viewerPermission",
        ])?;
        if output.status.success() {
            return serde_json::from_slice(&output.stdout)
                .map(Some)
                .context("`gh repo view` answered something unexpected");
        }
        let said = String::from_utf8_lossy(&output.stderr);
        if said.contains("Could not resolve to a Repository") {
            return Ok(None);
        }
        bail!(
            "`gh repo view {}` failed: {}",
            self.full_name(),
            said.trim()
        )
    }

    pub fn create_private(&self) -> anyhow::Result<()> {
        let output = gh(&[
            "repo",
            "create",
            &self.full_name(),
            "--private",
            "--description",
            "Agent memory, written by annals",
        ])?;
        if output.status.success() {
            return Ok(());
        }
        bail!(
            "`gh repo create {}` failed: {}",
            self.full_name(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
}

fn gh(args: &[&str]) -> anyhow::Result<Output> {
    Command::new("gh")
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .output()
        .context(
            "the GitHub CLI `gh` could not be run. Install it and run `gh auth login`, or use \
             --preset git with the repository's clone URL",
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories_are_named_in_any_spelling() {
        for text in [
            "me/memory",
            "https://github.com/me/memory",
            "https://github.com/me/memory.git",
            "git@github.com:me/memory.git",
        ] {
            assert_eq!(Repository::parse(text).unwrap().full_name(), "me/memory");
        }
        for bad in [
            "memory",
            "me/",
            "me/a/b",
            "--me/x",
            "https://gitlab.com/me/x",
        ] {
            assert!(Repository::parse(bad).is_err(), "{bad}");
        }
    }
}
