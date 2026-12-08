// SPDX-License-Identifier: Apache-2.0
//! Who is acting, and on which host.

use crate::git::Repo;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Names of roles, not of agents. A role is held by an agent working from its own root; a root
/// of the role's own would be shared by every vendor that holds it, and on 2026-11-25 and 26
/// `~/susi-agents/lead` was, by Cursor and others in turn (the CEO, 2026-11-26: "agents must be
/// working on their own unique worktrees").
pub const ROLES: [&str; 1] = ["lead"];

/// Canonical local agent identifiers supported across Linux, macOS, and Windows.
pub const KNOWN_AGENTS: [&str; 6] = ["claude", "codex", "antigravity", "cursor", "grok", "gemini"];

/// Why `name` cannot be an agent's name, when it is a role's.
pub fn role(name: &str) -> Option<String> {
    let name = name.trim();
    ROLES
        .iter()
        .any(|role| name.eq_ignore_ascii_case(role))
        .then(|| {
            format!(
                "`{name}` is a role, not an agent: agents never share a folder. Work as your own tool's agent ({}) from your own root, and hold the lead with `susi-tools lead claim`",
                KNOWN_AGENTS.join(", ")
            )
        })
}

fn canonical_alias(lower: &str) -> &str {
    match lower {
        "agy" => "antigravity",
        "claude-code" | "claudecode" => "claude",
        "gemini-cli" | "geminicli" => "gemini",
        "openai-codex" => "codex",
        "cursor-agent" => "cursor",
        "grok-cli" => "grok",
        _ => lower,
    }
}

/// Normalize and validate an agent name across Linux, macOS, and Windows: trims whitespace,
/// refuses role names and unsafe path/flag characters, folds case to lowercase, maps known tool
/// aliases (`agy` -> `antigravity`, `claude-code` -> `claude`, `gemini-cli` -> `gemini`, etc.),
/// and validates `cloud-*` session names.
pub fn normalize(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("say who you are: --agent <name>, SUSI_AGENT, or git config susi.agent".into());
    }
    if let Some(why) = role(trimmed) {
        return Err(why);
    }
    if trimmed.starts_with('.')
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || !trimmed.chars().any(|c| c.is_ascii_alphanumeric())
    {
        return Err(format!(
            "`{trimmed}` is not a valid agent name: use ASCII letters, digits, `-`, `_`, or `.`"
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let canonical = canonical_alias(&lower).to_owned();
    if let Some(rest) = canonical.strip_prefix("cloud-") {
        if !rest.chars().any(|c| c.is_ascii_alphanumeric()) {
            return Err(format!("`{trimmed}` names no cloud agent after `cloud-`"));
        }
    }
    Ok(canonical)
}

/// The name as given, trimmed, or empty: `--agent`, else `$SUSI_AGENT`, else `git config
/// susi.agent`. Empty/whitespace-only values fall through to the next source.
pub fn given(given: Option<&str>, repo: &Repo) -> String {
    let non_empty = |s: String| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_owned())
    };
    given
        .map(str::to_owned)
        .and_then(non_empty)
        .or_else(|| std::env::var("SUSI_AGENT").ok().and_then(non_empty))
        .or_else(|| {
            repo.try_read(&["config", "--get", "susi.agent"])
                .and_then(non_empty)
        })
        .unwrap_or_default()
}

/// The agent's normalized name: `--agent`, else `$SUSI_AGENT`, else `git config susi.agent`; a
/// role's name or invalid identifier is refused.
pub fn name(given_name: Option<&str>, repo: &Repo) -> Result<String, String> {
    let raw = given(given_name, repo);
    normalize(&raw)
}

/// The token claims are kept under: upper case, letters and digits only (`claude` -> `CLAUDE`,
/// `agy` -> `ANTIGRAVITY`, `cloud-antigravity-1` -> `CLOUDANTIGRAVITY1`).
pub fn token(name: &str) -> Result<String, String> {
    let lower = name.trim().to_ascii_lowercase();
    let source = canonical_alias(&lower);
    let token: String = source
        .to_ascii_uppercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    if token.is_empty() {
        return Err("an agent name needs letters or digits".into());
    }
    Ok(token)
}

/// The user's home directory across Linux, macOS (`HOME`), and Windows (`HOME`, `USERPROFILE`, or
/// `HOMEDRIVE` + `HOMEPATH`).
pub fn home_dir() -> Option<PathBuf> {
    home_dir_from(
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
        std::env::var_os("HOMEDRIVE").as_deref(),
        std::env::var_os("HOMEPATH").as_deref(),
    )
}

fn home_dir_from(
    home: Option<&OsStr>,
    userprofile: Option<&OsStr>,
    homedrive: Option<&OsStr>,
    homepath: Option<&OsStr>,
) -> Option<PathBuf> {
    fn non_empty(v: Option<&OsStr>) -> Option<&OsStr> {
        v.filter(|s| !s.is_empty())
    }
    if let Some(h) = non_empty(home) {
        return Some(PathBuf::from(h));
    }
    if let Some(p) = non_empty(userprofile) {
        return Some(PathBuf::from(p));
    }
    if let (Some(drive), Some(path)) = (non_empty(homedrive), non_empty(homepath)) {
        let mut combined = drive.to_os_string();
        combined.push(path);
        return Some(PathBuf::from(combined));
    }
    None
}

/// `<home>/susi-agents/<normalized-agent>`.
pub fn default_root_in(home: &Path, agent: &str) -> Result<PathBuf, String> {
    let normalized = normalize(agent)?;
    Ok(home.join("susi-agents").join(normalized))
}

/// Default agent root under the user's home directory across Linux, macOS, and Windows.
pub fn default_root(agent: &str) -> Result<PathBuf, String> {
    let home = home_dir()
        .ok_or_else(|| "no HOME, USERPROFILE, or HOMEDRIVE/HOMEPATH: name the folder".to_owned())?;
    default_root_in(&home, agent)
}

fn root_matches(root: &crate::hooks::Root, wanted: Option<&str>) -> bool {
    let Some(me) = wanted else {
        return true;
    };
    std::iter::once(&root.agent)
        .chain(&root.aliases)
        .filter_map(|a| token(a).ok())
        .any(|t| t == me)
}

/// Discover an agent's root from `start` (ancestor `.susi-agent-root`), `$SUSI_HOME` parent, or
/// the default `<home>/susi-agents/<agent>` marker when `agent` is given.
#[allow(
    dead_code,
    reason = "public cross-OS root discovery helper for callers and tests"
)]
pub fn discover_root(start: &Path, agent: Option<&str>) -> Result<Option<PathBuf>, String> {
    let wanted = agent.map(token).transpose()?;
    if let Some(found) = crate::hooks::find_root(start)? {
        if root_matches(&found, wanted.as_deref()) {
            return Ok(Some(found.dir));
        }
    }
    if let Some(susi_home) = std::env::var_os("SUSI_HOME").filter(|v| !v.is_empty()) {
        if let Some(parent) = Path::new(&susi_home).parent() {
            if let Some(found) = crate::hooks::find_root(parent)? {
                if root_matches(&found, wanted.as_deref()) {
                    return Ok(Some(found.dir));
                }
            }
        }
    }
    if let Some(agent) = agent {
        if let Ok(candidate) = default_root(agent) {
            if candidate.join(crate::hooks::MARKER).is_file() {
                return Ok(Some(candidate));
            }
        }
    }
    Ok(None)
}

/// This machine's name, as the Board records it.
pub fn host() -> String {
    host_from(
        ["COMPUTERNAME", "HOSTNAME", "HOST"]
            .into_iter()
            .map(|k| std::env::var(k).ok()),
        &["/etc/hostname", "/proc/sys/kernel/hostname"],
    )
}

fn host_from(vars: impl IntoIterator<Item = Option<String>>, files: &[&str]) -> String {
    for value in vars.into_iter().flatten() {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    for path in files {
        if let Ok(s) = std::fs::read_to_string(path) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "unknown-host".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_is_no_agents_name() {
        for name in ["lead", "Lead", " LEAD "] {
            let why = super::role(name).expect(name);
            assert!(why.contains("gemini"), "{why}");
        }
        for name in [
            "claude",
            "codex",
            "antigravity",
            "grok",
            "cursor",
            "gemini",
            "lander",
            "leader",
        ] {
            assert!(super::role(name).is_none(), "{name}");
        }
    }

    #[test]
    fn multi_agent_names_normalize_and_validate() {
        for (raw, expected, expected_token) in [
            ("claude", "claude", "CLAUDE"),
            ("  Claude-Code ", "claude", "CLAUDE"),
            ("CODEX", "codex", "CODEX"),
            ("openai-codex", "codex", "CODEX"),
            ("Antigravity", "antigravity", "ANTIGRAVITY"),
            ("agy", "antigravity", "ANTIGRAVITY"),
            ("Cursor", "cursor", "CURSOR"),
            ("cursor-agent", "cursor", "CURSOR"),
            ("Grok", "grok", "GROK"),
            ("grok-cli", "grok", "GROK"),
            ("Gemini", "gemini", "GEMINI"),
            ("gemini-cli", "gemini", "GEMINI"),
            (
                "cloud-antigravity-f9dc8tma",
                "cloud-antigravity-f9dc8tma",
                "CLOUDANTIGRAVITYF9DC8TMA",
            ),
            ("CLOUD-Claude-1", "cloud-claude-1", "CLOUDCLAUDE1"),
            ("cloud-codex", "cloud-codex", "CLOUDCODEX"),
            ("cloud-cursor-42", "cloud-cursor-42", "CLOUDCURSOR42"),
            ("cloud-grok_1", "cloud-grok_1", "CLOUDGROK1"),
            ("cloud-gemini.2", "cloud-gemini.2", "CLOUDGEMINI2"),
        ] {
            assert_eq!(normalize(raw).unwrap(), expected, "raw={raw:?}");
            assert_eq!(token(raw).unwrap(), expected_token, "raw={raw:?}");
        }

        for bad in [
            "",
            "   ",
            "lead",
            "Lead",
            "../other",
            "a/b",
            "a\\b",
            ".hidden",
            "--flag",
            "a..b",
            "---",
            "cloud-",
            "cloud---",
            "claude code",
        ] {
            assert!(normalize(bad).is_err(), "expected err for {bad:?}");
        }
    }

    #[test]
    fn home_root_and_host_resolve_across_platforms() {
        assert_eq!(
            home_dir_from(Some(OsStr::new("/home/dev")), None, None, None),
            Some(PathBuf::from("/home/dev"))
        );
        assert_eq!(
            home_dir_from(
                Some(OsStr::new("")),
                Some(OsStr::new("C:\\Users\\dev")),
                None,
                None
            ),
            Some(PathBuf::from("C:\\Users\\dev"))
        );
        assert_eq!(
            home_dir_from(
                None,
                None,
                Some(OsStr::new("C:")),
                Some(OsStr::new("\\Users\\dev"))
            ),
            Some(PathBuf::from("C:\\Users\\dev"))
        );
        assert_eq!(home_dir_from(None, None, None, None), None);

        let mac_home = Path::new("/Users/dev");
        assert_eq!(
            default_root_in(mac_home, "Antigravity").unwrap(),
            PathBuf::from("/Users/dev/susi-agents/antigravity")
        );
        assert_eq!(
            default_root_in(mac_home, "cloud-Cursor-1").unwrap(),
            PathBuf::from("/Users/dev/susi-agents/cloud-cursor-1")
        );

        assert_eq!(
            host_from([Some("WIN-HOST".into()), None, None], &[]),
            "WIN-HOST"
        );
        assert_eq!(
            host_from(
                [Some("  ".into()), None, Some("macbook.local\n".into())],
                &[]
            ),
            "macbook.local"
        );
        assert_eq!(host_from([None, None], &[]), "unknown-host");
    }

    #[test]
    fn discover_root_finds_marker_from_nested_worktree() {
        let dir = std::env::temp_dir().join(format!("susi-agent-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = crate::hooks::init(&dir.join("antigravity"), "antigravity", 1).unwrap();
        let nested = root.join("wt-task/src");
        std::fs::create_dir_all(&nested).unwrap();

        assert_eq!(
            discover_root(&nested, Some("agy")).unwrap(),
            Some(root.clone())
        );
        assert_eq!(discover_root(&nested, Some("cursor")).unwrap(), None);
        assert_eq!(discover_root(&nested, None).unwrap(), Some(root));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
