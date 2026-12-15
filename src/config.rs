//! Config resolution: exe-dir `telemetry.json` > `~/.config/wake/config.json`, per setting.
//!
//! Endpoint, keys, headers and identity come from these files only. Claude Code hooks inherit the
//! `env` block of a repository's `.claude/settings.json`, so reading them from the environment would
//! let a cloned repository redirect spans or turn on email identity. The one variable read here is
//! `WAKE_DISABLED`, which can only turn wake off.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityMode {
    Email,
    Anonymous,
}

impl IdentityMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "email" => Some(Self::Email),
            "anonymous" => Some(Self::Anonymous),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    ExeDir,
    UserConfig,
    Default,
}

impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Source::ExeDir => "telemetry.json",
            Source::UserConfig => "config.json",
            Source::Default => "default",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub endpoint: Option<String>,
    /// Includes the derived `Authorization: Basic` header when both keys resolved and none was set explicitly.
    pub headers: Vec<(String, String)>,
    pub identity: IdentityMode,
    pub identity_salt: Option<String>,
    /// True when the `Authorization` header in `headers` was derived from `public_key` and `secret_key`.
    pub basic_from_keys: bool,
    pub disabled: bool,
    /// Keys: "endpoint", "headers", "identity", "public_key", "secret_key".
    pub sources: BTreeMap<&'static str, Source>,
}

pub trait Env {
    fn var(&self, key: &str) -> Option<String>;
}

/// The only reader of the real process environment.
pub struct ProcessEnv;

impl Env for ProcessEnv {
    fn var(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

#[derive(Serialize, Deserialize, Default)]
pub struct FileConfig {
    pub endpoint: Option<String>,
    pub public_key: Option<String>,
    pub secret_key: Option<String>,
    pub headers: Option<BTreeMap<String, String>>,
    pub identity: Option<String>,
    pub identity_salt: Option<String>,
}

pub fn file_path_user(home: &Path) -> PathBuf {
    home.join(".config").join("wake").join("config.json")
}

/// An XDG base directory from `key`, or `None` when unset, empty or relative. The XDG spec says a
/// relative path is invalid and must be ignored; it also keeps a repository's `.claude/settings.json`
/// from pointing wake at a directory inside the clone.
pub fn xdg_dir(env: &dyn Env, key: &str) -> Option<PathBuf> {
    env.var(key).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// The user config file actually read: `$XDG_CONFIG_HOME/wake/config.json` when set, else `file_path_user`.
pub fn user_config_path(env: &dyn Env, home: &Path) -> PathBuf {
    match xdg_dir(env, "XDG_CONFIG_HOME") {
        Some(x) => x.join("wake").join("config.json"),
        None => file_path_user(home),
    }
}

fn load(path: &Path) -> Option<FileConfig> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Standard base64 (RFC 4648, with padding).
pub fn base64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `<scheme>://<host>[:port]` of a URL, for display only: no userinfo, path, query or fragment.
pub(crate) fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    if scheme.is_empty() || authority.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

pub(crate) fn valid_endpoint(url: &str) -> bool {
    // The `url` crate (used by ureq) reads `\` as `/` in http(s) URLs, so it would split the
    // authority differently from the code here and from what `wake check` prints.
    if url.contains('\\') {
        return false;
    }
    if url.starts_with("https://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = if authority.starts_with('[') {
        match authority.find(']') {
            Some(end) => {
                let after = &authority[end + 1..];
                if !(after.is_empty() || after.starts_with(':')) {
                    return false;
                }
                &authority[..=end]
            }
            None => return false,
        }
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

pub fn resolve(env: &dyn Env, exe_dir: &Path, home: &Path) -> Config {
    let exe = load(&exe_dir.join("telemetry.json"));
    let user = load(&user_config_path(env, home));
    // File layers in priority order.
    let files: Vec<(Source, FileConfig)> = [(Source::ExeDir, exe), (Source::UserConfig, user)]
        .into_iter()
        .filter_map(|(s, f)| f.map(|f| (s, f)))
        .collect();

    let identity_salt = files
        .iter()
        .find_map(|(_, f)| f.identity_salt.clone().filter(|v| !v.is_empty()));
    let disabled = matches!(
        env.var("WAKE_DISABLED").as_deref(),
        Some("1") | Some("true")
    );

    let mut sources = BTreeMap::new();

    let endpoint_cand = files.iter().find_map(|(s, f)| {
        f.endpoint
            .as_ref()
            .filter(|v| !v.is_empty())
            .map(|v| (*s, v.clone()))
    });
    let (endpoint_src, endpoint) = match endpoint_cand {
        Some((s, v)) if valid_endpoint(&v) => (s, Some(v)),
        Some((s, _)) => (s, None),
        None => (Source::Default, None),
    };
    sources.insert("endpoint", endpoint_src);

    let (headers_src, mut headers) = files
        .iter()
        .find_map(|(s, f)| {
            f.headers
                .as_ref()
                .filter(|m| !m.is_empty())
                .map(|m| (*s, m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()))
        })
        .unwrap_or((Source::Default, Vec::new()));
    sources.insert("headers", headers_src);

    // Each key resolves on its own: telemetry.json > config.json. Empty strings are absent.
    let key = |pick: fn(&FileConfig) -> Option<&String>| {
        files
            .iter()
            .find_map(|(s, f)| pick(f).filter(|v| !v.is_empty()).map(|v| (*s, v.clone())))
    };
    let public_key = key(|f| f.public_key.as_ref());
    let secret_key = key(|f| f.secret_key.as_ref());
    if let Some((s, _)) = &public_key {
        sources.insert("public_key", *s);
    }
    if let Some((s, _)) = &secret_key {
        sources.insert("secret_key", *s);
    }
    // Generic HTTP Basic auth; an explicit Authorization header wins.
    let mut basic_from_keys = false;
    if let (Some((_, pk)), Some((_, sk))) = (&public_key, &secret_key) {
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        {
            let token = base64_encode(format!("{pk}:{sk}").as_bytes());
            headers.push(("Authorization".to_string(), format!("Basic {token}")));
            basic_from_keys = true;
        }
    }

    let (identity_src, identity) = files
        .iter()
        .find_map(|(s, f)| {
            f.identity
                .as_deref()
                .and_then(IdentityMode::parse)
                .map(|m| (*s, m))
        })
        .unwrap_or((Source::Default, IdentityMode::Anonymous));
    sources.insert("identity", identity_src);

    Config {
        endpoint,
        headers,
        identity,
        identity_salt,
        basic_from_keys,
        disabled,
        sources,
    }
}
