//! The CLI registry: built-in verified records ∪ an optional user TOML.
//!
//! ADR-0001: discover, don't hardcode-only. We ship a built-in set of verified
//! seats, but a TOML at `~/.config/wicked-council/clis.toml` (or a path override
//! for tests) is merged on load. User records default to `ConfirmOnProbe` so the
//! probe verifies their headless flag before the council relies on them.
//!
//! The registry record is the de-drift source of truth — flags are encoded here,
//! never re-derived per call.

use std::path::{Path, PathBuf};

use council_core::{AgenticCli, Category, Confidence, InputMode};
use serde::Deserialize;

/// The shape of the user TOML file: `[[cli]]` array-of-tables.
#[derive(Debug, Deserialize)]
struct TomlRegistry {
    #[serde(default)]
    cli: Vec<TomlCli>,
}

/// One `[[cli]]` table. Mirrors [`AgenticCli`] but every field beyond the four
/// required ones is optional, so a minimal record is valid.
#[derive(Debug, Deserialize)]
struct TomlCli {
    key: String,
    display_name: String,
    binary: String,
    headless_invocation: String,
    #[serde(default)]
    category: Option<Category>,
    #[serde(default)]
    input_mode: Option<InputMode>,
    #[serde(default)]
    version_probe: Option<Vec<String>>,
    #[serde(default)]
    trust_flags: Option<Vec<String>>,
    #[serde(default)]
    alt_binaries: Option<Vec<String>>,
    #[serde(default)]
    confidence: Option<Confidence>,
    #[serde(default)]
    enabled_for_council: Option<bool>,
}

impl From<TomlCli> for AgenticCli {
    fn from(t: TomlCli) -> Self {
        AgenticCli {
            key: t.key,
            display_name: t.display_name,
            binary: t.binary,
            headless_invocation: t.headless_invocation,
            category: t.category.unwrap_or_default(),
            input_mode: t.input_mode.unwrap_or_default(),
            version_probe: t.version_probe.unwrap_or_default(),
            trust_flags: t.trust_flags.unwrap_or_default(),
            alt_binaries: t.alt_binaries.unwrap_or_default(),
            // User records default to confirm-on-probe (ADR-0001).
            confidence: t.confidence.unwrap_or(Confidence::ConfirmOnProbe),
            enabled_for_council: t.enabled_for_council.unwrap_or(true),
        }
    }
}

/// The built-in, hand-verified registry. A representative slice of the catalog in
/// ARCHITECTURE §3 — enough to exercise every code path. The full ~30-CLI roster is
/// data, not logic; it grows by appending records here or via the user TOML.
pub fn builtin() -> Vec<AgenticCli> {
    vec![
        AgenticCli {
            key: "claude".into(),
            display_name: "Claude Code".into(),
            binary: "claude".into(),
            headless_invocation: "claude -p \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["claude".into(), "--version".into()],
            trust_flags: vec!["--dangerously-skip-permissions".into()],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
        },
        AgenticCli {
            key: "codex".into(),
            display_name: "OpenAI Codex CLI".into(),
            binary: "codex".into(),
            headless_invocation: "codex exec \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["codex".into(), "--version".into()],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
        },
        AgenticCli {
            key: "gemini".into(),
            display_name: "Gemini CLI".into(),
            binary: "gemini".into(),
            headless_invocation: "gemini -p \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["gemini".into(), "--version".into()],
            trust_flags: vec!["--yolo".into()],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
        },
        AgenticCli {
            key: "ollama".into(),
            display_name: "Ollama (local runner)".into(),
            binary: "ollama".into(),
            headless_invocation: "ollama run llama3 \"{PROMPT}\"".into(),
            category: Category::LocalRunner,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["ollama".into(), "--version".into()],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
        },
        AgenticCli {
            key: "llm".into(),
            display_name: "Simon Willison's llm".into(),
            binary: "llm".into(),
            headless_invocation: "llm \"{PROMPT}\"".into(),
            category: Category::Chat,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["llm".into(), "--version".into()],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
        },
    ]
}

/// The default user-registry path: `~/.config/wicked-council/clis.toml`.
/// Returns `None` if a home directory cannot be determined.
pub fn default_user_path() -> Option<PathBuf> {
    // Cross-platform home resolution without the `dirs` crate.
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(
        home.join(".config")
            .join("wicked-council")
            .join("clis.toml"),
    )
}

/// Load the merged registry: built-ins overlaid with the user TOML at `user_path`
/// (if it exists and parses). On key collision the **user** record wins (the user
/// can override a built-in). A missing file is not an error — built-ins are returned.
///
/// Returns `Err` only if the file exists but cannot be parsed (so a malformed TOML
/// is surfaced honestly rather than silently dropped).
pub fn load(user_path: Option<&Path>) -> Result<Vec<AgenticCli>, String> {
    let mut merged: Vec<AgenticCli> = builtin();

    if let Some(path) = user_path {
        if path.exists() {
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("reading {}: {e}", path.display()))?;
            let parsed: TomlRegistry =
                toml::from_str(&raw).map_err(|e| format!("parsing {}: {e}", path.display()))?;
            for tcli in parsed.cli {
                let cli: AgenticCli = tcli.into();
                // User record overrides a built-in with the same key.
                if let Some(slot) = merged.iter_mut().find(|c| c.key == cli.key) {
                    *slot = cli;
                } else {
                    merged.push(cli);
                }
            }
        }
    }

    Ok(merged)
}

/// `registry list` payload: the merged records as JSON, plus counts.
pub fn list_json(clis: &[AgenticCli]) -> serde_json::Value {
    serde_json::json!({
        "count": clis.len(),
        "clis": clis,
    })
}
