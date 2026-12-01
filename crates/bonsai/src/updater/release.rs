//! What the updater reads from GitHub: releases, their versions and notes,
//! and the manifest each release ships beside its disk image.

use std::cmp::Ordering;

use serde::Deserialize;

/// A release version, `major.minor.patch` with an optional pre-release
/// suffix (`1.0.0-beta.2`). A tag's leading `v` is ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        // Build metadata never orders versions.
        let text = text.split('+').next().unwrap_or(text);
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_owned())),
            Some(_) => return None,
            None => (text, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        let patch = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// This build's version.
    #[must_use]
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("the package version is semver")
    }

    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        self.pre.is_some()
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                // 1.0.0-beta comes before 1.0.0.
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some(a), Some(b)) => compare_pre(a, b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Semver pre-release order: numeric identifiers compare as numbers and
/// sort before alphanumeric ones.
fn compare_pre(a: &str, b: &str) -> Ordering {
    let mut a_ids = a.split('.');
    let mut b_ids = b.split('.');
    loop {
        match (a_ids.next(), b_ids.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

/// A file attached to a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// One published release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub tag: String,
    /// The release notes, Markdown.
    pub notes: String,
    /// The release's page on GitHub.
    pub page: String,
    /// `YYYY-MM-DD`, when GitHub gives a date.
    pub date: Option<String>,
    pub disk_image: Option<Asset>,
    pub manifest: Option<Asset>,
}

/// The name of the disk image a release ships.
pub const DISK_IMAGE: &str = "Bonsai.dmg";
/// The name of the manifest beside it.
pub const MANIFEST: &str = "Bonsai.release.plist";

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Reads GitHub's list of releases, leaving out drafts and tags that
/// aren't versions. Newest first.
pub fn parse_releases(json: &[u8]) -> Result<Vec<Release>, String> {
    let api: Vec<ApiRelease> = serde_json::from_slice(json)
        .map_err(|e| format!("GitHub sent releases Bonsai couldn't read: {e}"))?;
    let mut releases: Vec<Release> = api
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let version = Version::parse(&release.tag_name)?;
            let asset = |name: &str| {
                release
                    .assets
                    .iter()
                    .find(|a| a.name == name)
                    .map(|a| Asset {
                        name: a.name.clone(),
                        url: a.browser_download_url.clone(),
                        size: a.size,
                    })
            };
            Some(Release {
                version,
                disk_image: asset(DISK_IMAGE),
                manifest: asset(MANIFEST),
                tag: release.tag_name,
                notes: release.body.unwrap_or_default().replace("\r\n", "\n"),
                page: release.html_url,
                date: release
                    .published_at
                    .and_then(|d| d.get(..10).map(str::to_owned)),
            })
        })
        .collect();
    releases.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(releases)
}

/// The releases newer than `current` that can be installed, newest first.
/// Beta versions (`1.0.0-beta`) are offered only to people already on one.
#[must_use]
pub fn newer_releases(releases: &[Release], current: &Version) -> Vec<Release> {
    releases
        .iter()
        .filter(|r| r.version > *current)
        .filter(|r| !r.version.is_prerelease() || current.is_prerelease())
        .filter(|r| r.disk_image.is_some() && r.manifest.is_some())
        .cloned()
        .collect()
}

/// The notes of every release in `releases`, newest first, each under its
/// version, so someone skipping several versions sees all of them.
#[must_use]
pub fn combined_notes(releases: &[Release]) -> String {
    if let [only] = releases {
        return clean_notes(&only.notes);
    }
    releases
        .iter()
        .map(|release| {
            let date = release
                .date
                .as_ref()
                .map(|d| format!(" ({d})"))
                .unwrap_or_default();
            format!(
                "## Bonsai {}{date}\n\n{}",
                release.version,
                demote_headings(&clean_notes(&release.notes))
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Drops the download note the release workflow appends after a `---`
/// rule; it's about installing from the web page, not the app.
fn clean_notes(notes: &str) -> String {
    let notes = notes.trim();
    let notes = match notes.rfind("\n---") {
        Some(rule) if notes[rule..].to_lowercase().contains("download") => &notes[..rule],
        _ => notes,
    };
    notes.trim().to_owned()
}

/// Nests a release's own headings under the version heading.
fn demote_headings(notes: &str) -> String {
    notes
        .lines()
        .map(|line| {
            if line.starts_with('#') {
                format!("#{line}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The sections of `changelog` (Bonsai's CHANGELOG.md) for versions after
/// `since`, up to and including `until`, newest first: what's new since
/// the version someone updated from.
#[must_use]
pub fn changelog_between(changelog: &str, since: Option<&Version>, until: &Version) -> String {
    let mut sections = Vec::new();
    let mut current: Option<(Version, Vec<&str>)> = None;
    let flush = |section: Option<(Version, Vec<&str>)>, sections: &mut Vec<String>| {
        if let Some((version, lines)) = section
            && version <= *until
            && since.is_none_or(|since| version > *since)
        {
            let body = lines.join("\n").trim().to_owned();
            sections.push(format!("## Bonsai {version}\n\n{}", demote_headings(&body)));
        }
    };
    for line in changelog.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            flush(current.take(), &mut sections);
            current = heading
                .split_whitespace()
                .next()
                .and_then(Version::parse)
                .map(|v| (v, Vec::new()));
        } else if let Some((_, lines)) = current.as_mut() {
            lines.push(line);
        }
    }
    flush(current.take(), &mut sections);
    if since.is_none() {
        sections.truncate(1);
    }
    sections.join("\n\n")
}

/// The manifest the release workflow publishes beside the disk image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    pub archive_name: String,
    pub archive_size: u64,
    /// Lowercase hex.
    pub archive_sha256: String,
    pub bundle_identifier: String,
    pub team_identifier: Option<String>,
    pub notarized: bool,
}

/// Reads `Bonsai.release.plist`, a flat XML property list.
pub fn parse_manifest(xml: &str) -> Result<Manifest, String> {
    let mut values = std::collections::HashMap::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<key>") {
        rest = &rest[start + 5..];
        let end = rest.find("</key>").ok_or("The manifest is cut short.")?;
        let key = rest[..end].trim().to_owned();
        rest = rest[end + 6..].trim_start();
        let value = if let Some(after) = rest.strip_prefix("<true/>") {
            rest = after;
            "true".to_owned()
        } else if let Some(after) = rest.strip_prefix("<false/>") {
            rest = after;
            "false".to_owned()
        } else {
            let open_end = rest.find('>').ok_or("The manifest is cut short.")?;
            let tag = rest[1..open_end].to_owned();
            let close = format!("</{tag}>");
            let body_end = rest.find(&close).ok_or("The manifest is cut short.")?;
            let value = unescape(&rest[open_end + 1..body_end]);
            rest = &rest[body_end + close.len()..];
            value
        };
        values.insert(key, value);
    }
    let get = |key: &str| {
        values
            .get(key)
            .cloned()
            .ok_or_else(|| format!("The manifest has no {key}."))
    };
    let sha = get("archiveSHA256")?.to_lowercase();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("The manifest's checksum isn't a SHA-256.".to_owned());
    }
    Ok(Manifest {
        version: get("version")?,
        archive_name: get("archiveName")?,
        archive_size: get("archiveByteSize")?
            .parse()
            .map_err(|_| "The manifest's size isn't a number.".to_owned())?,
        archive_sha256: sha,
        bundle_identifier: get("bundleIdentifier")?,
        team_identifier: values.get("teamIdentifier").cloned(),
        notarized: values.get("notarized").is_some_and(|v| v == "true"),
    })
}

fn unescape(text: &str) -> String {
    text.trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_parse_and_order_like_semver() {
        assert_eq!(v("v0.26.0"), v("0.26.0"));
        assert_eq!(v("1.2"), v("1.2.0"));
        assert!(v("0.27.0") > v("0.26.9"));
        assert!(v("0.26.10") > v("0.26.9"));
        assert!(v("1.0.0") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.2") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.10") > v("1.0.0-rc.9"));
        assert!(v("1.0.0-beta") > v("1.0.0-alpha"));
        assert_eq!(v("1.0.0+build.5"), v("1.0.0"));
        assert_eq!(v("1.0.0-rc.1").to_string(), "1.0.0-rc.1");
        for bad in ["", "v", "nightly", "1.x", "1.2.3.4", "1.0.0-"] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
        assert!(Version::current() >= v("0.26.0"));
    }

    const RELEASES: &str = r####"[
      {"tag_name":"v0.25.0","body":"Older.","html_url":"https://x/0.25","draft":false,"published_at":"2026-11-28T10:00:00Z",
       "assets":[{"name":"Bonsai.dmg","browser_download_url":"https://x/25.dmg","size":10},
                 {"name":"Bonsai.release.plist","browser_download_url":"https://x/25.plist","size":1}]},
      {"tag_name":"v0.27.0","body":"### New\r\n- A thing\r\n\r\n---\r\nDownload Bonsai.dmg below.","html_url":"https://x/0.27","published_at":"2026-12-05T10:00:00Z",
       "assets":[{"name":"Bonsai.dmg","browser_download_url":"https://x/27.dmg","size":20},
                 {"name":"Bonsai.release.plist","browser_download_url":"https://x/27.plist","size":1}]},
      {"tag_name":"v0.28.0","body":"Draft","draft":true,"assets":[]},
      {"tag_name":"v0.26.1","body":"Fix.","html_url":"https://x/0.26.1","assets":[
        {"name":"Bonsai.dmg","browser_download_url":"https://x/261.dmg","size":20},
        {"name":"Bonsai.release.plist","browser_download_url":"https://x/261.plist","size":1}]},
      {"tag_name":"v0.26.2","body":"No files yet.","assets":[]},
      {"tag_name":"v1.0.0-beta.1","body":"Beta.","assets":[
        {"name":"Bonsai.dmg","browser_download_url":"https://x/b.dmg","size":20},
        {"name":"Bonsai.release.plist","browser_download_url":"https://x/b.plist","size":1}]},
      {"tag_name":"nightly","body":"","assets":[]}
    ]"####;

    #[test]
    fn finds_the_installable_newer_releases() {
        let releases = parse_releases(RELEASES.as_bytes()).unwrap();
        let tags: Vec<_> = releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(
            tags,
            ["v1.0.0-beta.1", "v0.27.0", "v0.26.2", "v0.26.1", "v0.25.0"]
        );
        let newer = newer_releases(&releases, &v("0.26.0"));
        let tags: Vec<_> = newer.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(tags, ["v0.27.0", "v0.26.1"], "no drafts, betas or files");
        assert_eq!(newer[0].date.as_deref(), Some("2026-12-05"));
        assert_eq!(newer[0].disk_image.as_ref().unwrap().size, 20);
        assert_eq!(newer_releases(&releases, &v("0.27.0")), Vec::new());
        // Someone on a beta is offered betas.
        let beta = newer_releases(&releases, &v("1.0.0-alpha"));
        assert_eq!(beta[0].tag, "v1.0.0-beta.1");
    }

    #[test]
    fn notes_drop_the_download_note_and_nest_under_each_version() {
        let releases = parse_releases(RELEASES.as_bytes()).unwrap();
        let newer = newer_releases(&releases, &v("0.26.0"));
        assert_eq!(combined_notes(&newer[..1]), "### New\n- A thing");
        let both = combined_notes(&newer);
        assert!(both.starts_with("## Bonsai 0.27.0 (2026-12-05)\n\n#### New\n- A thing"));
        assert!(both.contains("## Bonsai 0.26.1\n\nFix."));
        assert!(!both.contains("Download"));
    }

    #[test]
    fn changelog_sections_since_the_last_version() {
        let changelog = "# Changelog\n\nIntro.\n\n## 0.27.0 (2026-12-05)\n\n### New\n\n- C\n\n## 0.26.1 (2026-12-02)\n\n- B\n\n## 0.26.0 (2026-12-01)\n\n- A\n";
        let notes = changelog_between(changelog, Some(&v("0.26.0")), &v("0.27.0"));
        assert_eq!(
            notes,
            "## Bonsai 0.27.0\n\n#### New\n\n- C\n\n## Bonsai 0.26.1\n\n- B"
        );
        // With no earlier version, only this one's notes.
        let notes = changelog_between(changelog, None, &v("0.26.1"));
        assert_eq!(notes, "## Bonsai 0.26.1\n\n- B");
        // The embedded changelog covers this build.
        let ours = changelog_between(
            include_str!("../../../../CHANGELOG.md"),
            None,
            &Version::current(),
        );
        assert!(ours.starts_with(&format!("## Bonsai {}", Version::current())));
    }

    #[test]
    fn reads_the_release_manifest() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
	<key>appName</key>
	<string>Bonsai</string>
	<key>archiveByteSize</key>
	<integer>19268540</integer>
	<key>archiveName</key>
	<string>Bonsai.dmg</string>
	<key>archiveSHA256</key>
	<string>CC9B5CD0332B8589E30A3819E9F6A62072AC7E2B70D998F9DF08047AE1C68998</string>
	<key>bundleIdentifier</key>
	<string>dev.bonsai.Bonsai</string>
	<key>notarized</key>
	<true/>
	<key>signingIdentity</key>
	<string>Developer ID Application: A &amp; B (KZX5HZ32P9)</string>
	<key>teamIdentifier</key>
	<string>KZX5HZ32P9</string>
	<key>version</key>
	<string>0.25.0</string>
</dict>
</plist>"#;
        let manifest = parse_manifest(xml).unwrap();
        assert_eq!(manifest.archive_size, 19_268_540);
        assert_eq!(
            manifest.archive_sha256,
            "cc9b5cd0332b8589e30a3819e9f6a62072ac7e2b70d998f9df08047ae1c68998"
        );
        assert_eq!(manifest.team_identifier.as_deref(), Some("KZX5HZ32P9"));
        assert_eq!(manifest.version, "0.25.0");
        assert!(manifest.notarized);
        assert!(parse_manifest("<plist><dict></dict></plist>").is_err());
        let bad = xml.replace("CC9B5CD0", "nothex!!");
        assert!(parse_manifest(&bad).is_err());
    }
}
