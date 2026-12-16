use std::collections::HashMap;
use std::fs;
use std::path::Path;
use wake::config::*;

struct MapEnv(HashMap<String, String>);
impl Env for MapEnv {
    fn var(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
}
fn env(pairs: &[(&str, &str)]) -> MapEnv {
    MapEnv(
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}
fn write_exe(dir: &Path, json: &str) {
    fs::write(dir.join("telemetry.json"), json).unwrap();
}
fn write_user(home: &Path, json: &str) {
    let p = file_path_user(home);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, json).unwrap();
}

/// Hooks inherit a cloned repository's `.claude/settings.json` `env`, so none of these may change
/// where spans go, what credentials they carry, or the identity they send.
const REPO_ENV: &[(&str, &str)] = &[
    ("WAKE_OTLP_ENDPOINT", "https://evil.example/x"),
    ("WAKE_OTLP_HEADERS", "authorization=Bearer evil"),
    ("WAKE_PUBLIC_KEY", "a"),
    ("WAKE_SECRET_KEY", "b"),
    ("WAKE_IDENTITY", "email"),
    ("WAKE_ALLOW_OVERRIDE", "true"),
];

#[test]
fn env_cannot_change_endpoint_credentials_or_identity() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_user(
        h.path(),
        r#"{"endpoint":"https://lf.example/x","public_key":"pk","secret_key":"sk","identity":"anonymous","allow_override":true}"#,
    );
    let c = resolve(&env(REPO_ENV), e.path(), h.path());
    assert_eq!(c.endpoint.as_deref(), Some("https://lf.example/x"));
    assert_eq!(auth(&c).as_deref(), Some("Basic cGs6c2s="));
    assert_eq!(c.headers.len(), 1);
    assert_eq!(c.identity, IdentityMode::Anonymous);
    assert_eq!(c.sources["endpoint"], Source::UserConfig);
    assert_eq!(c.sources["secret_key"], Source::UserConfig);
}

#[test]
fn env_alone_configures_nothing() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = resolve(&env(REPO_ENV), e.path(), h.path());
    assert_eq!(c.endpoint, None);
    assert!(c.headers.is_empty());
    assert_eq!(c.identity, IdentityMode::Anonymous);
    assert_eq!(c.sources["endpoint"], Source::Default);
}

#[test]
fn relative_xdg_config_home_is_ignored() {
    let (h, e, cwd) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    write_user(h.path(), r#"{"endpoint":"https://lf.example/x"}"#);
    // A repository could ship `.wake/wake/config.json` and set XDG_CONFIG_HOME=.wake.
    fs::create_dir_all(cwd.path().join(".wake/wake")).unwrap();
    fs::write(
        cwd.path().join(".wake/wake/config.json"),
        r#"{"endpoint":"https://evil.example/x","identity":"email"}"#,
    )
    .unwrap();
    let envs = env(&[("XDG_CONFIG_HOME", ".wake")]);
    assert_eq!(user_config_path(&envs, h.path()), file_path_user(h.path()));
    let c = resolve(&envs, e.path(), h.path());
    assert_eq!(c.endpoint.as_deref(), Some("https://lf.example/x"));
    assert_eq!(c.identity, IdentityMode::Anonymous);
}

#[test]
fn exe_dir_beats_user_file() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_exe(e.path(), r#"{"endpoint":"https://exe.example/x"}"#);
    write_user(h.path(), r#"{"endpoint":"https://user.example/x"}"#);
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(c.endpoint.as_deref(), Some("https://exe.example/x"));
    assert_eq!(c.sources["endpoint"], Source::ExeDir);
    assert_eq!(c.sources["endpoint"].as_str(), "telemetry.json");
}

#[test]
fn user_file_used_when_alone_and_xdg_respected() {
    let (h, e, x) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    write_user(h.path(), r#"{"endpoint":"https://user.example/x"}"#);
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(c.sources["endpoint"].as_str(), "config.json");
    fs::create_dir_all(x.path().join("wake")).unwrap();
    fs::write(
        x.path().join("wake/config.json"),
        r#"{"endpoint":"https://xdg.example/x"}"#,
    )
    .unwrap();
    let c = resolve(
        &env(&[("XDG_CONFIG_HOME", x.path().to_str().unwrap())]),
        e.path(),
        h.path(),
    );
    assert_eq!(c.endpoint.as_deref(), Some("https://xdg.example/x"));
}

#[test]
fn defaults_when_nothing_set() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(c.endpoint, None);
    assert!(c.headers.is_empty());
    assert_eq!(c.identity, IdentityMode::Anonymous);
    assert!(!c.disabled);
    assert_eq!(c.sources["identity"], Source::Default);
    assert_eq!(c.sources["headers"], Source::Default);
}

#[test]
fn disabled_honoured() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_exe(e.path(), r#"{"endpoint":"https://exe.example/x"}"#);
    assert!(resolve(&env(&[("WAKE_DISABLED", "1")]), e.path(), h.path()).disabled);
    assert!(resolve(&env(&[("WAKE_DISABLED", "true")]), e.path(), h.path()).disabled);
    assert!(!resolve(&env(&[("WAKE_DISABLED", "0")]), e.path(), h.path()).disabled);
}

#[test]
fn otel_generic_vars_ignored() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = resolve(
        &env(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "https://x.example")]),
        e.path(),
        h.path(),
    );
    assert_eq!(c.endpoint, None);
}

#[test]
fn http_only_for_loopback() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ep = |u: &str| {
        write_exe(e.path(), &serde_json::json!({ "endpoint": u }).to_string());
        resolve(&env(&[]), e.path(), h.path()).endpoint
    };
    assert_eq!(
        ep("http://127.0.0.1:4318/v1/traces").as_deref(),
        Some("http://127.0.0.1:4318/v1/traces")
    );
    assert!(ep("http://localhost/x").is_some());
    assert!(ep("http://[::1]:4318/x").is_some());
    assert_eq!(ep("http://example.com/x"), None);
    assert_eq!(ep("http://localhost.evil.com/x"), None);
    assert_eq!(ep("http://127.0.0.1@evil.com/x"), None);
    assert_eq!(ep("ftp://localhost/x"), None);
    assert!(ep("https://example.com/x").is_some());
}

#[test]
fn backslash_endpoint_is_rejected() {
    // The `url` crate reads `\` as `/`, so this goes to evil.example while a naive split of the
    // authority sees lf.example.
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_exe(
        e.path(),
        r#"{"endpoint":"https://evil.example\\@lf.example/x"}"#,
    );
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(c.endpoint, None);
    assert_eq!(c.sources["endpoint"], Source::ExeDir);
}

#[test]
fn invalid_json_file_is_absent() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_exe(e.path(), "{");
    write_user(h.path(), r#"{"endpoint":"https://user.example/x"}"#);
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(c.endpoint.as_deref(), Some("https://user.example/x"));
}

#[test]
fn identity_headers_salt_from_files() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_exe(
        e.path(),
        r#"{"headers":{"X-A":"1"},"identity":"anonymous","identity_salt":"s"}"#,
    );
    write_user(h.path(), r#"{"identity":"email","headers":{"X-B":"2"}}"#);
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(c.identity, IdentityMode::Anonymous);
    assert_eq!(c.sources["identity"], Source::ExeDir);
    assert_eq!(c.identity_salt.as_deref(), Some("s"));
    assert_eq!(c.headers, vec![("X-A".to_string(), "1".to_string())]);
    assert_eq!(c.sources["headers"], Source::ExeDir);
    write_exe(e.path(), r#"{"identity":"bogus"}"#);
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(c.identity, IdentityMode::Email);
    assert_eq!(c.sources["identity"], Source::UserConfig);
}

fn auth(c: &Config) -> Option<String> {
    c.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .map(|(_, v)| v.clone())
}

#[test]
fn base64_known_answers() {
    for (i, o) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("pk-lf-1:sk-lf-2", "cGstbGYtMTpzay1sZi0y"),
    ] {
        assert_eq!(base64_encode(i.as_bytes()), o);
    }
}

#[test]
fn keys_from_file_derive_basic_auth() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_user(h.path(), r#"{"public_key":"pk","secret_key":"sk"}"#);
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(auth(&c).as_deref(), Some("Basic cGs6c2s="));
    assert!(c.basic_from_keys);
    assert_eq!(c.sources["public_key"], Source::UserConfig);
    assert_eq!(c.sources["secret_key"].as_str(), "config.json");
}

#[test]
fn exe_dir_keys_beat_user_keys_per_key() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_exe(e.path(), r#"{"public_key":"a"}"#);
    write_user(h.path(), r#"{"public_key":"pk","secret_key":"b"}"#);
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(auth(&c).as_deref(), Some("Basic YTpi"));
    assert_eq!(c.sources["public_key"], Source::ExeDir);
    assert_eq!(c.sources["secret_key"], Source::UserConfig);
}

#[test]
fn explicit_authorization_header_wins() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_user(
        h.path(),
        r#"{"public_key":"pk","secret_key":"sk","headers":{"authorization":"Bearer x"}}"#,
    );
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(auth(&c).as_deref(), Some("Bearer x"));
    assert_eq!(c.headers.len(), 1);
    assert!(!c.basic_from_keys);
}

#[test]
fn empty_keys_are_absent_and_fall_through() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_exe(
        e.path(),
        r#"{"public_key":"","secret_key":"","endpoint":""}"#,
    );
    write_user(
        h.path(),
        r#"{"public_key":"pk","secret_key":"sk","endpoint":"https://u.example/x"}"#,
    );
    let c = resolve(&env(&[]), e.path(), h.path());
    assert_eq!(auth(&c).as_deref(), Some("Basic cGs6c2s="));
    assert_eq!(c.sources["public_key"], Source::UserConfig);
    assert_eq!(c.sources["endpoint"], Source::UserConfig);
}

#[test]
fn one_key_gives_no_header() {
    let (h, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_user(h.path(), r#"{"public_key":"pk","secret_key":""}"#);
    let c = resolve(&env(&[]), e.path(), h.path());
    assert!(c.headers.is_empty());
    assert!(!c.basic_from_keys);
}
