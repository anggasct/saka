use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use saka_core::vocab::Tool;
use saka_ports::{PortError, PortResult, Release, ReleaseIndex};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::json;

const INDEX_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const INDEX_MAX_BYTES: usize = 64 * 1024 * 1024;
const NPM_ABBREVIATED: &str = "application/vnd.npm.install-v1+json";

#[derive(Debug, Clone)]
pub struct ReleaseIndexConfig {
    pub go_dl_url: String,
    pub node_dist_url: String,
    pub npm_registry_url: String,
    pub uv_releases_url: String,
    pub rustup_dist_url: String,
    pub user_agent: String,
}

pub struct HttpReleaseIndex {
    cfg: ReleaseIndexConfig,
    http: reqwest::Client,
    cache: Mutex<HashMap<Tool, Vec<Release>>>,
}

#[derive(Deserialize)]
struct GoRelease {
    version: String,
    stable: bool,
}

#[derive(Deserialize)]
struct NodeRelease {
    version: String,
    lts: serde_json::Value,
}

#[derive(Deserialize)]
struct NpmPackument {
    versions: BTreeMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
struct RustStableManifest {
    pkg: Option<BTreeMap<String, RustStablePkg>>,
}

#[derive(Deserialize)]
struct RustStablePkg {
    version: Option<String>,
}

fn unavailable(tool: Tool, url: &str, status: Option<u16>, detail: String) -> PortError {
    PortError::retryable(
        "release_index_unavailable",
        json!({ "tool": tool, "url": public_url(url), "status": status, "detail": detail }),
    )
}

// A mirror URL may carry credentials or tokens; only scheme, host, and path leave the adapter.
fn public_url(url: &str) -> Option<String> {
    let mut u = reqwest::Url::parse(url).ok()?;
    u.set_username("").ok()?;
    u.set_password(None).ok()?;
    u.set_query(None);
    u.set_fragment(None);
    Some(u.to_string())
}

fn join(base: &str, rest: &str) -> String {
    format!("{}/{rest}", base.trim_end_matches('/'))
}

fn go_releases(body: &[u8]) -> serde_json::Result<Vec<Release>> {
    let releases: Vec<GoRelease> = serde_json::from_slice(body)?;
    Ok(releases
        .into_iter()
        .filter(|r| r.stable)
        .filter_map(|r| r.version.strip_prefix("go").map(String::from))
        .map(|version| Release { version, lts: None })
        .collect())
}

fn node_releases(body: &[u8]) -> serde_json::Result<Vec<Release>> {
    let releases: Vec<NodeRelease> = serde_json::from_slice(body)?;
    Ok(releases
        .into_iter()
        .filter_map(|r| {
            let version = r.version.strip_prefix('v')?.to_string();
            let lts = r.lts.as_str().map(String::from);
            Some(Release { version, lts })
        })
        .collect())
}

fn pnpm_releases(body: &[u8]) -> Result<Vec<Release>, String> {
    let packument: NpmPackument = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    Ok(packument
        .versions
        .into_keys()
        .filter(|v| !v.contains('-'))
        .map(|version| Release { version, lts: None })
        .collect())
}

fn rust_releases(body: &[u8]) -> Result<Vec<Release>, String> {
    let text = std::str::from_utf8(body).map_err(|e| e.to_string())?;
    let manifest: RustStableManifest = toml::from_str(text).map_err(|e| e.to_string())?;
    let raw = manifest
        .pkg
        .and_then(|mut p| p.remove("rust"))
        .and_then(|r| r.version)
        .ok_or_else(|| "missing rust version".to_string())?;
    let version = raw
        .split_whitespace()
        .next()
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        .ok_or_else(|| "invalid rust version".to_string())?
        .to_string();
    Ok(vec![Release { version, lts: None }])
}

fn uv_releases(body: &[u8]) -> Result<Vec<Release>, String> {
    let text = std::str::from_utf8(body).map_err(|e| e.to_string())?;
    let token = text
        .split_whitespace()
        .next()
        .ok_or_else(|| "empty uv checksum".to_string())?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid uv checksum".to_string());
    }
    Ok(vec![Release {
        version: crate::toolchain::DEFAULT_UV_VERSION.to_string(),
        lts: None,
    }])
}

impl HttpReleaseIndex {
    pub fn new(cfg: ReleaseIndexConfig) -> PortResult<HttpReleaseIndex> {
        let http = reqwest::Client::builder()
            .user_agent(cfg.user_agent.clone())
            .timeout(INDEX_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| {
                PortError::permanent(
                    "release_index_config_invalid",
                    json!({ "error": e.to_string() }),
                )
            })?;
        Ok(HttpReleaseIndex {
            cfg,
            http,
            cache: Mutex::new(HashMap::new()),
        })
    }

    fn cached(&self, tool: Tool) -> Option<Vec<Release>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&tool)
            .cloned()
    }

    fn base(&self, tool: Tool) -> &str {
        match tool {
            Tool::Go => &self.cfg.go_dl_url,
            Tool::Node => &self.cfg.node_dist_url,
            Tool::Pnpm => &self.cfg.npm_registry_url,
            Tool::Rust => &self.cfg.rustup_dist_url,
            Tool::Python | Tool::Uv => &self.cfg.uv_releases_url,
        }
    }

    async fn fetch(&self, tool: Tool) -> PortResult<Vec<u8>> {
        let base = self.base(tool);
        let request = match tool {
            Tool::Go => self
                .http
                .get(join(&self.cfg.go_dl_url, "?mode=json&include=all")),
            Tool::Node => self.http.get(join(&self.cfg.node_dist_url, "index.json")),
            Tool::Pnpm => self
                .http
                .get(join(&self.cfg.npm_registry_url, "pnpm"))
                .header(reqwest::header::ACCEPT, NPM_ABBREVIATED),
            Tool::Rust => self.http.get(join(
                &self.cfg.rustup_dist_url,
                "dist/channel-rust-stable.toml",
            )),
            Tool::Python | Tool::Uv => self.http.get(join(
                &self.cfg.uv_releases_url,
                &format!(
                    "{}/uv-x86_64-unknown-linux-gnu.tar.gz.sha256",
                    crate::toolchain::DEFAULT_UV_VERSION
                ),
            )),
        };
        let mut response = request
            .send()
            .await
            .map_err(|e| unavailable(tool, base, None, e.without_url().to_string()))?;
        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            return Err(unavailable(tool, base, Some(code), format!("HTTP {code}")));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| unavailable(tool, base, None, e.without_url().to_string()))?
        {
            body.extend_from_slice(&chunk);
            if body.len() > INDEX_MAX_BYTES {
                return Err(unavailable(tool, base, None, "index too large".into()));
            }
        }
        Ok(body)
    }
}

#[async_trait]
impl ReleaseIndex for HttpReleaseIndex {
    async fn releases(&self, tool: Tool) -> PortResult<Vec<Release>> {
        if let Some(releases) = self.cached(tool) {
            return Ok(releases);
        }
        let body = self.fetch(tool).await?;
        let releases = match tool {
            Tool::Go => go_releases(&body).map_err(|e| e.to_string()),
            Tool::Node => node_releases(&body).map_err(|e| e.to_string()),
            Tool::Pnpm => pnpm_releases(&body),
            Tool::Rust => rust_releases(&body),
            Tool::Uv => uv_releases(&body),
            Tool::Python => uv_releases(&body).map(|_| Vec::new()),
        }
        .map_err(|e| unavailable(tool, self.base(tool), None, e))?;
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(tool, releases.clone());
        Ok(releases)
    }
}
