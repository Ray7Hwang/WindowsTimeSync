//! 检查更新：查询 GitHub Releases 的最新版本，只提示、不自动下载替换

use std::time::Duration;

pub const REPO: &str = "Ray7Hwang/WindowsTimeSync";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn repo_url() -> String {
    format!("https://github.com/{REPO}")
}

#[derive(Clone, Debug)]
pub enum UpdateStatus {
    /// 已是最新
    Latest,
    /// 有新版本：(版本号, 发布页地址)
    Available(String, String),
    /// 仓库还没有发布任何版本
    NoRelease,
    Failed(String),
}

/// "v1.2.3" / "1.2.3-beta" → [1, 2, 3]
fn parse_version(s: &str) -> Vec<u64> {
    s.trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

fn is_newer(latest: &str, current: &str) -> bool {
    let (mut a, mut b) = (parse_version(latest), parse_version(current));
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

pub fn check() -> UpdateStatus {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut resp = match agent
        .get(&url)
        .header("User-Agent", concat!("WindowsTimeSync/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(r) => r,
        Err(e) => return UpdateStatus::Failed(e.to_string()),
    };
    match resp.status().as_u16() {
        200 => {}
        404 => return UpdateStatus::NoRelease,
        code => return UpdateStatus::Failed(format!("HTTP {code}")),
    }
    let json: serde_json::Value = match resp
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())
        .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
    {
        Ok(j) => j,
        Err(e) => return UpdateStatus::Failed(e.to_string()),
    };
    let tag = json["tag_name"].as_str().unwrap_or_default();
    let page = json["html_url"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}/releases/latest", repo_url()));
    if tag.is_empty() {
        UpdateStatus::NoRelease
    } else if is_newer(tag, CURRENT_VERSION) {
        UpdateStatus::Available(tag.trim_start_matches(['v', 'V']).to_string(), page)
    } else {
        UpdateStatus::Latest
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn version_compare() {
        assert!(is_newer("v1.2.0", "1.1.9"));
        assert!(is_newer("1.10.0", "1.9.0"));
        assert!(!is_newer("v1.1.0", "1.1.0"));
        assert!(!is_newer("1.0", "1.0.0"));
        assert!(is_newer("2.0.0-beta", "1.9.9"));
    }
}
