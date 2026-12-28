//! What each supported provider needs in the User Config (spec §8, docs/research/crate-fitness.md).

use super::s3::{Addressing, S3Settings};

const TIGRIS_ENDPOINT: &str = "https://t3.storage.dev";
const MINIO_ENDPOINT: &str = "http://localhost:9000";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    R2,
    Aws,
    Minio,
    Tigris,
    Folder,
    Git,
    Github,
}

/// What the user may already have said. Anything given wins over the preset.
#[derive(Debug, Clone, Copy, Default)]
pub struct PresetInput<'a> {
    /// The Cloudflare account, for R2's endpoint.
    pub account_id: Option<&'a str>,
    pub bucket: &'a str,
    pub endpoint: Option<&'a str>,
    pub region: Option<&'a str>,
    pub addressing: Option<Addressing>,
}

impl Preset {
    pub const ALL: [Self; 7] = [
        Self::Github,
        Self::Git,
        Self::R2,
        Self::Aws,
        Self::Minio,
        Self::Tigris,
        Self::Folder,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::R2 => "r2",
            Self::Aws => "aws",
            Self::Minio => "minio",
            Self::Tigris => "tigris",
            Self::Folder => "folder",
            Self::Git => "git",
            Self::Github => "github",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::R2 => "Cloudflare R2",
            Self::Aws => "AWS S3",
            Self::Minio => "MinIO",
            Self::Tigris => "Tigris",
            Self::Folder => "a local folder",
            Self::Github => "a private GitHub repository",
            Self::Git => "a git repository anywhere else",
        }
    }

    /// The endpoint offered when the user has to give one.
    pub fn suggested_endpoint(self) -> Option<&'static str> {
        (self == Self::Minio).then_some(MINIO_ENDPOINT)
    }

    /// The settings of an `s3://` Store with this provider, or what is missing.
    pub fn s3_settings(self, input: &PresetInput<'_>) -> Result<S3Settings, &'static str> {
        let endpoint = input.endpoint.map(str::to_owned);
        let (endpoint, region, addressing) = match self {
            Self::R2 => {
                let endpoint = match (endpoint, input.account_id) {
                    // Given for jurisdictions such as `<account>.eu.r2.cloudflarestorage.com`.
                    (Some(endpoint), _) => endpoint,
                    (None, Some(account)) => {
                        format!("https://{account}.r2.cloudflarestorage.com")
                    }
                    (None, None) => return Err("R2 needs the Cloudflare account id"),
                };
                (Some(endpoint), Some("auto"), Addressing::Path)
            }
            Self::Aws => {
                if input.region.is_none() {
                    return Err("AWS needs the bucket's region");
                }
                // A dot in the bucket name would not match AWS's wildcard certificate.
                let addressing = if input.bucket.contains('.') {
                    Addressing::Path
                } else {
                    Addressing::Virtual
                };
                (endpoint, None, addressing)
            }
            Self::Minio => (
                Some(endpoint.ok_or("MinIO needs the server's endpoint")?),
                Some("us-east-1"),
                Addressing::Path,
            ),
            // Buckets made since February 2025 have no path-style URLs.
            Self::Tigris => (
                Some(endpoint.unwrap_or_else(|| TIGRIS_ENDPOINT.to_owned())),
                Some("auto"),
                Addressing::Virtual,
            ),
            Self::Folder | Self::Git | Self::Github => {
                return Err("only a bucket has S3 settings");
            }
        };
        Ok(S3Settings {
            endpoint,
            region: input.region.or(region).map(str::to_owned),
            addressing: input.addressing.unwrap_or(addressing),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(
        preset: Preset,
        input: PresetInput<'_>,
    ) -> Option<(Option<String>, Option<String>, Addressing)> {
        preset
            .s3_settings(&input)
            .ok()
            .map(|found| (found.endpoint, found.region, found.addressing))
    }

    #[test]
    fn presets_fill_in_endpoint_region_and_addressing() {
        let bare = PresetInput {
            bucket: "bkt",
            ..PresetInput::default()
        };
        let some = |endpoint: Option<&str>, region: &str, addressing| {
            Some((
                endpoint.map(str::to_owned),
                Some(region.to_owned()),
                addressing,
            ))
        };
        let account = PresetInput {
            account_id: Some("acct"),
            ..bare
        };
        assert_eq!(
            settings(Preset::R2, account),
            some(
                Some("https://acct.r2.cloudflarestorage.com"),
                "auto",
                Addressing::Path
            )
        );
        let europe = PresetInput {
            endpoint: Some("https://acct.eu.r2.cloudflarestorage.com"),
            ..account
        };
        assert_eq!(
            settings(Preset::R2, europe)
                .and_then(|found| found.0)
                .as_deref(),
            europe.endpoint
        );
        let regional = PresetInput {
            region: Some("eu-west-1"),
            ..bare
        };
        assert_eq!(
            settings(Preset::Aws, regional),
            some(None, "eu-west-1", Addressing::Virtual)
        );
        let dotted = PresetInput {
            bucket: "a.b",
            ..regional
        };
        assert_eq!(
            settings(Preset::Aws, dotted),
            some(None, "eu-west-1", Addressing::Path)
        );
        let local = PresetInput {
            endpoint: Preset::Minio.suggested_endpoint(),
            ..bare
        };
        assert_eq!(
            settings(Preset::Minio, local),
            some(Some("http://localhost:9000"), "us-east-1", Addressing::Path)
        );
        assert_eq!(
            settings(Preset::Tigris, bare),
            some(Some("https://t3.storage.dev"), "auto", Addressing::Virtual)
        );
        for preset in [Preset::R2, Preset::Aws, Preset::Minio, Preset::Folder] {
            assert_eq!(settings(preset, bare), None, "{preset:?}");
        }
    }
}
