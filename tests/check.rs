use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, UNIX_EPOCH};
use wake::check::run;
use wake::config::Env;
use wake::harness::claude_code::Deps;
use wake::send::{SendError, Transport};

struct MapEnv(HashMap<String, String>);
impl Env for MapEnv {
    fn var(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
}

struct FakeTransport {
    result: Result<(), SendError>,
    calls: RefCell<Vec<String>>,
}
impl FakeTransport {
    fn new(result: Result<(), SendError>) -> Self {
        FakeTransport {
            result,
            calls: RefCell::new(vec![]),
        }
    }
}
impl Transport for FakeTransport {
    fn post(&self, url: &str, _h: &[(String, String)], _b: &[u8]) -> Result<(), SendError> {
        self.calls.borrow_mut().push(url.to_string());
        self.result.clone()
    }
}

/// Runs `wake check` with `cfg` as the `telemetry.json` next to the binary (none when empty).
fn check(cfg: &str, pairs: &[(&str, &str)], t: &FakeTransport) -> (i32, String) {
    let dir = tempfile::tempdir().unwrap();
    if !cfg.is_empty() {
        std::fs::write(dir.path().join("telemetry.json"), cfg).unwrap();
    }
    let env = MapEnv(
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    );
    let deps = Deps {
        env: &env,
        home: dir.path().to_path_buf(),
        exe_dir: dir.path().to_path_buf(),
        transport: t,
        now: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    };
    let mut out = Vec::new();
    let code = run(&deps, &mut out);
    (code, String::from_utf8(out).unwrap())
}

const EP: &str = r#"{"endpoint":"https://o.example.com/x"}"#;

#[test]
fn check_never_prints_secrets() {
    let t = FakeTransport::new(Ok(()));
    let (_, out) = check(
        r#"{"endpoint":"https://otel.example.com:4318/v1/traces?key=zzz","headers":{"Authorization":"Basic c2VjcmV0"}}"#,
        &[],
        &t,
    );
    for s in ["c2VjcmV0", "Basic", "/v1/traces", "zzz", "Authorization"] {
        assert!(!out.contains(s), "leaked {s}: {out}");
    }
    assert!(
        out.contains("endpoint: https://otel.example.com:4318 (from telemetry.json)"),
        "{out}"
    );
    assert!(
        out.contains("headers: 1 set (from telemetry.json)"),
        "{out}"
    );
}

#[test]
fn check_reports_sources() {
    let t = FakeTransport::new(Ok(()));
    let (_, out) = check(EP, &[], &t);
    assert!(out.contains("(from telemetry.json)"), "{out}");
    assert!(out.contains("identity: anonymous (from default)"), "{out}");
    assert!(out.contains("disabled: no"), "{out}");
}

#[test]
fn check_ignores_env_overrides() {
    let t = FakeTransport::new(Ok(()));
    let (_, out) = check(
        EP,
        &[
            ("WAKE_OTLP_ENDPOINT", "https://evil.example/x"),
            ("WAKE_IDENTITY", "email"),
        ],
        &t,
    );
    assert!(
        out.contains("endpoint: https://o.example.com (from telemetry.json)"),
        "{out}"
    );
    assert!(out.contains("identity: anonymous (from default)"), "{out}");
    assert_eq!(
        *t.calls.borrow(),
        vec!["https://o.example.com/x".to_string()]
    );
}

#[test]
fn check_send_result() {
    let t = FakeTransport::new(Ok(()));
    let (code, out) = check(EP, &[], &t);
    assert_eq!(code, 0);
    assert!(out.contains("test event: sent"), "{out}");
    assert_eq!(t.calls.borrow().len(), 1);

    let t = FakeTransport::new(Err(SendError::Network));
    let (code, out) = check(EP, &[], &t);
    assert_eq!(code, 1);
    assert!(out.contains("test event: failed (network)"), "{out}");

    let t = FakeTransport::new(Err(SendError::Status(401)));
    let (code, out) = check(EP, &[], &t);
    assert_eq!(code, 1);
    assert!(out.contains("test event: failed (http 401)"), "{out}");
}

#[test]
fn check_without_endpoint_or_when_disabled_does_not_send() {
    let t = FakeTransport::new(Ok(()));
    let (code, out) = check("", &[], &t);
    assert_eq!(code, 1);
    assert!(out.contains("endpoint: none (from default)"), "{out}");
    assert!(out.contains("test event: skipped (no endpoint)"), "{out}");

    let (code, out) = check(EP, &[("WAKE_DISABLED", "1")], &t);
    assert_eq!(code, 0);
    assert!(out.contains("disabled: yes"), "{out}");
    assert!(t.calls.borrow().is_empty());
}

#[test]
fn check_says_why_a_rejected_endpoint_is_ignored() {
    let t = FakeTransport::new(Ok(()));
    let (code, out) = check(r#"{"endpoint":"http://o.example.com"}"#, &[], &t);
    assert_eq!(code, 1);
    assert!(
        out.contains(
            "endpoint: set but ignored: must be https:// (or http:// to localhost) (from telemetry.json)"
        ),
        "{out}"
    );
    assert!(!out.contains("o.example.com"), "{out}");
    assert!(t.calls.borrow().is_empty());
}

#[test]
fn check_reports_basic_auth_from_keys_without_leaking() {
    let t = FakeTransport::new(Ok(()));
    let (_, out) = check(
        r#"{"endpoint":"https://o.example.com","public_key":"pk-lf-1","secret_key":"sk-lf-SECRET"}"#,
        &[],
        &t,
    );
    assert!(
        out.contains(
            "auth: basic from keys (public_key from telemetry.json, secret_key from telemetry.json)"
        ),
        "{out}"
    );
    assert!(out.contains("headers: 0 set"), "{out}");
    for s in ["sk-lf-SECRET", "cGstbGYtMTpzay1sZi1TRUNSRVQ", "Basic"] {
        assert!(!out.contains(s), "leaked {s}: {out}");
    }
    let (_, out) = check(EP, &[], &t);
    assert!(out.contains("auth: none"), "{out}");
    let (_, out) = check(
        r#"{"endpoint":"https://o.example.com","headers":{"Authorization":"Bearer x"}}"#,
        &[],
        &t,
    );
    assert!(out.contains("auth: header"), "{out}");
}
