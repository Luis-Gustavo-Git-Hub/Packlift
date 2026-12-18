use std::{fs, path::Path};

use serde_json::Value;

use crate::{
    core::{PackliftError, Result},
    system::{sha256, Runner},
};

pub fn direct_appimage_source(source: &str) -> bool {
    if let Some(url) = source.strip_prefix("https://") {
        return split_https(url).is_some_and(|(_, path)| {
            path.rsplit_once('.')
                .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("AppImage"))
        });
    }
    if let Some(url) = source.strip_prefix("ftp://") {
        return split_ftp(url).is_some_and(|(_, path)| {
            path.rsplit_once('.')
                .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("AppImage"))
        });
    }
    release_parts(source).is_some()
}

fn split_https(value: &str) -> Option<(&str, &str)> {
    let (host, path) = value.split_once('/')?;
    (!host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        && !path.is_empty()
        && !path.contains(['?', '#', '\\', '|', '%'])
        && !value.chars().any(|c| c.is_control() || c.is_whitespace()))
    .then_some((host, path))
}

fn split_ftp(value: &str) -> Option<(&str, &str)> {
    let (authority, path) = value.split_once('/')?;
    let (host, port) = authority
        .split_once(':')
        .map_or((authority, None), |(host, port)| (host, Some(port)));
    (!host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        && port.is_none_or(|port| port.parse::<u16>().is_ok_and(|number| number != 0))
        && !path.is_empty()
        && !path.contains(['?', '#', '\\', '|', '%'])
        && !value.chars().any(|c| c.is_control() || c.is_whitespace()))
    .then_some((authority, path))
}

fn release_parts(source: &str) -> Option<(&str, &str, &str, &str)> {
    let mut fields = source.split('|');
    let kind = fields.next()?;
    let (host, repo) = split_https(fields.next()?.strip_prefix("https://")?)?;
    let pattern = fields.next()?;
    let components = repo.split('/').collect::<Vec<_>>();
    if fields.next().is_some()
        || components.len() < 2
        || (kind != "gitlab" && components.len() != 2)
        || components.iter().any(|part| {
            part.is_empty()
                || matches!(*part, "." | "..")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
        || !pattern.ends_with(".AppImage")
        || !pattern
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'*' | b'?'))
    {
        return None;
    }
    match kind {
        "github" if host == "github.com" => {}
        "gitlab" | "forgejo" => {}
        "codeberg" if host == "codeberg.org" => {}
        _ => return None,
    }
    Some((kind, host, repo, pattern))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectDownload {
    pub url: String,
    pub version: String,
    pub notes: String,
    pub size: Option<u64>,
    pub checksum: Option<String>,
    pub checksum_url: Option<String>,
    pub condition: Option<String>,
}

fn curl_args(limit: u64, seconds: u64, protocol: &str) -> Vec<String> {
    vec![
        "curl".into(),
        "--disable".into(),
        "--fail".into(),
        "--silent".into(),
        "--show-error".into(),
        "--location".into(),
        "--globoff".into(),
        "--max-redirs".into(),
        "5".into(),
        "--proto".into(),
        format!("={protocol}"),
        "--proto-redir".into(),
        format!("={protocol}"),
        "--connect-timeout".into(),
        "10".into(),
        "--max-time".into(),
        seconds.to_string(),
        "--max-filesize".into(),
        limit.to_string(),
    ]
}

fn local_curl(runner: &Runner) -> bool {
    !runner.sandbox || Path::new("/usr/bin/curl").is_file() || Path::new("/app/bin/curl").is_file()
}

fn remote_text(runner: &Runner, url: &str, extra: &[&str], limit: u64) -> Result<String> {
    let protocol = if url.starts_with("ftp://") {
        "ftp"
    } else {
        "https"
    };
    let mut args = curl_args(limit, 30, protocol);
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    args.extend(["--".into(), url.into()]);
    let bytes = runner.capture_bytes_limited(&args, local_curl(runner), limit)?;
    String::from_utf8(bytes).map_err(|_| invalid_response())
}

fn invalid_response() -> PackliftError {
    PackliftError::Message("The AppImage source returned incomplete or invalid data.".into())
}

pub fn resolve_direct(runner: &Runner, source: &str) -> Result<DirectDownload> {
    if let Some((kind, host, repo, pattern)) = release_parts(source) {
        let api = match kind {
            "github" => format!("https://api.github.com/repos/{repo}/releases/latest"),
            "gitlab" => format!(
                "https://{host}/api/v4/projects/{}/releases/permalink/latest",
                repo.replace('/', "%2F")
            ),
            _ => format!("https://{host}/api/v1/repos/{repo}/releases/latest"),
        };
        let response = remote_text(runner, &api, &[], 2 * 1024 * 1024)?;
        return select_release(serde_json::from_str(&response)?, kind, pattern);
    }
    if source.starts_with("ftp://") {
        let response = remote_text(runner, source, &["--head"], 64 * 1024)?;
        return ftp_static_version(source, &response);
    }
    let response = remote_text(runner, source, &["--head"], 64 * 1024)?;
    static_version(source, &response)
}

fn ftp_static_version(source: &str, headers: &str) -> Result<DirectDownload> {
    let mut modified = None;
    let mut size = None;
    for line in headers.lines() {
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim();
            if value.is_empty() || value.contains(char::is_control) {
                continue;
            }
            if name.eq_ignore_ascii_case("last-modified") {
                modified = Some(value);
            } else if name.eq_ignore_ascii_case("content-length") {
                size = value.parse::<u64>().ok();
            }
        }
    }
    let (Some(modified), Some(size)) = (modified, size) else {
        return Err(PackliftError::Message(
            "The FTP server must provide the AppImage modification time and size.".into(),
        ));
    };
    Ok(DirectDownload {
        notes: String::new(),
        url: source.into(),
        size: Some(size),
        version: format!("ftp:{modified}:{size}"),
        checksum: None,
        checksum_url: None,
        condition: None,
    })
}

fn static_version(source: &str, headers: &str) -> Result<DirectDownload> {
    let mut size = None;
    let mut etag = None;
    let mut modified = None;
    for line in headers.lines() {
        if line.starts_with("HTTP/") {
            size = None;
            etag = None;
            modified = None;
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim();
            if value.is_empty() || value.contains(char::is_control) {
                continue;
            }
            if name.eq_ignore_ascii_case("content-length") {
                size = value.parse().ok();
            } else if name.eq_ignore_ascii_case("etag") {
                etag = Some(value);
            } else if name.eq_ignore_ascii_case("last-modified") {
                modified = Some(value);
            }
        }
    }
    let version = if let Some(etag) = etag {
        format!("etag:{etag}")
    } else if let Some(modified) = modified {
        format!("modified:{modified}")
    } else {
        return Err(PackliftError::Message(
            "The static AppImage URL must send an ETag or Last-Modified header.".into(),
        ));
    };
    let condition = etag
        .filter(|tag| tag.starts_with('"'))
        .map(|tag| format!("If-Match: {tag}"))
        .or_else(|| modified.map(|date| format!("If-Unmodified-Since: {date}")));
    Ok(DirectDownload {
        notes: String::new(),
        url: source.into(),
        version,
        size,
        checksum: None,
        checksum_url: None,
        condition,
    })
}

fn select_release(release: Value, kind: &str, pattern: &str) -> Result<DirectDownload> {
    let tag = release["tag_name"]
        .as_str()
        .filter(|tag| !tag.is_empty())
        .ok_or_else(invalid_response)?;
    let assets = if kind == "gitlab" {
        &release["assets"]["links"]
    } else {
        &release["assets"]
    };
    let assets = assets.as_array().ok_or_else(invalid_response)?;
    let mut expression = String::from("^");
    for token in pattern.split_inclusive(['*', '?']) {
        if let Some(prefix) = token.strip_suffix('*') {
            expression.push_str(&regex::escape(prefix));
            expression.push_str(".*");
        } else if let Some(prefix) = token.strip_suffix('?') {
            expression.push_str(&regex::escape(prefix));
            expression.push('.');
        } else {
            expression.push_str(&regex::escape(token));
        }
    }
    expression.push('$');
    let pattern = regex::Regex::new(&expression).map_err(|_| invalid_response())?;
    let asset_url = |asset: &Value| {
        ["browser_download_url", "direct_asset_url", "url"]
            .iter()
            .find_map(|key| {
                asset[*key].as_str().filter(|url| {
                    url.starts_with("https://")
                        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
                })
            })
            .map(str::to_owned)
    };
    let mut matching = assets.iter().filter(|asset| {
        asset["name"]
            .as_str()
            .is_some_and(|name| pattern.is_match(name))
    });
    let asset = matching.next().ok_or_else(|| {
        PackliftError::Message("No AppImage matched the release file pattern.".into())
    })?;
    if matching.next().is_some() {
        return Err(PackliftError::Message(
            "The release file pattern matched several AppImages. Use a more specific pattern."
                .into(),
        ));
    }
    let url = asset_url(asset).ok_or_else(invalid_response)?;
    let checksum = asset["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .map(str::to_owned);
    let name = asset["name"].as_str().ok_or_else(invalid_response)?;
    let checksum_url = assets
        .iter()
        .find(|asset| asset["name"].as_str() == Some(&format!("{name}.sha256")))
        .and_then(asset_url);
    Ok(DirectDownload {
        version: tag.into(),
        notes: release["body"]
            .as_str()
            .or_else(|| release["description"].as_str())
            .unwrap_or_default()
            .trim()
            .chars()
            .take(16384)
            .collect(),
        size: asset["size"].as_u64(),
        url,
        checksum,
        checksum_url,
        condition: None,
    })
}

fn download_args(limit: u64, protocol: &str) -> Vec<String> {
    let mut args = curl_args(limit, 1800, protocol);
    args.extend(
        [
            "--retry",
            "3",
            "--retry-connrefused",
            "--retry-max-time",
            "120",
            "--speed-limit",
            "1",
            "--speed-time",
            "45",
        ]
        .map(str::to_owned),
    );
    args
}

pub fn download_direct(runner: &Runner, release: &DirectDownload, target: &Path) -> Result<()> {
    let parent = target.parent().ok_or_else(invalid_response)?;
    let limit = fs2::available_space(parent)?.min(8 * 1024 * 1024 * 1024);
    if limit == 0 || release.size.is_some_and(|size| size > limit) {
        return Err(PackliftError::Message(
            "There is no free space for the AppImage download.".into(),
        ));
    }
    let protocol = if release.url.starts_with("ftp://") {
        "ftp"
    } else {
        "https"
    };
    let mut args = download_args(limit, protocol);
    if let Some(condition) = &release.condition {
        args.extend(["--header".into(), condition.clone()]);
    }
    args.extend([
        "--output".into(),
        target.to_string_lossy().into_owned(),
        "--".into(),
        release.url.clone(),
    ]);
    let report = |bytes| {
        let total = release
            .size
            .map_or_else(String::new, |size| format!("/{size} B"));
        runner.write(&format!("AppImage download: {bytes} B{total}"));
    };
    report(0);
    std::thread::scope(|scope| {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let report = &report;
        scope.spawn(move || {
            let mut last = 0;
            while matches!(
                stopped.recv_timeout(std::time::Duration::from_millis(350)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                if let Ok(info) = fs::metadata(target) {
                    if info.len() != last {
                        last = info.len();
                        report(last);
                    }
                }
            }
        });
        let result = runner.run(&args, local_curl(runner), true, true);
        drop(stop);
        result
    })?;
    let downloaded = fs::metadata(target)?.len();
    report(downloaded);
    if release.size.is_some_and(|size| downloaded != size) {
        return Err(PackliftError::Message(
            "The downloaded AppImage size differs from the published size.".into(),
        ));
    }
    runner.write("Verifying AppImage download");
    let checksum = match (&release.checksum, &release.checksum_url) {
        (Some(value), _) => Some(value.clone()),
        (None, Some(url)) => {
            let text = remote_text(runner, url, &[], 4096)?;
            Some(
                text.split_whitespace()
                    .next()
                    .ok_or_else(invalid_response)?
                    .to_owned(),
            )
        }
        (None, None) => None,
    };
    if let Some(expected) = checksum {
        if expected.len() != 64 || !expected.eq_ignore_ascii_case(&sha256(target)?) {
            return Err(PackliftError::Message(
                "The downloaded AppImage does not match the published SHA-256.".into(),
            ));
        }
    }
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(target, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_sources_validate_patterns_and_https() {
        assert!(direct_appimage_source(
            "https://example.org/files/app.AppImage"
        ));
        assert!(direct_appimage_source(
            "forgejo|https://forge.example.org/team/project|*-x86_64.AppImage"
        ));
        assert!(direct_appimage_source(
            "gitlab|https://gitlab.com/group/sub/project|*.AppImage"
        ));
        assert!(!direct_appimage_source(
            "github|https://evil.example.org/team/project|*.AppImage"
        ));
        assert!(!direct_appimage_source(
            "forgejo|https://forge.example.org/team/../project|*.AppImage"
        ));
        assert!(!direct_appimage_source(
            "http://example.org/files/app.AppImage"
        ));
        assert!(direct_appimage_source(
            "ftp://downloads.example.org/pub/app.AppImage"
        ));
        assert!(direct_appimage_source(
            "ftp://downloads.example.org:2121/pub/app.AppImage"
        ));
        for source in [
            "ftp://user@downloads.example.org/pub/app.AppImage",
            "ftp://downloads.example.org/pub/app.AppImage?download=1",
            "ftp://downloads.example.org/pub/not-an-app.tar.gz",
        ] {
            assert!(!direct_appimage_source(source));
        }
    }

    #[test]
    fn appimage_retries_are_bounded_and_keep_the_download_limit() {
        let args = download_args(12345, "https");
        for pair in [
            ["--retry", "3"],
            ["--retry-max-time", "120"],
            ["--speed-time", "45"],
            ["--max-filesize", "12345"],
            ["--proto-redir", "=https"],
        ] {
            assert!(args.windows(2).any(|args| args == pair));
        }
    }

    #[test]
    fn appimage_size_comes_only_from_the_final_response() {
        let headers = "HTTP/2 302\nContent-Length: 45\nHTTP/2 200\nETag: v2\n";
        assert_eq!(
            static_version("https://example.org/a.AppImage", headers)
                .unwrap()
                .size,
            None
        );
        assert_eq!(
            static_version(
                "https://example.org/a.AppImage",
                &format!("{headers}content-length: 2345678910")
            )
            .unwrap()
            .size,
            Some(2345678910)
        );
    }

    #[test]
    fn release_sources_read_gitlab_links_and_forgejo_downloads() {
        let url = "https://downloads.example.org/test.AppImage";
        let gitlab = serde_json::json!({
            "tag_name": "2.0", "description":"Fixed bugs",
            "assets": {"links": [{"name": "test.AppImage", "direct_asset_url": url}]}
        });
        let forgejo = serde_json::json!({
            "tag_name": "2.0", "body":"Fixed bugs",
            "assets": [{"name": "test.AppImage", "browser_download_url": url}]
        });
        for (kind, release) in [("gitlab", gitlab), ("forgejo", forgejo)] {
            let download = select_release(release, kind, "test.AppImage").unwrap();
            assert_eq!(download.version, "2.0");
            assert_eq!(download.notes, "Fixed bugs");
            assert_eq!(download.url, url);
        }
        let static_download = static_version(
            url,
            "HTTP/2 200\r\nLast-Modified: Sat, 28 Nov 2026 00:00:00 GMT\r\n",
        )
        .unwrap();
        assert_eq!(
            static_download.condition.as_deref(),
            Some("If-Unmodified-Since: Sat, 28 Nov 2026 00:00:00 GMT")
        );
        let ftp = ftp_static_version(
            "ftp://downloads.example.org/pub/app.AppImage",
            "Last-Modified: Sat, 28 Nov 2026 00:00:00 GMT\r\nContent-Length: 42\r\n",
        )
        .unwrap();
        assert_eq!(ftp.version, "ftp:Sat, 28 Nov 2026 00:00:00 GMT:42");
        assert!(ftp_static_version(
            "ftp://downloads.example.org/pub/app.AppImage",
            "Content-Length: 42\r\n"
        )
        .is_err());
    }

    #[test]
    fn static_validators_use_the_final_response_and_release_uses_the_checksum() {
        let url = "https://example.org/test.AppImage";
        let version = static_version(
            url,
            "HTTP/1.1 302 Redirect\r\nETag: old\r\n\r\nHTTP/2 200\r\nETag: \"new\"\r\n",
        )
        .unwrap();
        assert_eq!(version.version, "etag:\"new\"");
        assert_eq!(version.condition.as_deref(), Some("If-Match: \"new\""));
        assert!(static_version(url, "HTTP/2 200\r\n").is_err());

        let release = serde_json::json!({"tag_name": "v1.2", "assets": [
            {"name": "thing-arm64.AppImage", "browser_download_url": url},
            {"name": "thing-x86_64.AppImage", "browser_download_url": url, "digest": "sha256:example"},
            {"name": "thing-x86_64.AppImage.sha256", "browser_download_url": "https://example.org/test.sha256"}
        ]});
        assert!(select_release(release.clone(), "github", "*.AppImage").is_err());
        let asset = select_release(release, "github", "*-x86_64.AppImage").unwrap();
        assert_eq!(asset.version, "v1.2");
        assert_eq!(asset.checksum.as_deref(), Some("example"));
        assert_eq!(
            asset.checksum_url.as_deref(),
            Some("https://example.org/test.sha256")
        );
    }
}
