//! `wake install` / `wake uninstall` for the open-source path: the user config and the Claude Code hook groups in
//! `~/.claude/settings.json`.
//!
//! `settings.json` is round-tripped in Claude Code's own format (`JSON.stringify(obj, null, 2)`): key order is kept
//! (`serde_json`'s `preserve_order`), indentation is two spaces, and a trailing newline is kept only if it was there.

use crate::config::{self, Env};
use serde_json::{Map, Value};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const HARNESS: &str = "claude-code";

/// The hook events wake installs: (settings key, `wake emit` argument).
const EVENTS: [(&str, &str); 3] = [
    ("SessionStart", "session-start"),
    ("Stop", "stop"),
    ("SessionEnd", "session-end"),
];

#[derive(Clone)]
pub struct InstallArgs {
    pub endpoint: Option<String>,
    pub public_key: Option<String>,
    pub secret_key: Option<String>,
    pub headers: Vec<(String, String)>,
    pub identity: Option<String>,
    pub harness: String,
}

/// Asks the user for a missing value. `None` means no answer (not a terminal, or end of input).
pub trait Prompter {
    fn ask(&mut self, q: &str, secret: bool) -> Option<String>;
}

#[derive(Debug)]
pub enum InstallError {
    /// Not valid JSON (comments, trailing commas, not UTF-8) or unreadable.
    SettingsUnreadable,
    /// Valid JSON, but the top level, `hooks`, or one of wake's event entries has the wrong type.
    SettingsNotObject,
    SettingsIsSymlink,
    UnsupportedHarness,
    /// The binary's path has a character a shell still expands inside double quotes (`"` `$` `` ` `` `\`).
    UnsafeExePath,
    Io(io::Error),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SettingsUnreadable => {
                f.write_str("~/.claude/settings.json is not plain JSON (comments or trailing commas?); nothing changed")
            }
            Self::SettingsNotObject => f.write_str(
                "~/.claude/settings.json does not have the expected shape (an object, with `hooks` an object of arrays); nothing changed",
            ),
            Self::SettingsIsSymlink => {
                f.write_str("~/.claude/settings.json is a symlink; edit its target by hand; nothing changed")
            }
            Self::UnsupportedHarness => f.write_str("unsupported harness (only claude-code)"),
            Self::UnsafeExePath => f.write_str(
                "the wake binary's path contains \", $, ` or \\, which the hook command cannot quote safely; move the binary to a plain path and re-run; nothing changed",
            ),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for InstallError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Reads answers from the terminal. Asks only when stdin is a TTY; secrets are read with echo off.
pub struct TerminalPrompter;

impl Prompter for TerminalPrompter {
    fn ask(&mut self, q: &str, secret: bool) -> Option<String> {
        use std::io::IsTerminal;
        if !io::stdin().is_terminal() {
            return None;
        }
        let mut err = io::stderr();
        let _ = write!(err, "{q}: ");
        let _ = err.flush();
        let echo_off = secret.then(EchoOff::new).flatten();
        let mut line = String::new();
        let read = io::stdin().read_line(&mut line);
        if secret {
            drop(echo_off);
            let _ = writeln!(err);
        }
        match read {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim().to_string()),
        }
    }
}

/// The terminal state before echo was turned off, for the signal handler to put back.
static SAVED_TERMIOS: std::sync::OnceLock<libc::termios> = std::sync::OnceLock::new();

extern "C" fn restore_termios_and_exit(sig: libc::c_int) {
    // Only async-signal-safe calls here: tcsetattr and _exit.
    if let Some(t) = SAVED_TERMIOS.get() {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, t) };
    }
    unsafe { libc::_exit(128 + sig) };
}

/// Echo off on stdin until dropped. Ctrl-C or SIGTERM also restores it: their default action ends the
/// process without running destructors, which would leave the user's terminal with echo off.
struct EchoOff {
    saved: libc::termios,
    prev_int: libc::sighandler_t,
    prev_term: libc::sighandler_t,
}

impl EchoOff {
    fn new() -> Option<Self> {
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut saved) } != 0 {
            return None;
        }
        SAVED_TERMIOS.get_or_init(|| saved);
        let handler = restore_termios_and_exit as extern "C" fn(libc::c_int) as libc::sighandler_t;
        let prev_int = unsafe { libc::signal(libc::SIGINT, handler) };
        let prev_term = unsafe { libc::signal(libc::SIGTERM, handler) };
        let mut quiet = saved;
        quiet.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet) };
        Some(Self {
            saved,
            prev_int,
            prev_term,
        })
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.saved);
            libc::signal(libc::SIGINT, self.prev_int);
            libc::signal(libc::SIGTERM, self.prev_term);
        }
    }
}

fn settings_path(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
}

fn hook_command(exe: &Path, event: &str) -> String {
    format!("\"{}\" emit {event}", exe.display())
}

/// The program token of a hook command: inside one pair of double quotes, else up to the first space.
fn program_of(command: &str) -> &str {
    match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(""),
        None => command.split(' ').next().unwrap_or(""),
    }
}

/// Whether `group` is one wake installed for `event`: exactly one hook, whose command is this exe's, or an older
/// `…/wake emit <event>`. Never an APM-installed command (under `/.claude/hooks/` or `${PLUGIN_ROOT}`).
fn is_wake_group(group: &Value, exe: &Path, event: &str) -> bool {
    let Some([hook]) = group
        .get("hooks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return false;
    };
    let Some(command) = hook.get("command").and_then(Value::as_str) else {
        return false;
    };
    let program = program_of(command);
    if program.contains("/.claude/hooks/") || program.contains("${PLUGIN_ROOT}") {
        return false;
    }
    if command == hook_command(exe, event) {
        return true;
    }
    command.ends_with(&format!(" emit {event}"))
        && Path::new(program).file_name().is_some_and(|n| n == "wake")
}

fn wake_group(exe: &Path, event: &str) -> Value {
    serde_json::json!({
        "hooks": [{ "type": "command", "async": true, "command": hook_command(exe, event) }]
    })
}

/// A parsed settings file and what is needed to write it back in the same format.
struct Settings {
    path: PathBuf,
    root: Map<String, Value>,
    exists: bool,
    trailing_newline: bool,
    /// The original file held only ASCII, so non-ASCII characters were written as `\uXXXX` escapes.
    ascii_escaped: bool,
}

/// Loads and validates `settings.json` without changing anything. A missing file is an empty object.
fn load_settings(home: &Path) -> Result<Settings, InstallError> {
    let path = settings_path(home);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_symlink() => return Err(InstallError::SettingsIsSymlink),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Settings {
                path,
                root: Map::new(),
                exists: false,
                trailing_newline: true,
                ascii_escaped: false,
            })
        }
        Err(e) => return Err(e.into()),
    }
    let bytes = fs::read(&path).map_err(|_| InstallError::SettingsUnreadable)?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| InstallError::SettingsUnreadable)?;
    let Value::Object(root) = value else {
        return Err(InstallError::SettingsNotObject);
    };
    // wake only edits `hooks.<event>` arrays; anything else there is a shape it will not guess at.
    if let Some(hooks) = root.get("hooks") {
        let hooks = hooks.as_object().ok_or(InstallError::SettingsNotObject)?;
        for (key, _) in EVENTS {
            if hooks.get(key).is_some_and(|v| !v.is_array()) {
                return Err(InstallError::SettingsNotObject);
            }
        }
    }
    Ok(Settings {
        path,
        root,
        exists: true,
        trailing_newline: bytes.ends_with(b"\n"),
        ascii_escaped: bytes.is_ascii(),
    })
}

/// Removes wake's groups from each event array. Returns how many were removed. With `drop_emptied`, an event
/// key that the removal emptied is dropped, and then `hooks` too if it is left empty.
fn remove_wake_groups(root: &mut Map<String, Value>, exe: &Path, drop_emptied: bool) -> usize {
    let Some(Value::Object(hooks)) = root.get_mut("hooks") else {
        return 0;
    };
    let mut removed = 0;
    for (key, event) in EVENTS {
        let Some(Value::Array(groups)) = hooks.get_mut(key) else {
            continue;
        };
        let before = groups.len();
        groups.retain(|g| !is_wake_group(g, exe, event));
        let n = before - groups.len();
        removed += n;
        if drop_emptied && n > 0 && groups.is_empty() {
            hooks.shift_remove(key);
        }
    }
    if drop_emptied && removed > 0 && hooks.is_empty() {
        root.shift_remove("hooks");
    }
    removed
}

/// Pretty formatter that escapes every non-ASCII character as lowercase `\uXXXX` (UTF-16 surrogate pairs).
struct AsciiFormatter(serde_json::ser::PrettyFormatter<'static>);

impl serde_json::ser::Formatter for AsciiFormatter {
    fn begin_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_array(w)
    }
    fn end_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_array(w)
    }
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_array_value(w, first)
    }
    fn end_array_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_array_value(w)
    }
    fn begin_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_object(w)
    }
    fn end_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_object(w)
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_object_key(w, first)
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_object_value(w)
    }
    fn end_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_object_value(w)
    }
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut start = 0;
        for (i, c) in fragment.char_indices() {
            if c.is_ascii() {
                continue;
            }
            w.write_all(&fragment.as_bytes()[start..i])?;
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                write!(w, "\\u{unit:04x}")?;
            }
            start = i + c.len_utf8();
        }
        w.write_all(&fragment.as_bytes()[start..])
    }
}

/// Serialises in Claude Code's format: 2-space indent; non-ASCII raw unless `ascii` asks for escapes.
fn to_pretty(value: &Value, trailing_newline: bool, ascii: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b"  ");
    if ascii {
        let mut ser = serde_json::Serializer::with_formatter(&mut out, AsciiFormatter(fmt));
        serde::Serialize::serialize(value, &mut ser).expect("a Value always serialises");
    } else {
        let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
        serde::Serialize::serialize(value, &mut ser).expect("a Value always serialises");
    }
    if trailing_newline {
        out.push(b'\n');
    }
    out
}

/// Writes `bytes` to a temp file beside `path` with `mode`, then renames it over `path`.
fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.wake-tmp-{}", std::process::id()));
    let result = (|| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        // `mode` above is filtered by the umask; set it exactly.
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_settings(s: &Settings) -> io::Result<()> {
    if let Some(dir) = s.path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mode = match fs::metadata(&s.path) {
        Ok(m) => m.permissions().mode() & 0o7777,
        Err(_) => 0o644,
    };
    let bytes = to_pretty(
        &Value::Object(s.root.clone()),
        s.trailing_newline,
        s.ascii_escaped,
    );
    write_atomic(&s.path, &bytes, mode)
}

/// Loads the existing user config as a JSON object, so keys wake does not set are kept. Missing → empty.
fn load_config(path: &Path) -> Result<Map<String, Value>, InstallError> {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(InstallError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is not a JSON object; fix or remove it; nothing changed",
                    path.display()
                ),
            ))),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(e.into()),
    }
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The full config, in this order. Existing non-empty values are kept; unknown keys follow.
fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

fn str_of<'a>(cfg: &'a Map<String, Value>, key: &str) -> &'a str {
    cfg.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Fills the config from the args, prompting for the endpoint and keys that are neither given nor configured,
/// then lays it out as the full template.
fn apply_args(
    cfg: Map<String, Value>,
    args: &InstallArgs,
    prompt: &mut dyn Prompter,
) -> Map<String, Value> {
    let mut old = cfg;
    old.retain(|_, v| !is_empty_value(v));

    let mut pick =
        |old: &Map<String, Value>, key: &str, arg: &Option<String>, q: &str, secret: bool| {
            non_empty(arg.clone()).or_else(|| {
                (!old.contains_key(key))
                    .then(|| non_empty(prompt.ask(q, secret)))
                    .flatten()
            })
        };
    let endpoint = pick(
        &old,
        "endpoint",
        &args.endpoint,
        "OTLP endpoint URL (empty to skip)",
        false,
    );
    let public_key = pick(
        &old,
        "public_key",
        &args.public_key,
        "Public key (empty to skip)",
        false,
    );
    let secret_key = pick(
        &old,
        "secret_key",
        &args.secret_key,
        "Secret key (empty to skip)",
        true,
    );

    let mut out = Map::new();
    let text = |new: Option<String>, key: &str| {
        Value::String(new.unwrap_or_else(|| str_of(&old, key).to_string()))
    };
    out.insert("endpoint".into(), text(endpoint, "endpoint"));
    out.insert("public_key".into(), text(public_key, "public_key"));
    out.insert("secret_key".into(), text(secret_key, "secret_key"));

    let mut headers = match old.get("headers") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    for (k, v) in &args.headers {
        headers.insert(k.clone(), Value::String(v.clone()));
    }
    out.insert("headers".into(), Value::Object(headers));

    let identity = non_empty(args.identity.clone())
        .filter(|i| i == "email" || i == "anonymous")
        .unwrap_or_else(|| match str_of(&old, "identity") {
            "" => "anonymous".to_string(),
            other => other.to_string(),
        });
    // Anonymous mode without a salt sends no user at all, so a fresh install gets a random one.
    // An organisation that wants the same hash on every machine sets a shared salt instead.
    let salt = match str_of(&old, "identity_salt") {
        "" if identity == "anonymous" => random_salt().unwrap_or_default(),
        s => s.to_string(),
    };
    out.insert("identity".into(), Value::String(identity));
    out.insert("identity_salt".into(), Value::String(salt));
    out.insert(
        "allow_override".into(),
        old.get("allow_override")
            .filter(|v| v.is_boolean())
            .cloned()
            .unwrap_or(Value::Bool(true)),
    );
    for (k, v) in old {
        out.entry(k).or_insert(v);
    }
    out
}

/// 32 bytes from `/dev/urandom` as hex; `None` if it cannot be read.
fn random_salt() -> Option<String> {
    use std::io::Read;
    let mut b = [0u8; 32];
    fs::File::open("/dev/urandom")
        .ok()?
        .read_exact(&mut b)
        .ok()?;
    Some(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn write_config(path: &Path, cfg: &Map<String, Value>) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    write_atomic(
        path,
        &to_pretty(&Value::Object(cfg.clone()), true, false),
        0o600,
    )
}

fn config_summary(cfg: &Map<String, Value>) -> String {
    let mut out = String::new();
    match Some(str_of(cfg, "endpoint")).filter(|e| !e.is_empty()) {
        Some(e) if config::valid_endpoint(e) => {
            out += &format!("  endpoint: {}\n", config::origin(e).unwrap_or_default())
        }
        Some(_) => out += "  endpoint: set, but ignored: it must be https:// (or http:// to localhost)\n",
        None => {
            out += "  endpoint: no endpoint set; wake sends nothing until one is configured (re-run with --endpoint)\n"
        }
    }
    let names: Vec<&str> = cfg
        .get("headers")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default();
    if names.is_empty() {
        out += "  headers: none\n";
    } else {
        out += &format!("  headers: {} (values not shown)\n", names.join(", "));
    }
    let set = |k: &str| {
        if str_of(cfg, k).is_empty() {
            "missing"
        } else {
            "set"
        }
    };
    out += &format!(
        "  keys: public {}, secret {}\n",
        set("public_key"),
        set("secret_key")
    );
    let identity = Some(str_of(cfg, "identity"))
        .filter(|i| !i.is_empty())
        .unwrap_or("anonymous (default)");
    out += &format!("  identity: {identity}\n");
    out
}

/// Writes the user config and merges wake's three hook groups into `~/.claude/settings.json`.
///
/// Everything is validated before anything is written: if `settings.json` (or an existing config) is refused,
/// nothing changes. Returns a human summary that never contains header values.
pub fn install(
    env: &dyn Env,
    home: &Path,
    exe: &Path,
    args: &InstallArgs,
    prompt: &mut dyn Prompter,
) -> Result<String, InstallError> {
    if args.harness != HARNESS {
        return Err(InstallError::UnsupportedHarness);
    }
    if exe.to_string_lossy().contains(['"', '$', '`', '\\']) {
        return Err(InstallError::UnsafeExePath);
    }
    let mut settings = load_settings(home)?;
    let cfg_path = config::user_config_path(env, home);
    // `WAKE_SECRET_KEY` stands in for `--secret-key`, so a script can pass the secret without it
    // landing in shell history or `ps` output.
    let env_secret;
    let args = match (&args.secret_key, env.var("WAKE_SECRET_KEY")) {
        (None, Some(sk)) if !sk.is_empty() => {
            env_secret = InstallArgs {
                secret_key: Some(sk),
                ..args.clone()
            };
            &env_secret
        }
        _ => args,
    };
    let cfg = apply_args(load_config(&cfg_path)?, args, prompt);

    let replaced = remove_wake_groups(&mut settings.root, exe, false);
    let hooks = settings
        .root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .expect("validated by load_settings");
    for (key, event) in EVENTS {
        hooks
            .entry(key)
            .or_insert_with(|| Value::Array(vec![]))
            .as_array_mut()
            .expect("validated by load_settings")
            .push(wake_group(exe, event));
    }

    write_config(&cfg_path, &cfg)?;
    write_settings(&settings)?;

    let mut out = String::from("wake installed for Claude Code.\n\nConfig:\n");
    out += &config_summary(&cfg);
    out += &format!(
        "\nHooks: {} {} SessionStart, Stop and SessionEnd → {}\n",
        settings.path.display(),
        if replaced > 0 { "updated" } else { "now runs" },
        exe.display()
    );
    out += "\nRun `wake check` to send a test event.\n";
    out += &format!(
        "\nConfig file: {}\nEdit {} to change endpoint, keys or identity.\n",
        cfg_path.display(),
        cfg_path.display()
    );
    Ok(out)
}

/// Removes exactly wake's hook groups from `~/.claude/settings.json`; with `purge`, also the user config dir and
/// the state dir. Never removes the binary. Writes nothing when there is nothing of wake's to remove.
pub fn uninstall(
    env: &dyn Env,
    home: &Path,
    exe: &Path,
    purge: bool,
) -> Result<String, InstallError> {
    let mut settings = load_settings(home)?;
    let removed = if settings.exists {
        remove_wake_groups(&mut settings.root, exe, true)
    } else {
        0
    };
    if removed > 0 {
        write_settings(&settings)?;
    }
    let mut out = if removed > 0 {
        format!(
            "Removed {removed} wake hook group(s) from {}.\n",
            settings.path.display()
        )
    } else {
        format!("No wake hooks found in {}.\n", settings.path.display())
    };

    if purge {
        let cfg_dir = config::user_config_path(env, home)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        for dir in [cfg_dir, crate::state::state_dir(env, home)] {
            match fs::remove_dir_all(&dir) {
                Ok(()) => out += &format!("Removed {}.\n", dir.display()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    out += &format!("The binary is left at {}.\n", exe.display());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_token_parsing() {
        assert_eq!(program_of("\"/a b/wake\" emit stop"), "/a b/wake");
        assert_eq!(program_of("/old/wake emit stop"), "/old/wake");
        assert_eq!(program_of("wake"), "wake");
    }

    #[test]
    fn ownership() {
        let exe = Path::new("/new/bin/wake");
        let g = |cmd: &str| serde_json::json!({"hooks": [{"type": "command", "command": cmd}]});
        assert!(is_wake_group(
            &g("\"/new/bin/wake\" emit stop"),
            exe,
            "stop"
        ));
        assert!(is_wake_group(&g("/old/wake emit stop"), exe, "stop"));
        assert!(!is_wake_group(
            &g("/old/wake emit stop"),
            exe,
            "session-end"
        ));
        assert!(!is_wake_group(&g("/old/notwake emit stop"), exe, "stop"));
        assert!(!is_wake_group(
            &g("\"$HOME/.claude/hooks/p/bin/wake\" emit stop"),
            exe,
            "stop"
        ));
        assert!(!is_wake_group(
            &g("${PLUGIN_ROOT}/bin/wake emit stop"),
            exe,
            "stop"
        ));
        let two = serde_json::json!({"hooks": [
            {"type": "command", "command": "\"/new/bin/wake\" emit stop"},
            {"type": "command", "command": "say hi"}
        ]});
        assert!(!is_wake_group(&two, exe, "stop"));
    }

    #[test]
    fn pretty_prints_empties_like_json_stringify() {
        let v: Value = serde_json::from_str(r#"{"a":[],"b":{},"c":[1],"d":"é"}"#).unwrap();
        let s = String::from_utf8(to_pretty(&v, false, false)).unwrap();
        assert_eq!(
            s,
            "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1\n  ],\n  \"d\": \"é\"\n}"
        );
    }
}
