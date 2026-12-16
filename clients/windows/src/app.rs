//! The Freefall app for Windows: the OS-neutral parts (settings, models, the
//! run's arguments, how the brain is started). The window, the tray icon,
//! Credential Manager and the brain process live in `win::app`.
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

/// The Credential Manager entry that holds the Anthropic key.
pub const ANTHROPIC_CREDENTIAL: &str = "Freefall/anthropic";

/// The models the app offers. Demo needs no key and only plans (dry run).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Demo,
    ClaudeSonnet,
    ClaudeOpus,
}

impl Model {
    pub const ALL: [Model; 3] = [Model::ClaudeSonnet, Model::ClaudeOpus, Model::Demo];

    /// The brain's provider spec (`FREEFALL_PROVIDER`).
    pub fn provider(self) -> &'static str {
        match self {
            Model::Demo => "fake:demo",
            Model::ClaudeSonnet => "anthropic:claude-sonnet-5-5",
            Model::ClaudeOpus => "anthropic:claude-opus-5-5",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Model::Demo => "Demo (no key, dry run only)",
            Model::ClaudeSonnet => "Claude Sonnet 5.5 (fast)",
            Model::ClaudeOpus => "Claude Opus 5.5 (most capable)",
        }
    }

    pub fn needs_key(self) -> bool {
        self != Model::Demo
    }

    /// The setting's stored name.
    pub fn id(self) -> &'static str {
        match self {
            Model::Demo => "demo",
            Model::ClaudeSonnet => "claude-sonnet",
            Model::ClaudeOpus => "claude-opus",
        }
    }

    pub fn from_id(id: &str) -> Option<Model> {
        Model::ALL.into_iter().find(|m| m.id() == id)
    }

    /// The model the brain actually runs: a model that needs a key falls
    /// back to Demo until one is saved.
    pub fn effective(self, have_key: bool) -> Model {
        if self.needs_key() && !have_key { Model::Demo } else { self }
    }
}

/// What the app remembers between runs. No key is ever stored here: the key
/// lives in Credential Manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub model: Model,
    /// Drive (live input) or a dry run.
    pub live: bool,
    /// The one app Freefall may see and touch (Private mode), by exe name.
    pub app: String,
    /// The Freefall checkout with the brain (`.venv` and `src/freefall`).
    pub repo: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            model: Model::ClaudeSonnet,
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
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "model" => s.model = Model::from_id(v).unwrap_or(s.model),
                "live" => s.live = v == "true",
                "app" if valid_app_name(v) => s.app = v.into(),
                "repo" if !v.is_empty() => s.repo = Some(PathBuf::from(v)),
                _ => {}
            }
        }
        s
    }

    pub fn render(&self) -> String {
        let mut out = format!("model={}\nlive={}\napp={}\n", self.model.id(), self.live, self.app);
        if let Some(r) = &self.repo {
            out.push_str(&format!("repo={}\n", r.display()));
        }
        out
    }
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

/// The client's arguments for one task. Live input is only ever Drive in
/// Private mode, with the same flags the command line needs.
pub fn task_args(s: &Settings, text: &str, effective: Model) -> Result<Vec<String>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Type what Freefall should do first.".into());
    }
    if !valid_app_name(&s.app) {
        return Err("Pick the app Freefall may use (for example notepad).".into());
    }
    if s.live && effective == Model::Demo {
        return Err("Live input needs a real model. Add your Anthropic key in Settings, or use Dry run.".into());
    }
    let mode = if s.live { Mode::Drive } else { Mode::DryRun };
    let mut args = vec![
        "--brain".into(),
        format!("ws://127.0.0.1:{BRAIN_PORT}/v1/session"),
        "--text".into(),
        text.into(),
        "--mode".into(),
        mode.as_str().into(),
        "--private".into(),
        s.app.clone(),
        "--seconds".into(),
        TASK_SECONDS.to_string(),
    ];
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

/// The brain's environment changes: the model, and for Claude the key under
/// the name the brain reads. Every other vendor's key is removed, so the
/// brain only ever has the one key the person chose.
pub fn brain_env(model: Model, key: Option<&str>) -> (Vec<(&'static str, String)>, Vec<&'static str>) {
    let mut set = vec![("FREEFALL_PROVIDER", model.provider().to_string())];
    if model.needs_key()
        && let Some(k) = key
    {
        set.push(("ANTHROPIC_API_KEY", k.to_string()));
    }
    let remove = vec![
        "CLAUDE_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "OPENROUTER_API_KEY",
        "DEEPSEEK_API_KEY",
        "FREEFALL_BRAIN_TOKEN",
    ];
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
            model: Model::ClaudeOpus,
            live: true,
            app: "notepad".into(),
            repo: Some(PathBuf::from(r"C:\Users\Rob\freefall-windows")),
        };
        let text = s.render();
        assert_eq!(Settings::parse(&text), s);
        assert!(!text.to_lowercase().contains("key"));
        // Bad values keep the defaults.
        let bad = Settings::parse("model=gpt\napp=..\\evil\nlive=yes\nnoise\n");
        assert_eq!(bad, Settings::default());
    }

    #[test]
    fn a_model_without_a_key_runs_as_the_demo() {
        assert_eq!(Model::ClaudeSonnet.effective(false), Model::Demo);
        assert_eq!(Model::ClaudeSonnet.effective(true), Model::ClaudeSonnet);
        assert_eq!(Model::Demo.effective(true), Model::Demo);
        for m in Model::ALL {
            assert_eq!(Model::from_id(m.id()), Some(m));
        }
    }

    #[test]
    fn a_dry_run_task_passes_the_clients_own_checks() {
        let s = Settings::default();
        let a = parse_args(&task_args(&s, "type hello", Model::Demo).unwrap()).unwrap();
        assert_eq!(a.mode, Mode::DryRun);
        assert_eq!(a.private.as_deref(), Some("notepad"));
        assert!(!a.allow_live);
    }

    #[test]
    fn live_input_is_drive_in_private_mode_and_needs_a_real_model() {
        let s = Settings {
            live: true,
            ..Settings::default()
        };
        assert!(task_args(&s, "type hello", Model::Demo).is_err());
        let a = parse_args(&task_args(&s, "type hello", Model::ClaudeSonnet).unwrap()).unwrap();
        assert_eq!(a.mode, Mode::Drive);
        assert!(a.allow_live);
        assert_eq!(a.private.as_deref(), Some("notepad"));
        // The consent prompt still has to say yes: parse_args never sets it.
        assert!(!a.drive_consent);
        assert!(task_args(&s, "   ", Model::ClaudeSonnet).is_err());
    }

    #[test]
    fn the_brain_gets_only_the_chosen_key() {
        let (set, remove) = brain_env(Model::ClaudeSonnet, Some("sk-ant-test"));
        assert!(set.contains(&("FREEFALL_PROVIDER", "anthropic:claude-sonnet-5-5".into())));
        assert!(set.contains(&("ANTHROPIC_API_KEY", "sk-ant-test".into())));
        assert!(remove.contains(&"OPENAI_API_KEY") && remove.contains(&"FREEFALL_BRAIN_TOKEN"));
        let (set, _) = brain_env(Model::Demo, Some("sk-ant-test"));
        assert_eq!(set, vec![("FREEFALL_PROVIDER", "fake:demo".to_string())]);
        assert!(brain_args().windows(2).any(|w| w == ["--host", "127.0.0.1"]));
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
    fn keys_and_app_names_are_checked() {
        assert!(plausible_key(&"a".repeat(40)));
        assert!(!plausible_key("short"));
        assert!(!plausible_key(&format!("{} {}", "a".repeat(20), "b".repeat(20))));
        assert!(valid_app_name("notepad") && valid_app_name("Code - Insiders"));
        assert!(!valid_app_name("") && !valid_app_name(r"..\x") && !valid_app_name("a/b"));
    }

    #[test]
    fn status_lines_hide_internal_ids() {
        assert_eq!(status_line("say: hello").as_deref(), Some("Freefall: hello"));
        assert_eq!(status_line("session s_1 with freefall/0.2"), None);
        assert_eq!(status_line("c_000000000001 ok=true "), None);
        assert_eq!(
            status_line("c_000000000002 ok=false input: cut short").as_deref(),
            Some("A step failed: input: cut short")
        );
        assert_eq!(status_line("released: shift").as_deref(), Some("released: shift"));
    }
}
