//! The Freefall app for Windows: the OS-neutral parts (settings, models and
//! keys, the run's arguments, how the brain is started). The window, the tray
//! icon, the microphone, Credential Manager and the brain process live in
//! `win::app`, `win::mic`, `win::creds` and `win::brain`.
//!
//! The app is a front end for the same client the command line runs: a task
//! goes through `runner::parse_args`, so every rule it checks (live input
//! needs Private mode, the consent prompt, Esc twice) holds here too.

use std::path::{Path, PathBuf};

use freefall_client_core::protocol::Mode;

/// The brain's port. The client finds the brain's token file from it.
pub const BRAIN_PORT: u16 = 8765;

/// How long a task may run before the client gives up.
pub const TASK_SECONDS: u64 = 300;

/// The brain's speech-to-text for push to talk, with an OpenAI key: OpenAI's
/// recommended model for recorded speech (the same endpoint as
/// gpt-4o-transcribe, which the brain already calls).
pub const STT_SPEC: &str = "openai:gpt-transcribe";

/// The key speech-to-text needs.
pub const STT_KEY: &str = "OPENAI_API_KEY";

/// A vendor the brain can plan with, as in the macOS app's Settings > Models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    pub name: &'static str,
    pub vendor: &'static str,
    /// The environment variable the brain reads the key from; None: no key.
    pub key_env: Option<&'static str>,
    pub default_model: &'static str,
    pub hint: &'static str,
    /// Where to get a key, for "Get one at ...".
    pub key_url: &'static str,
}

pub const DEMO: Provider = Provider {
    name: "Demo",
    vendor: "fake",
    key_env: None,
    default_model: "demo",
    hint: "A scripted model for a first look: no key, no network, dry run only",
    key_url: "",
};

pub const PROVIDERS: [Provider; 6] = [
    Provider {
        name: "OpenRouter",
        vendor: "openrouter",
        key_env: Some("OPENROUTER_API_KEY"),
        default_model: "google/gemini-3.1-flash-lite",
        hint: "One key for many models: openrouter.ai/keys",
        key_url: "openrouter.ai/keys",
    },
    Provider {
        name: "OpenAI",
        vendor: "openai",
        key_env: Some("OPENAI_API_KEY"),
        default_model: "gpt-6-luna",
        hint: "platform.openai.com/api-keys (also used for voice)",
        key_url: "platform.openai.com/api-keys",
    },
    Provider {
        name: "Anthropic",
        vendor: "anthropic",
        key_env: Some("ANTHROPIC_API_KEY"),
        default_model: "claude-sonnet-5-5",
        hint: "console.anthropic.com/settings/keys",
        key_url: "console.anthropic.com/settings/keys",
    },
    Provider {
        name: "Gemini",
        vendor: "gemini",
        key_env: Some("GEMINI_API_KEY"),
        default_model: "gemini-3.1-flash-lite",
        hint: "aistudio.google.com/apikey",
        key_url: "aistudio.google.com/apikey",
    },
    Provider {
        name: "DeepSeek",
        vendor: "deepseek",
        key_env: Some("DEEPSEEK_API_KEY"),
        default_model: "deepseek-flash",
        hint: "platform.deepseek.com/api_keys",
        key_url: "platform.deepseek.com/api_keys",
    },
    DEMO,
];

/// Every key the app can store, by the brain's variable name.
pub fn key_envs() -> Vec<&'static str> {
    PROVIDERS.iter().filter_map(|p| p.key_env).collect()
}

pub fn provider(vendor: &str) -> Option<Provider> {
    PROVIDERS.iter().copied().find(|p| p.vendor == vendor)
}

/// The Credential Manager entry for a key, e.g. `Freefall/OPENROUTER_API_KEY`.
pub fn credential(key_env: &str) -> String {
    format!("Freefall/{key_env}")
}

/// A model name the brain can take: no spaces or control characters.
pub fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '@'))
}

/// What the app remembers between runs. No key is ever stored here: keys
/// live in Credential Manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The planner's vendor (`openrouter`, `anthropic`, ... or `fake`).
    pub vendor: String,
    pub model: String,
    /// Drive (live input) or a dry run.
    pub live: bool,
    /// The one app Freefall may see and touch (Private mode), by exe name.
    pub app: String,
    /// The Freefall checkout with the brain (`.venv` and `src/freefall`).
    pub repo: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        let p = PROVIDERS[0];
        Settings {
            vendor: p.vendor.into(),
            model: p.default_model.into(),
            live: false,
            app: "notepad".into(),
            repo: None,
        }
    }
}

impl Settings {
    /// `key=value` lines; unknown or bad lines are skipped.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        let mut model = None;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "vendor" if provider(v).is_some() => s.vendor = v.into(),
                "model" if valid_model(v) => model = Some(v.to_string()),
                "live" => s.live = v == "true",
                "app" if valid_app_name(v) => s.app = v.into(),
                "repo" if !v.is_empty() => s.repo = Some(PathBuf::from(v)),
                _ => {}
            }
        }
        // A model saved without its vendor (an older settings file) is
        // dropped: it may belong to another vendor.
        if text.lines().any(|l| l.trim_start().starts_with("vendor=")) {
            s.model = model.unwrap_or_else(|| s.provider().default_model.into());
        }
        s
    }

    pub fn render(&self) -> String {
        let mut out = format!(
            "vendor={}\nmodel={}\nlive={}\napp={}\n",
            self.vendor, self.model, self.live, self.app
        );
        if let Some(r) = &self.repo {
            out.push_str(&format!("repo={}\n", r.display()));
        }
        out
    }

    pub fn provider(&self) -> Provider {
        provider(&self.vendor).unwrap_or(DEMO)
    }

    /// The planner the brain runs (`FREEFALL_PROVIDER`): the chosen one, or
    /// the Demo model while its key is missing.
    pub fn spec(&self, saved: &dyn Fn(&str) -> bool) -> String {
        let p = self.provider();
        match p.key_env {
            Some(env) if saved(env) && valid_model(&self.model) => format!("{}:{}", p.vendor, self.model),
            _ => "fake:demo".into(),
        }
    }
}

/// The scripted Demo model: plans only, never acts.
pub fn is_demo(spec: &str) -> bool {
    spec.starts_with("fake:")
}

/// A short name for the planner, for the window.
pub fn spec_label(spec: &str) -> String {
    if is_demo(spec) {
        return "Demo, no key, dry run only".into();
    }
    let (vendor, model) = spec.split_once(':').unwrap_or((spec, ""));
    let name = provider(vendor).map_or(vendor, |p| p.name);
    format!("{name} {model}")
}

/// The keys the brain is given: the planner's, and the OpenAI key, which
/// the brain uses for push-to-talk speech-to-text (as on macOS). Other saved
/// keys stay in Credential Manager.
pub fn brain_keys(spec: &str) -> Vec<&'static str> {
    let vendor = spec.split(':').next().unwrap_or("");
    let mut out: Vec<&'static str> = provider(vendor).and_then(|p| p.key_env).into_iter().collect();
    if !out.contains(&STT_KEY) {
        out.push(STT_KEY);
    }
    out
}

/// An exe name without a path or extension, such as `notepad`.
pub fn valid_app_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
        && !name.contains("..")
}

/// The client's arguments for one task. `text` is None for a spoken request
/// (the app adds the recording). Live input is only ever Drive in Private
/// mode, with the same flags the command line needs.
pub fn task_args(s: &Settings, text: Option<&str>, spec: &str) -> Result<Vec<String>, String> {
    let text = text.map(str::trim);
    if text == Some("") {
        return Err("Type or say what Freefall should do first.".into());
    }
    if !valid_app_name(&s.app) {
        return Err("Pick the app Freefall may use (for example notepad).".into());
    }
    if s.live && is_demo(spec) {
        return Err("Live input needs a real model. Add a key in Settings, or use Dry run.".into());
    }
    let mode = if s.live { Mode::Drive } else { Mode::DryRun };
    let mut args = vec![
        "--brain".into(),
        format!("ws://127.0.0.1:{BRAIN_PORT}/v1/session"),
        "--mode".into(),
        mode.as_str().into(),
        "--private".into(),
        s.app.clone(),
        "--seconds".into(),
        TASK_SECONDS.to_string(),
    ];
    if let Some(t) = text {
        args.extend(["--text".into(), t.into()]);
    }
    if s.live {
        args.push("--allow-live-input".into());
    }
    Ok(args)
}

/// Is `dir` a Freefall checkout with the brain installed?
pub fn is_brain_repo(dir: &Path, exists: &dyn Fn(&Path) -> bool) -> bool {
    exists(&dir.join("src").join("freefall").join("__main__.py")) && exists(&venv_python(dir))
}

pub fn venv_python(repo: &Path) -> PathBuf {
    repo.join(".venv").join("Scripts").join("python.exe")
}

/// Where to look for the brain: the saved folder, then the folders above
/// the app's exe, then `%USERPROFILE%\freefall-windows`.
pub fn find_repo(
    saved: Option<&Path>,
    exe: Option<&Path>,
    home: Option<&Path>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = saved.map(Path::to_path_buf).into_iter().collect();
    if let Some(exe) = exe {
        candidates.extend(exe.ancestors().skip(1).take(6).map(Path::to_path_buf));
    }
    if let Some(home) = home {
        candidates.push(home.join("freefall-windows"));
    }
    candidates.into_iter().find(|d| is_brain_repo(d, exists))
}

/// The brain's command line: `python -m freefall serve` on 127.0.0.1.
pub fn brain_args() -> Vec<String> {
    [
        "-m",
        "freefall",
        "serve",
        "--host",
        "127.0.0.1",
        "--port",
        &BRAIN_PORT.to_string(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// The brain's environment changes: the planner, the keys it gets, and
/// voice through OpenAI when that key is there. Every key variable the brain
/// knows is removed first, so it only ever has the keys the app hands it.
pub fn brain_env(spec: &str, keys: &[(&'static str, String)]) -> (Vec<(&'static str, String)>, Vec<&'static str>) {
    let mut set = vec![("FREEFALL_PROVIDER", spec.to_string())];
    for (env, value) in keys {
        if !value.is_empty() {
            set.push((env, value.clone()));
        }
    }
    if set.iter().any(|(e, _)| *e == STT_KEY) {
        set.push(("FREEFALL_STT", STT_SPEC.into()));
    }
    let mut remove = vec![
        "CLAUDE_API_KEY",
        "GOOGLE_API_KEY",
        "AI_GATEWAY_API_KEY",
        "OPENAI_COMPATIBLE_API_KEY",
        "DEEPGRAM_API_KEY",
        "TYPESAFE_API_KEY",
        "DASHSCOPE_API_KEY",
        "FREEFALL_DEXTER_KEY",
        "FREEFALL_BRAIN_TOKEN",
        "FREEFALL_STT",
        "FREEFALL_PROVIDER",
    ];
    remove.extend(key_envs());
    (set, remove)
}

/// A key worth saving: printable, no spaces, a sensible length. The key is
/// never shown back; this only catches a paste of the wrong thing.
pub fn plausible_key(key: &str) -> bool {
    (20..=512).contains(&key.len()) && key.chars().all(|c| c.is_ascii_graphic())
}

/// One line of the run for the window: the client's lines, with the brain's
/// internal ids left out.
pub fn status_line(line: &str) -> Option<String> {
    if let Some(rest) = line.strip_prefix("say: ") {
        return Some(format!("Freefall: {rest}"));
    }
    if let Some(rest) = line.strip_prefix("task: ") {
        return Some(format!("Task: {rest}"));
    }
    if line.starts_with("session ") {
        return None;
    }
    if line.starts_with("c_") {
        // "<id> ok=<bool> <error>": only a failed step is worth showing.
        let rest = line.split_once(' ').map_or("", |(_, r)| r);
        return rest
            .strip_prefix("ok=false")
            .map(|e| format!("A step failed: {}", e.trim()).trim_end_matches(": ").to_string());
    }
    Some(line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::runner::parse_args;

    #[test]
    fn settings_round_trip_and_never_hold_a_key() {
        let s = Settings {
            vendor: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            live: true,
            app: "notepad".into(),
            repo: Some(PathBuf::from(r"C:\Users\Rob\freefall-windows")),
        };
        let text = s.render();
        assert_eq!(Settings::parse(&text), s);
        assert!(!text.to_lowercase().contains("key"));
        // Bad values keep the defaults; an old file's model without a vendor is dropped.
        let bad = Settings::parse("vendor=evil\nmodel=a b\napp=..\\evil\nlive=yes\nnoise\n");
        assert_eq!(bad, Settings::default());
        assert_eq!(Settings::parse("model=claude-sonnet\n"), Settings::default());
    }

    #[test]
    fn the_planner_is_the_demo_until_its_key_is_saved() {
        let s = Settings::default();
        assert_eq!(s.spec(&|_| false), "fake:demo");
        assert_eq!(
            s.spec(&|e| e == "OPENROUTER_API_KEY"),
            "openrouter:google/gemini-3.1-flash-lite"
        );
        // A key for another vendor does not count.
        assert_eq!(s.spec(&|e| e == "OPENAI_API_KEY"), "fake:demo");
        assert_eq!(spec_label("openrouter:google/gemini-3.1-flash-lite"), "OpenRouter google/gemini-3.1-flash-lite");
        assert!(spec_label("fake:demo").starts_with("Demo"));
    }

    #[test]
    fn the_brain_gets_the_planners_key_and_openai_for_voice() {
        assert_eq!(brain_keys("openrouter:x"), vec!["OPENROUTER_API_KEY", "OPENAI_API_KEY"]);
        assert_eq!(brain_keys("openai:gpt-6-luna"), vec!["OPENAI_API_KEY"]);
        assert_eq!(brain_keys("fake:demo"), vec!["OPENAI_API_KEY"]);
        let keys = [
            ("OPENROUTER_API_KEY", "or-test".to_string()),
            ("OPENAI_API_KEY", "oa-test".to_string()),
        ];
        let (set, remove) = brain_env("openrouter:x", &keys);
        assert!(set.contains(&("FREEFALL_PROVIDER", "openrouter:x".into())));
        assert!(set.contains(&("OPENROUTER_API_KEY", "or-test".into())));
        assert!(set.contains(&("FREEFALL_STT", STT_SPEC.into())));
        for env in key_envs() {
            assert!(remove.contains(&env), "{env} is cleared first");
        }
        assert!(remove.contains(&"FREEFALL_BRAIN_TOKEN"));
        // Without an OpenAI key the brain keeps its own speech-to-text setting.
        let (set, _) = brain_env("openrouter:x", &keys[..1]);
        assert!(!set.iter().any(|(e, _)| *e == "FREEFALL_STT"));
        assert!(brain_args().windows(2).any(|w| w == ["--host", "127.0.0.1"]));
    }

    #[test]
    fn a_dry_run_task_passes_the_clients_own_checks() {
        let s = Settings::default();
        let a = parse_args(&task_args(&s, Some("type hello"), "fake:demo").unwrap()).unwrap();
        assert_eq!(a.mode, Mode::DryRun);
        assert_eq!(a.private.as_deref(), Some("notepad"));
        assert_eq!(a.text.as_deref(), Some("type hello"));
        assert!(!a.allow_live);
        // A spoken request has no text; the app adds the recording.
        let a = parse_args(&task_args(&s, None, "fake:demo").unwrap()).unwrap();
        assert_eq!(a.text, None);
    }

    #[test]
    fn live_input_is_drive_in_private_mode_and_needs_a_real_model() {
        let s = Settings {
            live: true,
            ..Settings::default()
        };
        assert!(task_args(&s, Some("type hello"), "fake:demo").is_err());
        let a = parse_args(&task_args(&s, Some("type hello"), "openrouter:x").unwrap()).unwrap();
        assert_eq!(a.mode, Mode::Drive);
        assert!(a.allow_live);
        assert_eq!(a.private.as_deref(), Some("notepad"));
        // The consent prompt still has to say yes: parse_args never sets it.
        assert!(!a.drive_consent);
        assert!(task_args(&s, Some("   "), "openrouter:x").is_err());
    }

    #[test]
    fn the_repo_is_found_from_the_saved_folder_or_near_the_exe() {
        let repo = PathBuf::from(r"C:\r\freefall-windows");
        let have = [
            repo.join("src").join("freefall").join("__main__.py"),
            venv_python(&repo),
        ];
        let exists = |p: &Path| have.iter().any(|h| h == p);
        let exe = repo.join("target").join("debug").join("freefall-app.exe");
        assert_eq!(find_repo(None, Some(&exe), None, &exists), Some(repo.clone()));
        assert_eq!(find_repo(None, None, Some(Path::new(r"C:\r")), &exists), Some(repo.clone()));
        assert_eq!(find_repo(Some(Path::new(r"C:\nope")), None, None, &exists), None);
    }

    #[test]
    fn every_keyed_vendor_says_where_to_get_a_key() {
        for p in PROVIDERS.iter().filter(|p| p.key_env.is_some()) {
            assert!(p.key_url.contains('.') && !p.key_url.contains(' '), "{}", p.name);
        }
    }

    #[test]
    fn keys_models_and_app_names_are_checked() {
        assert!(plausible_key(&"a".repeat(40)));
        assert!(!plausible_key("short"));
        assert!(!plausible_key(&format!("{} {}", "a".repeat(20), "b".repeat(20))));
        assert!(valid_app_name("notepad") && valid_app_name("Code - Insiders"));
        assert!(!valid_app_name("") && !valid_app_name(r"..\x") && !valid_app_name("a/b"));
        assert!(valid_model("google/gemini-3.1-flash-lite") && !valid_model("a b") && !valid_model(""));
        assert_eq!(credential("OPENROUTER_API_KEY"), "Freefall/OPENROUTER_API_KEY");
    }

    #[test]
    fn status_lines_hide_internal_ids() {
        assert_eq!(status_line("say: hello").as_deref(), Some("Freefall: hello"));
        assert_eq!(status_line("task: open notepad").as_deref(), Some("Task: open notepad"));
        assert_eq!(status_line("session s_1 with freefall/0.2"), None);
        assert_eq!(status_line("c_000000000001 ok=true "), None);
        assert_eq!(
            status_line("c_000000000002 ok=false input: cut short").as_deref(),
            Some("A step failed: input: cut short")
        );
        assert_eq!(status_line("released: shift").as_deref(), Some("released: shift"));
    }
}
