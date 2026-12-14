// SPDX-License-Identifier: Apache-2.0
//! `susi-tools hook <stage>`: what the Git hooks of Susi and Susi Tools run. Each repository's
//! `.githooks/<stage>` is one line that calls this, so the rules live in one place, written
//! once and tested here. What a repository asks for beyond the common rules, its hook says:
//!
//! - `--token-prefix <prefix>` (repeatable): the product's own licence tokens, `<prefix>.` or
//!   `<prefix>:` and 40 or more token characters, are refused like any other secret. The prefix
//!   comes from the repository, so this program names no product's tokens.
//! - `--isolation`: the agent's own `SUSI_HOME`, build target and scratch folders, outside every
//!   checkout, so no two running instances share state, for the repository whose programs read
//!   `SUSI_HOME`.
//!
//! The stages:
//!
//! - `pre-commit`: the agent's own root and a fresh checkout (`hooks.rs`), then the staged
//!   change: no new blob of 1 MiB or more, no secret-shaped line, no added `dbg!(`,
//!   identical `CLAUDE.md` and `GEMINI.md` pointers, and the staged Rust files formatted.
//! - `commit-msg <file>`: a subject that says what; a `Task:` trailer naming a task recorded or
//!   claimed here; for a claimed task, the claim is yours and covers every staged file; a sized
//!   task states where its agent looked (the reuse rule, `hooks.rs`).
//! - `pre-push <remote> [url]`: refs and records on standard input, as Git gives them. Only
//!   `main` is a branch, and it only moves forward; agents publish to `refs/agents/<name>`
//!   (fast-forwards, or deleted); `vX.Y.Z` tags are created once; the task queue's records are
//!   blobs; Board items are created once, as blobs. Anything else is refused.
//! - `post-checkout <old> <new> <flag>`: after `git worktree add`, lists the finished worktrees
//!   to remove first. Advice only.
//!
//! The public repositories' boundary (nothing of the private product enters them) is the public
//! firewall's: `pre-push` in a public repository runs the script Susi keeps (`public_firewall`),
//! so this public program never spells out the private product's markers.
//!
//! Escape hatches, deliberate and visible, never the default: those of the single rules (see
//! `hooks.rs`) and `SUSI_ALLOW_SHARED_HOME` for the isolation check.

use crate::git::Repo;
use crate::hooks::{self, Stop};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A staged or pushed blob this large is refused when new, and advised about when it changes.
pub const MAX_BLOB_BYTES: u64 = 1_048_576;
/// The task queue's record namespaces: compare-and-swap blobs, not source history.
const QUEUE_NAMESPACES: [&str; 6] = [
    "refs/claims/",
    "refs/claim-agents/",
    "refs/claim-generation/",
    "refs/closed/",
    "refs/abandoned/",
    // The lead's claim (`susi-tools lead`): one compare-and-swap blob, as a task's claim is.
    "refs/lead/",
];

const USAGE: &str = "\
  susi-tools hook pre-commit [--isolation] [--token-prefix <prefix>]...
  susi-tools hook commit-msg <message-file>
  susi-tools hook pre-push <remote> [url]   (records on standard input)
  susi-tools hook post-checkout <old> <new> <flag>
Each repository's .githooks/<stage> is one line that runs the stage with the options it needs.";

/// What a repository's hook asks for beyond the common rules.
#[derive(Default)]
struct Policy {
    isolation: bool,
    token_prefixes: Vec<String>,
}

/// `hook <stage> ...`; `args` starts at the stage.
pub fn run_cli(args: &[&str]) -> Result<(), Stop> {
    if args.iter().any(|a| matches!(*a, "--help" | "-h")) {
        println!("{USAGE}");
        return Ok(());
    }
    let mut policy = Policy::default();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match *arg {
            "--isolation" => policy.isolation = true,
            "--token-prefix" => policy.token_prefixes.push(
                it.next()
                    .map(|p| (*p).to_owned())
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| Stop::Usage("--token-prefix needs a value".into()))?,
            ),
            other => rest.push(other),
        }
    }
    // What `git commit -a` or `git commit <path>` is committing is in the index Git names here.
    crate::git::keep_hook_index();
    let cwd = std::env::current_dir().map_err(|e| format!("no current folder: {e}"))?;
    let repo = Repo::open(&cwd)?;
    match rest.as_slice() {
        ["pre-commit"] => pre_commit(&repo, &policy),
        ["commit-msg", file] => {
            let message = std::fs::read_to_string(file)
                .map_err(|e| Stop::Usage(format!("cannot read {file}: {e}")))?;
            commit_msg(&repo, &message)
        }
        ["pre-push", _remote, ..] => {
            let mut input = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)
                .map_err(|e| format!("cannot read the push records: {e}"))?;
            pre_push(&repo, &input)
        }
        ["post-checkout", old, ..] => {
            if is_zero(old) {
                advise_finished_worktrees(&repo);
            }
            Ok(())
        }
        _ => Err(Stop::Usage(format!(
            "unknown hook stage {:?}\n{USAGE}",
            rest.join(" ")
        ))),
    }
}

fn is_zero(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

fn warn(text: &str) {
    eprintln!("⚠ {text}");
}

/// Refusals gathered from several rules, reported together.
#[derive(Default)]
struct Refusals(Vec<String>);

impl Refusals {
    fn add(&mut self, text: String) {
        self.0.push(format!("❌ {text}"));
    }

    fn finish(self) -> Result<(), Stop> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Stop::Refused(self.0.join("\n")))
        }
    }
}

// --- pre-commit ---------------------------------------------------------------------------

fn pre_commit(repo: &Repo, policy: &Policy) -> Result<(), Stop> {
    let merging = repo.git_dir().join("MERGE_HEAD").is_file();
    hooks::own_root(repo, None)?;
    if !merging {
        hooks::fresh(repo, "origin")?;
    }
    if !merging && policy.isolation {
        isolation(repo)?;
    }
    let staged = staged_files(repo)?;
    if staged.is_empty() {
        return Ok(());
    }
    let mut refusals = Refusals::default();
    for file in &staged {
        if file.size >= MAX_BLOB_BYTES {
            if file.status == 'A' {
                refusals.add(format!(
                    "{} is {} bytes; a blob of 1 MiB or more stays out of source, where every clone would carry it for good.",
                    file.path, file.size
                ));
            } else {
                warn(&format!(
                    "{} is {} bytes; move it out of source or shrink it (advice).",
                    file.path, file.size
                ));
            }
        }
    }
    let diff = repo.read(&[
        "-c",
        "core.quotepath=off",
        "diff",
        "--cached",
        "-U0",
        "--no-color",
        "--no-renames",
        "--diff-filter=ACMR",
    ])?;
    check_added_lines(&added_lines(&diff), &policy.token_prefixes, &mut refusals);
    if merging {
        return refusals.finish();
    }
    if staged
        .iter()
        .any(|f| f.path == "CLAUDE.md" || f.path == "GEMINI.md")
    {
        if let (Some(claude), Some(gemini)) = (
            repo.try_read(&["show", ":CLAUDE.md"]),
            repo.try_read(&["show", ":GEMINI.md"]),
        ) {
            if claude != gemini {
                refusals.add("CLAUDE.md and GEMINI.md must stay byte-identical pointers.".into());
            }
        }
    }
    refusals.finish()?;
    formatting(repo, &staged)
}

struct Staged {
    path: String,
    oid: String,
    status: char,
    size: u64,
}

/// The staged additions and changes (`--raw`), each sized with one `git cat-file`.
fn staged_files(repo: &Repo) -> Result<Vec<Staged>, String> {
    let raw = repo.read(&[
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-abbrev",
        "--no-renames",
        "--diff-filter=ACMR",
    ])?;
    let mut fields = raw.split('\0');
    let mut files = Vec::new();
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let parts: Vec<&str> = meta.split_whitespace().collect();
        let (Some(oid), Some(status)) = (parts.get(3), parts.get(4)) else {
            continue;
        };
        files.push(Staged {
            path: path.to_owned(),
            oid: (*oid).to_owned(),
            status: status.chars().next().unwrap_or('M'),
            size: 0,
        });
    }
    let oids: Vec<String> = files.iter().map(|f| f.oid.clone()).collect();
    for (file, size) in files.iter_mut().zip(repo.sizes(&oids)?) {
        file.size = size;
    }
    Ok(files)
}

/// `(file, line)` for every added line of a zero-context diff, leaving out vendored upstream
/// code and test fixtures, which stay as their authors wrote them. Borrows directly from `diff`.
fn added_lines(diff: &str) -> Vec<(&str, &str)> {
    let mut file = "";
    let mut skip = false;
    let mut lines = Vec::new();
    for line in diff.lines() {
        if let Some(path) = line.strip_prefix("+++ ") {
            file = path.strip_prefix("b/").unwrap_or(path);
            skip = file.starts_with("vendor/")
                || file.contains("/vendor/")
                || file.starts_with("tests/fixtures/")
                || file.contains("/tests/fixtures/");
        } else if let Some(text) = line.strip_prefix('+') {
            if !skip {
                lines.push((file, text));
            }
        }
    }
    lines
}

fn check_added_lines(lines: &[(&str, &str)], token_prefixes: &[String], refusals: &mut Refusals) {
    let mut secrets: Vec<&str> = Vec::new();
    let mut debug: Vec<&str> = Vec::new();
    for &(file, line) in lines {
        if secret_shaped(line, token_prefixes) && !secrets.contains(&file) {
            secrets.push(file);
        }
        if file.ends_with(".rs") && has_dbg(line) && !debug.contains(&file) {
            debug.push(file);
        }
    }
    if !secrets.is_empty() {
        refusals.add(format!(
            "Secrets never enter source (rotate any that did): a key, licence token or API token in: {}",
            secrets.join(" ")
        ));
    }
    if !debug.is_empty() {
        refusals.add(format!(
            "remove dbg! from: {} (debug output never ships)",
            debug.join(" ")
        ));
    }
}

/// A private-key header alone on its line (as in a key file, so code and documents that name
/// the header pass), a well-known API token shape, or a licence token of one of the
/// repository's `token_prefixes`.
pub fn secret_shaped(line: &str, token_prefixes: &[String]) -> bool {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("-----BEGIN ") {
        // `PRIVATE KEY-----`, or one upper-case word before it (`RSA`, `OPENSSH`, `EC`).
        let typed = rest.split_once(' ').is_some_and(|(word, after)| {
            !word.is_empty()
                && word.bytes().all(|b| b.is_ascii_uppercase())
                && after == "PRIVATE KEY-----"
        });
        if rest == "PRIVATE KEY-----" || rest == "PGP PRIVATE KEY BLOCK-----" || typed {
            return true;
        }
    }
    let alnum = |c: char| c.is_ascii_alphanumeric();
    let token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-');
    let upper_digit = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit();
    let licence = token_prefixes
        .iter()
        .any(|prefix| run_after_sep(line, prefix, token, 40));
    let id_token = |c: char| alnum(c) || c == '_' || c == '-';
    licence
        || run_after(line, "ghp_", alnum, 36)
        || run_after(line, "gho_", alnum, 36)
        || run_after(line, "ghs_", alnum, 36)
        || run_after(line, "ghu_", alnum, 36)
        || run_after(line, "glpat-", id_token, 20)
        || run_after(line, "github_pat_", |c| alnum(c) || c == '_', 40)
        || run_after(line, "sk-ant-", id_token, 30)
        || run_after(line, "sk-proj-", id_token, 30)
        || run_after(line, "xoxb-", id_token, 24)
        || run_after(line, "AIza", id_token, 30)
        || run_after(line, "AKIA", upper_digit, 16)
        || run_after_sep(line, "SUSI-ADMIN-v1", token, 40)
        || run_after_sep(line, "SUSI-ACCT-v1", token, 40)
        || run_after_sep(line, "SUSI-RTOK-v1", token, 40)
}

/// Whether `prefix` followed by `.` or `:` appears in `line`, followed by at least `min`
/// characters of `class`, without per-line `format!` heap allocations.
fn run_after_sep(line: &str, prefix: &str, class: impl Fn(char) -> bool, min: usize) -> bool {
    if prefix.is_empty() {
        return false;
    }
    let mut rest = line;
    while let Some(at) = rest.find(prefix) {
        let after = &rest[at + prefix.len()..];
        if matches!(after.as_bytes().first(), Some(b'.' | b':'))
            && after[1..]
                .chars()
                .take_while(|c| class(*c))
                .take(min)
                .count()
                == min
        {
            return true;
        }
        let step = rest[at..].chars().next().map_or(1, char::len_utf8);
        rest = &rest[at + step..];
    }
    false
}

/// Whether some `prefix` in `line` is followed by at least `min` characters of `class`.
fn run_after(line: &str, prefix: &str, class: impl Fn(char) -> bool, min: usize) -> bool {
    line.match_indices(prefix).any(|(at, _)| {
        line[at + prefix.len()..]
            .chars()
            .take_while(|c| class(*c))
            .take(min)
            .count()
            == min
    })
}

/// An added `dbg!(` that is not the tail of a longer name.
pub fn has_dbg(line: &str) -> bool {
    line.match_indices("dbg!(").any(|(at, _)| {
        line[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
    })
}

/// The staged Rust files with `rustfmt --check`, each with its crate's edition (well under a
/// second); only when that fails, the authoritative `cargo fmt --all --check`, so a file
/// outside every crate's module tree never refuses what the full formatter accepts.
fn formatting(repo: &Repo, staged: &[Staged]) -> Result<(), Stop> {
    let work = repo.work_tree()?;
    let mut by_edition: Vec<(String, Vec<PathBuf>)> = Vec::new();
    let mut edition_cache: HashMap<PathBuf, String> = HashMap::new();
    for file in staged {
        if !file.path.ends_with(".rs")
            || file.path.starts_with("vendor/")
            || file.path.contains("/vendor/")
        {
            continue;
        }
        let path = work.join(&file.path);
        if !path.is_file() {
            continue;
        }
        let edition = edition_of_cached(work, &file.path, &mut edition_cache);
        match by_edition.iter_mut().find(|(e, _)| *e == edition) {
            Some((_, files)) => files.push(path),
            None => by_edition.push((edition, vec![path])),
        }
    }
    let quick = by_edition.iter().all(|(edition, files)| {
        crate::cargo_program::rustfmt_command(work)
            .args(["--edition", edition, "--check"])
            .args(files)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    });
    if quick {
        return Ok(());
    }
    let full = crate::cargo_program::command(work)
        .args(["fmt", "--all", "--check"])
        .status()
        .is_ok_and(|s| s.success());
    if full {
        return Ok(());
    }
    Err(Stop::Refused(
        "❌ Formatting: run `cargo fmt --all` and commit again.".into(),
    ))
}

/// The edition named by the nearest `Cargo.toml` above `path` that names one (2021 otherwise),
/// caching each visited relative directory so `Cargo.toml` is parsed at most once per crate across
/// staged files.
fn edition_of_cached(work: &Path, path: &str, cache: &mut HashMap<PathBuf, String>) -> String {
    let mut dir = Path::new(path).parent();
    let mut visited = Vec::new();
    let resolved = loop {
        let Some(d) = dir else {
            break "2021".to_owned();
        };
        if let Some(cached) = cache.get(d) {
            break cached.clone();
        }
        visited.push(d.to_path_buf());
        if let Ok(text) = std::fs::read_to_string(work.join(d).join("Cargo.toml")) {
            let named = text.lines().find_map(|line| {
                let value = line.trim().strip_prefix("edition")?.trim_start();
                let value = value.strip_prefix('=')?.trim().strip_prefix('"')?;
                let year = value.split('"').next()?;
                (!year.is_empty() && year.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| year.to_owned())
            });
            if let Some(year) = named {
                break year;
            }
        }
        dir = d.parent();
    };
    for d in visited {
        cache.insert(d, resolved.clone());
    }
    resolved
}

// --- isolation -----------------------------------------------------------------------------

/// Refuse when this instance would build, test or run a Susi program in state another instance
/// shares: `SUSI_HOME` unset, relative, a shared default or inside a checkout, or claimed by
/// another live worktree; a build target or scratch folder inside a checkout. On success the
/// home records which worktree owns it (`<SUSI_HOME>/.agent-isolation`).
fn isolation(repo: &Repo) -> Result<(), Stop> {
    if hooks::allowed("SUSI_ALLOW_SHARED_HOME") {
        eprintln!("[isolation] SUSI_ALLOW_SHARED_HOME is set: isolation checks skipped on purpose");
        return Ok(());
    }
    let top = canon(repo.work_tree()?);
    let checkouts = worktrees(repo)
        .into_iter()
        .map(|w| canon(&w.path))
        .collect::<Vec<_>>();
    let refuse = |why: String, how: &str| {
        Err(Stop::Refused(format!(
            "❌ {why}\n   {how}\n   Each running instance keeps its own state, so agents never read or overwrite each other's.\n   (a human who deliberately wants a shared environment sets SUSI_ALLOW_SHARED_HOME=1)"
        )))
    };
    let home_var = std::env::var("SUSI_HOME").unwrap_or_default();
    if home_var.is_empty() {
        return refuse(
            "SUSI_HOME is unset, so every Susi program falls back to the shared default home".into(),
            "set your own before the first build, test or run: export SUSI_HOME=<your agent root>/susi-home",
        );
    }
    if !Path::new(&home_var).is_absolute() {
        return refuse(
            format!("SUSI_HOME='{home_var}' is relative; only an absolute SUSI_HOME is read"),
            "set an absolute path under your agent root",
        );
    }
    let home = canon(Path::new(&home_var));
    for shared in default_homes() {
        if under(&home, &canon(&shared)) {
            return refuse(
                format!(
                    "SUSI_HOME='{home_var}' is the shared default {} or inside it",
                    shared.display()
                ),
                "one home per running instance, under your agent root",
            );
        }
    }
    if let Some(checkout) = checkouts.iter().find(|c| under(&home, c)) {
        return refuse(
            format!(
                "SUSI_HOME='{home_var}' is inside the checkout {}",
                checkout.display()
            ),
            "put your home under your agent root, outside every checkout",
        );
    }
    let marker = home.join(".agent-isolation");
    let existing_marker = std::fs::read_to_string(&marker).ok();
    if let Some(text) = &existing_marker {
        let first = text.lines().next().unwrap_or("");
        let claimed = PathBuf::from(first.strip_prefix("worktree=").unwrap_or(first));
        if !claimed.as_os_str().is_empty()
            && !same_path(&claimed, &top)
            && checkouts.iter().any(|c| same_path(c, &claimed))
        {
            return refuse(
                format!(
                    "SUSI_HOME='{home_var}' was claimed by the worktree {}, which still exists; this one is {}",
                    claimed.display(),
                    top.display()
                ),
                "one home per worktree and per running instance: give this one its own under your agent root",
            );
        }
    }
    for var in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "TMPDIR",
        "TEMP",
        "TMP",
    ] {
        let Ok(value) = std::env::var(var) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let path = Path::new(&value);
        let target = var.starts_with("CARGO_");
        if target && !path.is_absolute() {
            return refuse(
                format!(
                    "{var}='{value}' is relative; cargo resolves it against where the build runs"
                ),
                "set an absolute folder under your agent root, outside every checkout",
            );
        }
        let resolved = canon(&if path.is_absolute() {
            path.to_path_buf()
        } else {
            top.join(path)
        });
        if let Some(checkout) = checkouts.iter().find(|c| under(&resolved, c)) {
            return refuse(
                format!(
                    "{var}='{value}' is inside the checkout {}",
                    checkout.display()
                ),
                "use your own folder under your agent root, outside every checkout",
            );
        }
    }
    if home.is_dir() {
        let expected = format!("worktree={}\n", top.display());
        if existing_marker.as_deref() != Some(expected.as_str()) {
            let temp = home.join(format!(".agent-isolation.tmp.{}", std::process::id()));
            let written =
                std::fs::write(&temp, expected).and_then(|()| std::fs::rename(&temp, &marker));
            if written.is_err() {
                let _ = std::fs::remove_file(&temp);
            }
        }
    }
    Ok(())
}

/// The homes every un-isolated instance shares: `~/.susi` and the per-user config folder.
fn default_homes() -> Vec<PathBuf> {
    let home = hooks::user_home();
    let mut homes = Vec::new();
    if let Some(home) = &home {
        homes.push(home.join(".susi"));
    }
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            homes.push(PathBuf::from(appdata).join("intellibitz/susi/config"));
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = &home {
            homes.push(home.join("Library/Application Support/intellibitz.susi"));
        }
    } else if let Some(config) = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")))
    {
        homes.push(config.join("susi"));
    }
    homes
}

fn canon(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Paths compared as the host compares them: Windows folds case, and names one folder both with
/// and without the `\\?\` prefix. Canonicalizing gives a folder that exists the prefix and leaves
/// one that does not yet exist plain, so until 2026-11-24 (T-CLAUDE-11) the isolation check missed
/// a new SUSI_HOME inside a checkout on Windows.
fn key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = match text.strip_prefix("//?/") {
        Some(rest) => match rest.strip_prefix("UNC/") {
            Some(share) => format!("//{share}"),
            None => rest.to_owned(),
        },
        None => text,
    };
    let text = text.trim_end_matches('/').to_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    key(&canon(a)) == key(&canon(b))
}

/// `path` is `dir` or lies inside it.
fn under(path: &Path, dir: &Path) -> bool {
    let (path, dir) = (key(path), key(dir));
    !dir.is_empty() && (path == dir || path.starts_with(&format!("{dir}/")))
}

// --- commit-msg -----------------------------------------------------------------------------

fn commit_msg(repo: &Repo, message: &str) -> Result<(), Stop> {
    if repo.git_dir().join("MERGE_HEAD").is_file() {
        return Ok(());
    }
    let message: String = message
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| format!("{l}\n"))
        .collect();
    let subject = message
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .to_owned();
    if ["Merge ", "Revert ", "fixup! ", "squash! ", "amend! "]
        .iter()
        .any(|p| subject.starts_with(p))
    {
        return Ok(());
    }
    let staged: Vec<String> = repo
        .read(&["diff", "--cached", "--name-only", "--no-renames"])?
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    if !staged.is_empty() && staged.iter().all(|p| p.starts_with(".agents/tasks/")) {
        return Ok(());
    }
    if subject.chars().count() > 72 {
        warn(&format!(
            "the subject is {} characters; keep it to 72 or fewer, so a one-line log shows it whole (advice).",
            subject.chars().count()
        ));
    }
    if subject.ends_with('.') {
        warn("the subject ends with a period; drop it (advice).");
    }
    if matches!(
        subject.trim().to_lowercase().as_str(),
        "wip" | "update" | "wip:" | "update:"
    ) {
        return Err(Stop::Refused(format!(
            "❌ say what the commit does, not \"{subject}\": the log is how the next agent finds it."
        )));
    }
    let tasks: Vec<String> = hooks::tasks_in_message(&message)
        .into_iter()
        .filter(|id| task_id_shaped(id))
        .collect();
    if tasks.is_empty() {
        return Err(Stop::Refused(
            "❌ this commit names no task: every change traces to a task its agent claimed. End the message with a trailer:\n     Task: T-<AGENT>-<n>   (a task recorded or claimed here: susi-tools tasks start ...)".into(),
        ));
    }
    let work = repo.work_tree()?;
    let me = crate::agent::name(None, repo)
        .ok()
        .and_then(|n| crate::agent::token(&n).ok());
    let claims = remote_claims(repo);
    for id in &tasks {
        let recorded = work
            .join(".agents/tasks")
            .join(format!("{id}.json"))
            .is_file();
        let claim = claims.get(id.as_str());
        if !recorded && claim.is_none() {
            return Err(Stop::Refused(format!(
                "❌ {id} is neither an open task in this checkout nor claimed on this repository: every change traces to a task its agent claimed. Claim it here first (susi-tools tasks claim {id} --scope <path>), or merge origin/main if its record is new."
            )));
        }
        if let Some(claim) = claim {
            let owner = crate::agent::token(&claim.agent).ok();
            if let Some(owner) = &owner {
                match &me {
                    Some(me) if owner != me => {
                        return Err(Stop::Refused(format!(
                            "❌ {id} is claimed by {}, not by you ({me}): ask on the Board, or work on a task of your own.",
                            claim.agent
                        )));
                    }
                    None if claim.live(crate::time::now_unix()) => {
                        return Err(Stop::Refused(format!(
                            "❌ {id} is claimed by {}: set SUSI_AGENT (or git config susi.agent) to prove you own the claim.",
                            claim.agent
                        )));
                    }
                    _ => {}
                }
            }
            scope(id, &claim.scopes, &staged)?;
        }
    }
    if let Some(me) = &me {
        others_claims(&claims, work, me, &tasks, &staged)?;
    } else if !claims.is_empty() {
        others_claims(&claims, work, "", &tasks, &staged)?;
    }
    hooks::reuse(work, &tasks)
}

/// Every remote claim this checkout last saw, read once for both the commit's own tasks and the
/// overlap check against other agents' live claims.
fn remote_claims(repo: &Repo) -> HashMap<String, crate::claims::Claim> {
    let Ok(refs) = repo.refs("refs/susi-tools/remote/claims/") else {
        return HashMap::new();
    };
    if refs.is_empty() {
        return HashMap::new();
    }
    let oids: Vec<String> = refs.iter().map(|(_, oid)| oid.clone()).collect();
    let Ok(blobs) = repo.blobs(&oids) else {
        return HashMap::new();
    };
    let mut map = HashMap::with_capacity(refs.len());
    for ((name, _), blob) in refs.into_iter().zip(blobs) {
        let Some(task) = name.strip_prefix("refs/susi-tools/remote/claims/") else {
            continue;
        };
        if let Some(claim) = blob.as_deref().and_then(crate::claims::Claim::parse) {
            map.insert(task.to_owned(), claim);
        }
    }
    map
}

fn within_scope(path: &str, scope: &str) -> bool {
    let s = scope.trim_end_matches('/');
    path == s
        || path
            .strip_prefix(s)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// No staged file lies inside a live claim another agent holds on another open task: a task
/// recorded here but not claimed (its claim refused for that overlap) otherwise had nothing to
/// keep its commit off another agent's claimed paths.
fn others_claims(
    claims: &HashMap<String, crate::claims::Claim>,
    work: &std::path::Path,
    me: &str,
    tasks: &[String],
    staged: &[String],
) -> Result<(), Stop> {
    let code: Vec<&String> = staged
        .iter()
        .filter(|p| !p.starts_with(".agents/tasks/"))
        .collect();
    if code.is_empty() || claims.is_empty() {
        return Ok(());
    }
    let now = crate::time::now_unix();
    for (task, claim) in claims {
        let theirs = crate::agent::token(&claim.agent).ok();
        if !claim.live(now)
            || tasks.iter().any(|t| t == task)
            || theirs.as_deref().is_none_or(|t| t == me)
        {
            continue;
        }
        let open = work
            .join(".agents/tasks")
            .join(format!("{task}.json"))
            .is_file();
        if !open {
            continue;
        }
        for path in &code {
            if let Some(s) = claim.scopes.iter().find(|s| within_scope(path, s)) {
                return Err(Stop::Refused(format!(
                    "❌ {path} is inside {s}, which {} claims for {task}: ask them on the Board, or wait until they finish.",
                    claim.agent
                )));
            }
        }
    }
    Ok(())
}

/// `T-<LETTERS AND DIGITS>-<digits>`.
fn task_id_shaped(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("T-") else {
        return false;
    };
    let Some((agent, number)) = rest.rsplit_once('-') else {
        return false;
    };
    !agent.is_empty()
        && agent
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
}

/// Every staged file except task records lies inside one of the claim's scopes.
fn scope(task: &str, scopes: &[String], staged: &[String]) -> Result<(), Stop> {
    let code: Vec<&String> = staged
        .iter()
        .filter(|p| !p.starts_with(".agents/tasks/"))
        .collect();
    if code.is_empty() {
        return Ok(());
    }
    if scopes.is_empty() {
        return Err(Stop::Refused(format!(
            "❌ {task} reserves no paths: release it and claim it again with a scope that covers this change (susi-tools tasks claim {task} --scope <path>)."
        )));
    }
    let outside: Vec<&str> = code
        .iter()
        .filter(|p| !scopes.iter().any(|s| within_scope(p, s)))
        .map(|p| p.as_str())
        .collect();
    if !outside.is_empty() {
        return Err(Stop::Refused(format!(
            "❌ files outside the scopes {task} claims ({}): {}",
            scopes.join(", "),
            outside.join(", ")
        )));
    }
    Ok(())
}

// --- pre-push -------------------------------------------------------------------------------

fn pre_push(repo: &Repo, records: &str) -> Result<(), Stop> {
    let mut parsed = Vec::new();
    for line in records.lines().filter(|l| !l.trim().is_empty()) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_local_ref, local, remote_ref, remote] = fields[..] else {
            return Err(Stop::Refused(format!(
                "❌ malformed pre-push record: {line}"
            )));
        };
        parsed.push((local, remote_ref, remote));
    }
    // Resolve every pushed object's type in one `git cat-file --batch-check=%(objecttype)`
    // process instead of spawning a `cat-file -t` subprocess per ref (which turns a multi-ref
    // `backup-push` of `refs/board/*` into thousands of forks).
    let mut seen_specs: HashSet<String> = HashSet::new();
    let mut specs: Vec<String> = Vec::new();
    for &(local, remote_ref, remote) in &parsed {
        if let Some(spec) = needed_type_spec(local, remote_ref, remote) {
            if seen_specs.insert(spec.clone()) {
                specs.push(spec);
            }
        }
    }
    let mut types: HashMap<String, String> = HashMap::with_capacity(specs.len());
    if !specs.is_empty() {
        let resolved = repo
            .object_types(&specs)
            .map_err(|why| Stop::Refused(format!("❌ pre-push: {why}")))?;
        for (spec, kind) in specs.into_iter().zip(resolved) {
            if let Some(kind) = kind {
                types.insert(spec, kind);
            }
        }
    }
    for (local, remote_ref, remote) in parsed {
        push_rule(repo, &types, local, remote_ref, remote)
            .map_err(|why| Stop::Refused(format!("❌ pre-push: {why}")))?;
    }
    if is_public(repo) {
        public_firewall(repo, records)
            .map_err(|why| Stop::Refused(format!("❌ pre-push: {why}")))?;
    }
    Ok(())
}

/// Whether the repository is one of the public repositories (`.susi-repo-role`: `public-…`).
/// Checks Git object history (`HEAD`, `refs/heads/main`, `refs/remotes/origin/main`) in addition
/// to the working tree and `susi.publicFirewall` config so bare clones or uncommitted working-tree
/// deletions cannot silently bypass the public firewall or public backup isolation.
pub fn is_public(repo: &Repo) -> bool {
    let wt_public = repo
        .work_tree()
        .ok()
        .and_then(crate::home::role)
        .is_some_and(|role| role.starts_with("public-"));
    if wt_public {
        return true;
    }
    for spec in [
        "HEAD:.susi-repo-role",
        "refs/heads/main:.susi-repo-role",
        "refs/remotes/origin/main:.susi-repo-role",
    ] {
        if repo
            .try_read(&["cat-file", "blob", spec])
            .is_some_and(|role| role.trim().starts_with("public-"))
        {
            return true;
        }
    }
    repo.try_read(&["config", "--get", "susi.publicFirewall"])
        .is_some_and(|s| !s.trim().is_empty())
}

/// A public repository (Susi Tools) is pushed only through its firewall, which keeps
/// the private product out of it: the script Susi keeps, named by `git config
/// susi.publicFirewall`, given the refs being pushed as a server's pre-receive reads them (`old
/// new ref`), and run in this repository. This public program does not spell out what the
/// firewall looks for. The repositories of record run no server hooks, so every push runs it
/// here, and a push with no firewall named is refused.
fn public_firewall(repo: &Repo, records: &str) -> Result<(), String> {
    let script = repo
        .try_read(&["config", "--get", "susi.publicFirewall"])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or("a public repository is pushed only through its firewall: name the one Susi keeps with `git config susi.publicFirewall <path>`")?;
    if script.starts_with('-')
        || script.contains('\0')
        || script.contains('\n')
        || script.contains('\r')
    {
        return Err(format!(
            "invalid susi.publicFirewall script path {script:?}"
        ));
    }
    let input: String = records
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            match fields[..] {
                [_, local, remote_ref, remote] => Some(format!("{remote} {local} {remote_ref}\n")),
                _ => None,
            }
        })
        .collect();
    let mut command = std::process::Command::new("sh");
    command.arg("--").arg(&script);
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(&name);
        }
    }
    command
        .env("GIT_DIR", repo.git_dir())
        .current_dir(repo.work_tree().unwrap_or_else(|_| repo.git_dir()))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("the firewall {script} did not run: {e}"))?;
    let stdin = child.stdin.take();
    let write_res = std::thread::scope(|s| {
        let writer = stdin.map(|mut pipe| {
            let bytes = input.as_bytes();
            s.spawn(move || {
                use std::io::Write as _;
                pipe.write_all(bytes)
            })
        });
        let out = child.wait_with_output();
        let written = writer.map(|h| h.join());
        (out, written)
    });
    let out = write_res
        .0
        .map_err(|e| format!("the firewall {script} did not finish: {e}"))?;
    if let Some(Err(_)) = write_res.1 {
        return Err(format!("the firewall {script} input writer panicked"));
    }
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "the public firewall refused the push: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn contains(repo: &Repo, ancestor: &str, tip: &str) -> bool {
    repo.read(&["merge-base", "--is-ancestor", ancestor, tip])
        .is_ok()
}

/// The object spec whose type `push_rule` will inspect for this record, if any.
fn needed_type_spec(local: &str, remote_ref: &str, remote: &str) -> Option<String> {
    let deleting = is_zero(local);
    if deleting {
        return None;
    }
    if let Some(name) = remote_ref.strip_prefix("refs/agents/") {
        return (!name.is_empty() && !name.contains('/')).then(|| local.to_owned());
    }
    if let Some(tag) = remote_ref.strip_prefix("refs/tags/") {
        if !is_zero(remote) {
            return None;
        }
        let mut chars = tag.chars();
        let release_tag =
            chars.next() == Some('v') && chars.next().is_some_and(|c| c.is_ascii_digit());
        return release_tag.then(|| format!("{local}^{{commit}}"));
    }
    if QUEUE_NAMESPACES.iter().any(|ns| remote_ref.starts_with(ns)) {
        return Some(local.to_owned());
    }
    if let Some(number) = remote_ref.strip_prefix("refs/board/items/") {
        let valid = !number.is_empty()
            && !number.starts_with('0')
            && number.bytes().all(|b| b.is_ascii_digit())
            && is_zero(remote);
        return valid.then(|| local.to_owned());
    }
    None
}

/// The rule for one pushed ref.
fn push_rule(
    repo: &Repo,
    types: &HashMap<String, String>,
    local: &str,
    remote_ref: &str,
    remote: &str,
) -> Result<(), String> {
    let deleting = is_zero(local);
    let kind_of = |spec: &str| types.get(spec).map(String::as_str).unwrap_or("");
    let fast_forward = || {
        if is_zero(remote) || contains(repo, remote, local) {
            Ok(())
        } else {
            Err(format!(
                "{local} does not contain {remote_ref} at {remote} (no force pushes; merge it first)"
            ))
        }
    };
    if remote_ref == "refs/heads/main" {
        if deleting {
            return Err("main is never deleted".into());
        }
        return fast_forward();
    }
    if let Some(name) = remote_ref.strip_prefix("refs/agents/") {
        if name.is_empty() || name.contains('/') {
            return Err(format!(
                "{remote_ref}: an agent publishes to refs/agents/<name>, one segment"
            ));
        }
        if deleting {
            return Ok(());
        }
        if kind_of(local) != "commit" {
            return Err(format!("{remote_ref} must name a commit"));
        }
        return fast_forward();
    }
    if let Some(tag) = remote_ref.strip_prefix("refs/tags/") {
        if deleting || !is_zero(remote) {
            return Err(format!(
                "tags are created once and never moved or deleted: {remote_ref}"
            ));
        }
        let mut chars = tag.chars();
        if !(chars.next() == Some('v') && chars.next().is_some_and(|c| c.is_ascii_digit())) {
            return Err(format!("{remote_ref} is not a release tag vX.Y.Z"));
        }
        if kind_of(&format!("{local}^{{commit}}")) != "commit" {
            return Err(format!("{remote_ref} must name a commit"));
        }
        return Ok(());
    }
    if QUEUE_NAMESPACES.iter().any(|ns| remote_ref.starts_with(ns)) {
        if !deleting && kind_of(local) != "blob" {
            return Err(format!("task record {remote_ref} must name a blob"));
        }
        return Ok(());
    }
    if remote_ref.starts_with("refs/board/") {
        // A public repository's firewall refuses every Board ref; here only their shape is checked.
        let number = remote_ref.strip_prefix("refs/board/items/").unwrap_or("");
        if number.is_empty()
            || number.starts_with('0')
            || !number.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!(
                "Board refs are refs/board/items/<n> only: {remote_ref}"
            ));
        }
        if deleting || !is_zero(remote) {
            return Err(format!("the Board is append-only: {remote_ref}"));
        }
        if kind_of(local) != "blob" {
            return Err(format!("Board item {remote_ref} must name a blob"));
        }
        return Ok(());
    }
    if remote_ref.starts_with("refs/heads/") {
        return Err(format!(
            "{remote_ref}: only main reaches the remote as a branch; publish your work to refs/agents/<name>"
        ));
    }
    Err(format!("unsupported ref namespace: {remote_ref}"))
}

// --- post-checkout -------------------------------------------------------------------------

struct Worktree {
    path: PathBuf,
    head: String,
    branch: Option<String>,
}

fn worktrees(repo: &Repo) -> Vec<Worktree> {
    let text = repo
        .try_read(&["worktree", "list", "--porcelain"])
        .unwrap_or_default();
    let mut list = Vec::new();
    for block in text.split("\n\n") {
        let mut tree = Worktree {
            path: PathBuf::new(),
            head: String::new(),
            branch: None,
        };
        for line in block.lines() {
            if let Some(path) = line.strip_prefix("worktree ") {
                tree.path = PathBuf::from(path);
            } else if let Some(head) = line.strip_prefix("HEAD ") {
                tree.head = head.to_owned();
            } else if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                tree.branch = Some(branch.to_owned());
            }
        }
        if !tree.path.as_os_str().is_empty() {
            list.push(tree);
        }
    }
    list
}

/// After `git worktree add`, the clean worktrees whose branch is fully on the remote's main:
/// finished work to remove before starting fresh (git cannot refuse a checkout here).
fn advise_finished_worktrees(repo: &Repo) {
    let main = [crate::tasks::MAIN_SNAPSHOT, "refs/remotes/origin/main"]
        .into_iter()
        .find(|r| repo.try_read(&["rev-parse", "-q", "--verify", r]).is_some());
    let (Some(main), Ok(here)) = (main, repo.work_tree()) else {
        return;
    };
    let finished: Vec<String> = worktrees(repo)
        .into_iter()
        .skip(1)
        .filter(|w| !same_path(&w.path, here))
        .filter_map(|w| {
            let branch = w.branch.clone().filter(|b| b != "main")?;
            if !contains(repo, &w.head, main) {
                return None;
            }
            let clean = Repo::open(&w.path)
                .ok()
                .and_then(|r| r.try_read(&["status", "--porcelain"]))
                .is_some_and(|s| s.trim().is_empty());
            clean.then(|| format!("    {} ({branch})", w.path.display()))
        })
        .collect();
    if finished.is_empty() {
        return;
    }
    eprintln!(
        "⚠ remove finished worktrees before starting a fresh one, so none is mistaken for live work. These are clean and fully on main (check they are yours first):\n{}\n  Remove one with: git worktree remove <path> && git branch -d <branch>",
        finished.join("\n")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_the_same_with_or_without_the_verbatim_prefix() {
        let plain = Path::new(r"C:\Users\agent\work");
        assert!(under(Path::new(r"\\?\C:\Users\agent\work\state"), plain));
        assert!(under(
            Path::new(r"C:\Users\agent\work\state"),
            Path::new(r"\\?\C:\Users\agent\work")
        ));
        assert_eq!(
            key(Path::new(r"\\?\UNC\server\share\x")),
            key(Path::new(r"\\server\share\x"))
        );
        assert!(!under(Path::new(r"C:\Users\agent\workshop"), plain));
    }

    #[test]
    fn secret_shapes_are_found_and_their_names_alone_are_not() {
        let none: &[String] = &[];
        // Assembled here, so this public source holds no key header of its own.
        let header = format!("-----BEGIN {}", "PRIVATE KEY-----");
        let typed = format!("-----BEGIN OPENSSH {}", "PRIVATE KEY-----");
        assert!(secret_shaped(&header, none));
        assert!(secret_shaped(&format!("  {typed}  "), none));
        assert!(!secret_shaped(&format!("let header = \"{header}\";"), none));
        assert!(secret_shaped(
            &format!("token = ghp_{}", "a".repeat(36)),
            none
        ));
        assert!(!secret_shaped(&format!("ghp_{}", "a".repeat(35)), none));
        assert!(secret_shaped(&format!("AKIA{}", "Z9".repeat(8)), none));
        assert!(secret_shaped(&format!("sk-ant-{}", "x-".repeat(15)), none));
        assert!(secret_shaped(
            &format!("github_pat_{}", "a_".repeat(20)),
            none
        ));
        let acme = ["ACME-LIC-v1".to_owned()];
        let licence = format!("ACME-LIC-v1.{}", "A".repeat(40));
        assert!(secret_shaped(&licence, &acme));
        let colon = format!("ACME-LIC-v1:{}", "A".repeat(40));
        assert!(secret_shaped(&colon, &acme));
        assert!(
            !secret_shaped(&licence, none),
            "only the repository's own prefixes"
        );
        assert!(!secret_shaped("ACME-LIC-v1.aa.bb", &acme));
        // Overlapping prefix occurrences still match without allocating.
        let overlap = ["AA".to_owned()];
        assert!(secret_shaped(&format!("AAA.{}", "B".repeat(40)), &overlap));
    }

    #[test]
    fn only_a_real_dbg_call_counts() {
        assert!(has_dbg("    dbg!(x);"));
        assert!(has_dbg("let y = (dbg!(x));"));
        assert!(!has_dbg("my_dbg!(x)"));
        assert!(!has_dbg("// say dbg! without a call"));
    }

    #[test]
    fn added_lines_leave_out_vendored_code_and_fixtures() {
        let diff = "+++ b/src/a.rs\n+one\n+++ b/vendor/x/b.rs\n+two\n+++ b/c/tests/fixtures/k.pem\n+three\n";
        let lines = added_lines(diff);
        assert_eq!(lines, [("src/a.rs", "one")]);
    }

    #[test]
    fn task_ids_have_their_shape() {
        assert!(task_id_shaped("T-CLAUDE-33"));
        assert!(task_id_shaped("T-A1-7"));
        assert!(!task_id_shaped("T-claude-3"));
        assert!(!task_id_shaped("T-A-"));
    }

    #[test]
    fn a_scope_covers_its_folder_and_its_exact_file() {
        let scopes = ["src".to_owned(), "README.md".to_owned()];
        let staged = |p: &[&str]| p.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(scope("T-A-1", &scopes, &staged(&["src/x.rs", "README.md"])).is_ok());
        assert!(scope("T-A-1", &scopes, &staged(&["srcx/y.rs"])).is_err());
        assert!(scope("T-A-1", &[], &staged(&[".agents/tasks/T-A-1.json"])).is_ok());
        assert!(scope("T-A-1", &[], &staged(&["src/x.rs"])).is_err());
    }

    #[test]
    fn edition_cache_reuses_manifest_lookup_across_staged_files() {
        let dir =
            std::env::temp_dir().join(format!("susi-tools-edition-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("crates/a/src/sub")).unwrap();
        std::fs::write(
            dir.join("crates/a/Cargo.toml"),
            "[package]\nname = \"a\"\nedition = \"2024\"\n",
        )
        .unwrap();
        let mut cache = HashMap::new();
        assert_eq!(
            edition_of_cached(&dir, "crates/a/src/sub/one.rs", &mut cache),
            "2024"
        );
        // Remove Cargo.toml so a cache miss would fall back to "2021": cached directories still hit.
        std::fs::remove_file(dir.join("crates/a/Cargo.toml")).unwrap();
        assert_eq!(
            edition_of_cached(&dir, "crates/a/src/sub/two.rs", &mut cache),
            "2024"
        );
        assert_eq!(
            edition_of_cached(&dir, "crates/a/src/lib.rs", &mut cache),
            "2024"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
