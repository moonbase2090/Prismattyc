// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use semver::Version;
use serde::{Deserialize, Serialize};

use super::manifest::validate_plugin_id;
use super::package::{digest, valid_digest, Package, MAX_PACKAGE_BYTES};
use crate::release_update::{download_bounded, fetch_release_json, Release, REPOSITORY};

const CATALOG_TAG_PREFIX: &str = "pmux-plugins-v";
const CATALOG_ASSET: &str = "pmux-plugins.json";
include!(concat!(env!("OUT_DIR"), "/plugin_catalog.rs"));

pub(super) fn bundled_identity() -> Result<serde_json::Value> {
    let catalog = Catalog::bundled()?;
    Ok(serde_json::json!({
        "version": 1,
        "format": "pmux-contained-plugin-consumer-v1",
        "core_version": env!("CARGO_PKG_VERSION"),
        "core_revision": prismattyc_core::git_hash(),
        "catalog_sha256": digest(BUNDLED_INDEX),
        "pin_sha256": BUNDLED_PIN.map(digest),
        "receipt_sha256": BUNDLED_RECEIPT.map(digest),
        "packages": catalog.list(),
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogEntry {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub bytes: u64,
}

impl CatalogEntry {
    pub(super) fn validate(&self) -> Result<()> {
        validate_plugin_id(&self.id)?;
        Version::parse(&self.version)?;
        ensure!(valid_digest(&self.sha256), "invalid package digest");
        ensure!(
            self.bytes > 0 && self.bytes <= MAX_PACKAGE_BYTES as u64,
            "invalid package size"
        );
        Ok(())
    }

    pub(super) fn verify(&self, bytes: &[u8]) -> Result<()> {
        self.validate()?;
        ensure!(
            bytes.len() as u64 == self.bytes && digest(bytes) == self.sha256,
            "package size or digest does not match its trusted catalog"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u16,
    packages: Vec<CatalogEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Provenance {
    CoreBundle { core: String, revision: String },
    OfficialRelease { tag: String },
}

impl Provenance {
    pub(super) fn validate(&self) -> Result<()> {
        match self {
            Self::CoreBundle { core, revision } => {
                Version::parse(core)?;
                ensure!(
                    revision.len() <= 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "invalid core package provenance"
                );
            }
            Self::OfficialRelease { tag } => {
                catalog_version(tag).context("invalid official package provenance")?;
            }
        }
        Ok(())
    }
}

enum Source {
    Bundled(&'static [u8]),
    Official(String),
}

pub(super) struct TrustedEntry {
    pub entry: CatalogEntry,
    pub provenance: Provenance,
    source: Source,
}

impl TrustedEntry {
    pub(super) fn download(&self) -> Result<Vec<u8>> {
        match &self.source {
            Source::Bundled(bytes) => Ok(bytes.to_vec()),
            Source::Official(url) => download_bounded(url, self.entry.bytes as usize),
        }
    }
}

pub(super) struct Catalog(BTreeMap<(String, String), TrustedEntry>);

pub(super) fn bundled_archive(digest: &str) -> Option<&'static [u8]> {
    BUNDLED_PACKAGES
        .iter()
        .find(|(sha, _)| *sha == digest)
        .map(|(_, bytes)| *bytes)
}

impl Catalog {
    pub(super) fn bundled() -> Result<Self> {
        let mut catalog = Self(BTreeMap::new());
        for entry in parse(BUNDLED_INDEX)? {
            let bytes =
                bundled_archive(&entry.sha256).context("core package resource is missing")?;
            entry.verify(bytes)?;
            catalog.insert(TrustedEntry {
                entry,
                provenance: Provenance::CoreBundle {
                    core: prismattyc_core::package_version().into(),
                    revision: prismattyc_core::git_hash().into(),
                },
                source: Source::Bundled(bytes),
            })?;
        }
        Ok(catalog)
    }

    /// Explicit catalog refresh. Package releases use a separate tag grammar,
    /// so the core updater's semver release selection never selects them.
    pub(super) fn refreshed() -> Result<Self> {
        let release = newest_catalog_release(fetch_release_json)?;
        let (_, published) = Self::published(&release)?;
        let mut catalog = Self::bundled()?;
        for entry in published.0.into_values() {
            catalog.insert(entry)?;
        }
        Ok(catalog)
    }

    pub(super) fn at_tag(tag: &str) -> Result<(Vec<u8>, Self, Release)> {
        catalog_version(tag).context("invalid official catalog tag")?;
        let release: Release = serde_json::from_slice(&fetch_release_json(&format!(
            "https://api.github.com/repos/{REPOSITORY}/releases/tags/{tag}"
        ))?)?;
        ensure!(release.tag_name == tag, "official catalog tag mismatch");
        let (bytes, catalog) = Self::published(&release)?;
        Ok((bytes, catalog, release))
    }

    fn published(release: &Release) -> Result<(Vec<u8>, Self)> {
        ensure!(
            !release.draft && release.immutable && release.prerelease,
            "official plug-in catalogs must be published immutable prereleases"
        );
        catalog_version(&release.tag_name).context("invalid official catalog tag")?;
        let asset = release
            .assets
            .iter()
            .find(|asset| asset.name == CATALOG_ASSET)
            .context("official plug-in catalog asset is missing")?;
        ensure!(asset.size <= 512 * 1024, "catalog exceeds its byte budget");
        let url = asset_url(&release.tag_name, CATALOG_ASSET);
        ensure!(
            asset.browser_download_url == url,
            "unexpected catalog publication source"
        );
        let bytes = download_bounded(&url, asset.size as usize)?;
        ensure!(
            bytes.len() as u64 == asset.size
                && asset.digest.as_deref() == Some(format!("sha256:{}", digest(&bytes)).as_str()),
            "catalog size or digest mismatch"
        );
        let mut catalog = Self(BTreeMap::new());
        for entry in parse(&bytes)? {
            let name = format!("{}.pmux-plugin", entry.sha256);
            let asset = release
                .assets
                .iter()
                .find(|asset| asset.name == name)
                .context("catalog package is missing from its immutable release")?;
            let url = asset_url(&release.tag_name, &name);
            ensure!(
                asset.size == entry.bytes
                    && asset.digest.as_deref() == Some(format!("sha256:{}", entry.sha256).as_str())
                    && asset.browser_download_url == url,
                "catalog package does not match its official release metadata"
            );
            catalog.insert(TrustedEntry {
                entry,
                provenance: Provenance::OfficialRelease {
                    tag: release.tag_name.clone(),
                },
                source: Source::Official(url),
            })?;
        }
        Ok((bytes, catalog))
    }

    pub(super) fn list(&self) -> Vec<CatalogEntry> {
        self.0.values().map(|entry| entry.entry.clone()).collect()
    }

    pub(super) fn get(&self, id: &str, version: Option<&str>) -> Result<&TrustedEntry> {
        self.0.values().filter(|entry| entry.entry.id == id && version.is_none_or(|version| entry.entry.version == version))
            .max_by_key(|entry| Version::parse(&entry.entry.version).expect("validated catalog version"))
            .context("plug-in version is not in the trusted catalog; refresh discovery or update the core package")
    }

    pub(super) fn newest_compatible_bundle(
        &self,
        id: &str,
        after: Option<&str>,
    ) -> Result<Option<&TrustedEntry>> {
        let after = after.map(Version::parse).transpose()?;
        let mut candidates = self
            .0
            .values()
            .filter(|entry| entry.entry.id == id)
            .map(|entry| {
                let version =
                    Version::parse(&entry.entry.version).expect("validated catalog version");
                (version, entry)
            })
            .filter(|(version, _)| after.as_ref().is_none_or(|after| version > after))
            .collect::<Vec<_>>();
        candidates.sort_by(|(a, _), (b, _)| b.cmp(a));
        for (_, entry) in candidates {
            let Source::Bundled(bytes) = entry.source else {
                continue;
            };
            if Package::parse(bytes)?.manifest.compatibility().is_ok() {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    fn insert(&mut self, entry: TrustedEntry) -> Result<()> {
        let key = (entry.entry.id.clone(), entry.entry.version.clone());
        if let Some(old) = self.0.get(&key) {
            ensure!(
                old.entry == entry.entry,
                "published plug-in version changed its immutable bytes"
            );
        } else {
            self.0.insert(key, entry);
        }
        Ok(())
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Vec<CatalogEntry>> {
    ensure!(bytes.len() <= 512 * 1024, "catalog exceeds its byte budget");
    let document: Document = serde_json::from_slice(bytes)?;
    ensure!(
        document.version == 1 && document.packages.len() <= 256,
        "unsupported or oversized plug-in catalog"
    );
    let mut seen = std::collections::BTreeSet::new();
    for entry in &document.packages {
        entry.validate()?;
        ensure!(
            seen.insert((&entry.id, &entry.version)),
            "duplicate catalog package version"
        );
    }
    Ok(document.packages)
}

/// The release listing is read in pages of this many releases. A core
/// release carries about 50 KB of asset metadata, so a page of 30 is about
/// 2 MB, half the reply limit; one page of 100 passed the limit once the
/// repository held 87 releases.
const CATALOG_PAGE_SIZE: usize = 30;
/// Catalogs ship with most core releases, so the newest one is normally on
/// the first page; the lookup reads at most this many.
const CATALOG_PAGES: usize = 4;

/// The newest published catalog release. GitHub lists releases newest first,
/// so the lookup stops at the first page that holds a catalog, at the end of
/// the listing, or after [`CATALOG_PAGES`] pages.
fn newest_catalog_release(fetch: impl Fn(&str) -> Result<Vec<u8>>) -> Result<Release> {
    for page in 1..=CATALOG_PAGES {
        let url = format!(
            "https://api.github.com/repos/{REPOSITORY}/releases?per_page={CATALOG_PAGE_SIZE}&page={page}"
        );
        let releases: Vec<Release> = fetch(&url)
            .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
            .with_context(|| format!("read page {page} of the plug-in catalog listing"))?;
        let last = releases.len() < CATALOG_PAGE_SIZE;
        let newest = releases
            .into_iter()
            .filter(|release| !release.draft && release.immutable && release.prerelease)
            .filter_map(|release| {
                catalog_version(&release.tag_name).map(|version| (version, release))
            })
            .max_by(|(a, _), (b, _)| a.cmp(b));
        if let Some((_, release)) = newest {
            return Ok(release);
        }
        if last {
            break;
        }
    }
    bail!("no published immutable official plug-in catalog is available")
}

pub(super) fn catalog_version(tag: &str) -> Option<Version> {
    let version = Version::parse(tag.strip_prefix(CATALOG_TAG_PREFIX)?).ok()?;
    (version.pre.is_empty() && version.build.is_empty()).then_some(version)
}

pub(super) fn asset_url(tag: &str, name: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_versions_and_package_authority_are_separate_from_core_versions() {
        assert_eq!(
            catalog_version("pmux-plugins-v1.2.0").unwrap(),
            Version::new(1, 2, 0)
        );
        assert!(catalog_version("v0.3.53").is_none());
        assert!(catalog_version("pmux-plugins-v1.0.0-rc.1").is_none());
        assert!(parse(br#"{"version":1,"packages":[],"executable":"run"}"#).is_err());
        let entry = CatalogEntry {
            id: "org.moonbase.example".into(),
            version: "1.0.0".into(),
            sha256: digest(b"package"),
            bytes: 7,
        };
        entry.verify(b"package").unwrap();
        assert!(entry.verify(b"changed").is_err());
    }

    /// A page of the GitHub release listing, newest first, as `(tag,
    /// prerelease, immutable)`.
    fn page(releases: &[(String, bool, bool)]) -> Vec<u8> {
        serde_json::to_vec(
            &releases
                .iter()
                .map(|(tag, prerelease, immutable)| {
                    serde_json::json!({"tag_name": tag, "draft": false, "prerelease": prerelease,
                        "immutable": immutable, "assets": []})
                })
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    /// `count` core releases, as the listing carries them between catalogs.
    fn core_releases(count: usize) -> Vec<(String, bool, bool)> {
        (0..count)
            .map(|n| (format!("v0.3.{}", 900 - n), false, true))
            .collect()
    }

    fn catalog_release(version: &str, immutable: bool) -> (String, bool, bool) {
        (format!("pmux-plugins-v{version}"), true, immutable)
    }

    /// Looks up the newest catalog in `pages`, returning it and every URL
    /// the lookup asked for.
    fn lookup(pages: Vec<Vec<u8>>) -> (Result<Release>, Vec<String>) {
        let pages = std::cell::RefCell::new(pages.into_iter());
        let asked = std::cell::RefCell::new(Vec::new());
        let found = newest_catalog_release(|url| {
            asked.borrow_mut().push(url.to_owned());
            pages
                .borrow_mut()
                .next()
                .context("the listing has no more pages")
        });
        (found, asked.into_inner())
    }

    #[test]
    fn refresh_reads_small_pages_until_one_holds_a_catalog() {
        let mut second = core_releases(3);
        second.push(catalog_release("9.0.0", false));
        second.push(catalog_release("1.5.0", true));
        second.push(catalog_release("1.4.0", true));
        second.extend(core_releases(CATALOG_PAGE_SIZE - 6));
        let (found, asked) = lookup(vec![
            page(&core_releases(CATALOG_PAGE_SIZE)),
            page(&second),
            page(&[catalog_release("2.0.0", true)]),
        ]);
        assert_eq!(
            found.unwrap().tag_name,
            "pmux-plugins-v1.5.0",
            "a mutable catalog is skipped"
        );
        assert_eq!(
            asked,
            [1, 2].map(|n| format!(
                "https://api.github.com/repos/{REPOSITORY}/releases?per_page={CATALOG_PAGE_SIZE}&page={n}"
            )),
            "the lookup stops at the first page that holds a catalog"
        );
    }

    #[test]
    fn refresh_gives_up_after_its_page_budget_or_the_last_page() {
        let full = || page(&core_releases(CATALOG_PAGE_SIZE));
        let (found, asked) = lookup((0..CATALOG_PAGES + 1).map(|_| full()).collect());
        let error = format!("{:#}", found.unwrap_err());
        assert!(
            error.contains("no published immutable official plug-in catalog"),
            "{error}"
        );
        assert_eq!(asked.len(), CATALOG_PAGES);

        let (found, asked) = lookup(vec![full(), page(&core_releases(2)), full()]);
        assert!(found.is_err());
        assert_eq!(asked.len(), 2, "a short page is the end of the listing");
    }

    #[test]
    fn a_listing_page_that_fails_names_the_catalog_lookup() {
        let (found, _) = lookup(Vec::new());
        let error = format!("{:#}", found.unwrap_err());
        assert!(
            error.starts_with("read page 1 of the plug-in catalog listing"),
            "{error}"
        );
    }
}
