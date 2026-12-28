// SPDX-License-Identifier: Apache-2.0
//! Land: a company host gates the work agents shipped for landing and fast-forwards `main` (the
//! CEO, 2026-11-24: "Company host lands it"). A cloud agent's machine had 4 cores and took 37.6 s
//! for Susi's gates, against 6.6 s on a company host, so its `ship` pushes to
//! `refs/agents/<agent>` (`ship::landing_mode`) and a host runs this, in a clone of its own:
//!
//! - each agent ref ahead of `main` is checked out in the clone's own worktree and its gates run
//!   (`gates::run`, side by side); passing, it is pushed as `main`, a fast-forward, through the
//!   clone's own hooks;
//! - one whose gates fail, or that `main` has moved past, is left where it is, and its agent is
//!   told on the Board, once for each commit;
//! - one run at a time (a lock in the clone's Git folder), so a timer may start it every minute.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::gates;
use crate::git::Repo;

/// Where the fetched refs are kept in the lander's clone.
const MAIN: &str = "refs/susi-tools/land/main";
const AGENTS: &str = "refs/susi-tools/land/agents/";

/// What happened to one agent ref's commit.
pub enum Outcome {
    Landed {
        agent_ref: String,
        tip: String,
        tasks: Vec<String>,
        seconds: f64,
    },
    Failed {
        agent_ref: String,
        tip: String,
        failed: Vec<(String, String)>,
        seconds: f64,
    },
    Behind {
        agent_ref: String,
        tip: String,
        main: String,
    },
}

impl Outcome {
    /// The agent the ref belongs to.
    pub fn agent(&self) -> &str {
        let agent_ref = match self {
            Outcome::Landed { agent_ref, .. }
            | Outcome::Failed { agent_ref, .. }
            | Outcome::Behind { agent_ref, .. } => agent_ref,
        };
        agent_ref.strip_prefix("refs/agents/").unwrap_or(agent_ref)
    }
}

/// The lock: one run at a time; a lock older than an hour is a run that died, and is taken over.
struct Lock(PathBuf);

impl Lock {
    fn take(git_dir: &Path) -> Result<Option<Lock>, String> {
        let path = git_dir.join("susi-land.lock");
        let stale = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 3600);
        if stale {
            let _ = std::fs::remove_file(&path);
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => Ok(Some(Lock(path))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What this lander has already reported on the Board for each `(agent_ref, tip)` so unchanged
/// stale refs never spam the Board every minute.
///
/// Line format (append-only):
/// - current: `<agent_ref> <tip> <word>` where `<word>` is `landed`, `behind`, `failed`,
///   `speed`, `push`, or `host`;
/// - legacy: `<tip> <word>` (only `behind` is honored from legacy lines so any commit refused
///   before per-kind tracking for host speed alone is still re-judged once).
#[derive(Default)]
struct DoneLedger {
    behind: HashSet<(String, String)>,
    legacy_behind: HashSet<String>,
    failed: HashSet<(String, String)>,
    retry_told: HashSet<(String, String)>,
}

impl DoneLedger {
    fn parse(text: &str) -> Self {
        let mut ledger = Self::default();
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.as_slice() {
                [agent_ref, tip, "behind"] => {
                    ledger
                        .behind
                        .insert(((*agent_ref).to_owned(), (*tip).to_owned()));
                }
                [agent_ref, tip, "failed"] => {
                    ledger
                        .failed
                        .insert(((*agent_ref).to_owned(), (*tip).to_owned()));
                }
                [agent_ref, tip, "speed" | "push" | "host"] => {
                    ledger
                        .retry_told
                        .insert(((*agent_ref).to_owned(), (*tip).to_owned()));
                }
                [tip, "behind"] => {
                    ledger.legacy_behind.insert((*tip).to_owned());
                }
                _ => {}
            }
        }
        ledger
    }

    fn skip_behind(&self, agent_ref: &str, tip: &str) -> bool {
        let key = (agent_ref.to_owned(), tip.to_owned());
        self.behind.contains(&key) || self.failed.contains(&key) || self.legacy_behind.contains(tip)
    }

    fn skip_failed(&self, agent_ref: &str, tip: &str) -> bool {
        self.failed
            .contains(&(agent_ref.to_owned(), tip.to_owned()))
    }

    fn already_told_retry(&self, agent_ref: &str, tip: &str) -> bool {
        self.retry_told
            .contains(&(agent_ref.to_owned(), tip.to_owned()))
    }
}

fn is_transient_host_failure(failures: &[(String, String)]) -> bool {
    failures.iter().any(|(_, detail)| {
        let lower = detail.to_ascii_lowercase();
        lower.contains("no space left on device")
            || lower.contains("(os error 28)")
            || lower.contains("there is not enough space on the disk")
            || lower.contains("cannot allocate memory")
            || lower.contains("(os error 12)")
    })
}

fn record_done(path: &Path, agent_ref: &str, tip: &str, word: &str) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    std::io::Write::write_all(&mut file, format!("{agent_ref} {tip} {word}\n").as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Lands what is waiting in `remote`'s agent refs; `None` when another run holds the lock.
pub fn land(repo: &Repo, remote: &str, targets: &[String]) -> Result<Option<Vec<Outcome>>, String> {
    let git_dir = repo.git_dir().to_path_buf();
    let Some(_lock) = Lock::take(&git_dir)? else {
        return Ok(None);
    };
    repo.read(&[
        "fetch",
        "--quiet",
        "--prune",
        remote,
        &format!("+refs/heads/main:{MAIN}"),
        &format!("+refs/agents/*:{AGENTS}*"),
    ])?;
    let mut main = repo.read(&["rev-parse", MAIN])?.trim().to_owned();
    let listing = repo.read(&["for-each-ref", "--format=%(objectname) %(refname)", AGENTS])?;
    let done_path = git_dir.join("susi-land-done");
    let mut done = DoneLedger::parse(&std::fs::read_to_string(&done_path).unwrap_or_default());
    let mut outcomes = Vec::new();
    for line in listing.lines() {
        let Some((tip, name)) = line.trim().split_once(' ') else {
            continue;
        };
        let agent_ref = format!("refs/agents/{}", name.trim_start_matches(AGENTS));
        let tip = tip.to_owned();
        let ancestor = |a: &str, b: &str| {
            repo.try_read(&["merge-base", "--is-ancestor", a, b])
                .is_some()
        };
        // Already on main: nothing to do.
        if tip == main || ancestor(&tip, &main) {
            continue;
        }
        // Main moved past `tip`: a forward-only `main` can never fast-forward to `tip` without a
        // new commit pushed to `agent_ref`. Tell the agent once per `(agent_ref, tip)` and stop.
        if !ancestor(&main, &tip) {
            if done.skip_behind(&agent_ref, &tip) {
                continue;
            }
            record_done(&done_path, &agent_ref, &tip, "behind")?;
            done.behind.insert((agent_ref.clone(), tip.clone()));
            outcomes.push(Outcome::Behind {
                agent_ref,
                tip,
                main: main.clone(),
            });
            continue;
        }
        // A functional gate failure on this unchanged `(agent_ref, tip)` was already told once;
        // wait for a new commit. A host-side speed-only refusal (`speed`), transient push error
        // (`push`), or host resource exhaustion (`host`, e.g. ENOSPC/ENOMEM) is still re-judged
        // so a raised line, quieter host, or reclaimed disk lands it, while suppressing duplicate
        // Board posts if it still refuses.
        if done.skip_failed(&agent_ref, &tip) {
            continue;
        }
        let work = checkout(repo, &git_dir, &tip)?;
        let (gated, _first) = gates::run_warm(&work, targets)?;
        if gated.passed() {
            let tasks = crate::ship::trailers(repo, &format!("{main}..{tip}"))?;
            match repo.read(&["push", "--quiet", remote, &format!("{tip}:refs/heads/main")]) {
                Ok(_) => {
                    main.clone_from(&tip);
                    record_done(&done_path, &agent_ref, &tip, "landed")?;
                    outcomes.push(Outcome::Landed {
                        agent_ref,
                        tip,
                        tasks,
                        seconds: gated.seconds,
                    });
                }
                // Main moved on while the gates ran, or a hook refused: try again next run.
                Err(why) if why.contains("rejected") || why.contains("non-fast-forward") => {
                    continue;
                }
                Err(why) => {
                    if done.already_told_retry(&agent_ref, &tip) {
                        continue;
                    }
                    record_done(&done_path, &agent_ref, &tip, "push")?;
                    done.retry_told.insert((agent_ref.clone(), tip.clone()));
                    outcomes.push(Outcome::Failed {
                        agent_ref,
                        tip,
                        failed: vec![("push".to_owned(), why)],
                        seconds: gated.seconds,
                    });
                }
            }
        } else if gated.gates_ok() && !gated.within_line() {
            // Every functional gate passed; only the warm clock was over the line (T-DEEPSEEK-5).
            // Re-judge on future runs, but tell the agent on the Board at most once for this tip.
            if done.already_told_retry(&agent_ref, &tip) {
                continue;
            }
            record_done(&done_path, &agent_ref, &tip, "speed")?;
            done.retry_told.insert((agent_ref.clone(), tip.clone()));
            outcomes.push(Outcome::Failed {
                agent_ref,
                tip,
                failed: gated.failures(),
                seconds: gated.seconds,
            });
        } else {
            let failures = gated.failures();
            if is_transient_host_failure(&failures) {
                // Host disk/memory exhaustion (e.g. ENOSPC on a cloud lander) is not a functional
                // defect in the cloud agent's commit: tell the Board once and keep re-judging once
                // the host frees space.
                if done.already_told_retry(&agent_ref, &tip) {
                    continue;
                }
                let _ = record_done(&done_path, &agent_ref, &tip, "host");
                done.retry_told.insert((agent_ref.clone(), tip.clone()));
                outcomes.push(Outcome::Failed {
                    agent_ref,
                    tip,
                    failed: failures,
                    seconds: gated.seconds,
                });
            } else {
                // Functional gate failure: tell the agent once for this `(agent_ref, tip)`.
                record_done(&done_path, &agent_ref, &tip, "failed")?;
                done.failed.insert((agent_ref.clone(), tip.clone()));
                outcomes.push(Outcome::Failed {
                    agent_ref,
                    tip,
                    failed: failures,
                    seconds: gated.seconds,
                });
            }
        }
    }
    Ok(Some(outcomes))
}

/// The lander's own worktree, at `tip`, clean.
fn checkout(repo: &Repo, git_dir: &Path, tip: &str) -> Result<PathBuf, String> {
    let work = git_dir.join("susi-land-work");
    if work.join(".git").exists() {
        let at = Repo::open(&work)?;
        at.read(&["checkout", "--quiet", "--detach", "--force", tip])?;
        at.read(&["clean", "-fdq"])?;
    } else {
        let _ = repo.read(&["worktree", "prune"]);
        repo.read(&[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            &work.to_string_lossy(),
            tip,
        ])?;
    }
    Ok(work)
}

#[cfg(test)]
mod tests {
    use super::{is_transient_host_failure, DoneLedger};

    #[test]
    fn done_ledger_deduplicates_per_agent_and_oid_and_honors_legacy_behind() {
        let text = "\
            1111111111111111111111111111111111111111 behind\n\
            2222222222222222222222222222222222222222 failed\n\
            refs/agents/alpha 3333333333333333333333333333333333333333 behind\n\
            refs/agents/alpha 4444444444444444444444444444444444444444 failed\n\
            refs/agents/alpha 5555555555555555555555555555555555555555 speed\n\
            refs/agents/alpha 6666666666666666666666666666666666666666 host\n";
        let ledger = DoneLedger::parse(text);

        // Legacy 2-column `behind` suppresses stale refs immediately on upgrade.
        assert!(ledger.skip_behind(
            "refs/agents/any",
            "1111111111111111111111111111111111111111"
        ));
        // Legacy 2-column `failed` does not permanently strand old speed-refused tips.
        assert!(!ledger.skip_failed(
            "refs/agents/any",
            "2222222222222222222222222222222222222222"
        ));

        // 3-column `behind` suppresses the same `(agent_ref, tip)` only, not another agent or new OID.
        assert!(ledger.skip_behind(
            "refs/agents/alpha",
            "3333333333333333333333333333333333333333"
        ));
        assert!(!ledger.skip_behind(
            "refs/agents/beta",
            "3333333333333333333333333333333333333333"
        ));
        assert!(!ledger.skip_behind(
            "refs/agents/alpha",
            "9999999999999999999999999999999999999999"
        ));

        // 3-column `failed` suppresses both repeat gate runs and a follow-up `behind` post for that tip.
        assert!(ledger.skip_failed(
            "refs/agents/alpha",
            "4444444444444444444444444444444444444444"
        ));
        assert!(ledger.skip_behind(
            "refs/agents/alpha",
            "4444444444444444444444444444444444444444"
        ));
        assert!(!ledger.skip_failed(
            "refs/agents/beta",
            "4444444444444444444444444444444444444444"
        ));

        // 3-column `speed` keeps re-judging (`skip_failed` is false), suppresses duplicate speed
        // posts (`already_told_retry` is true), and still reports once if `main` later moves past it.
        assert!(!ledger.skip_failed(
            "refs/agents/alpha",
            "5555555555555555555555555555555555555555"
        ));
        assert!(ledger.already_told_retry(
            "refs/agents/alpha",
            "5555555555555555555555555555555555555555"
        ));
        assert!(!ledger.skip_behind(
            "refs/agents/alpha",
            "5555555555555555555555555555555555555555"
        ));

        // 3-column `host` behaves like `speed`: re-judges once the host recovers without spamming.
        assert!(!ledger.skip_failed(
            "refs/agents/alpha",
            "6666666666666666666666666666666666666666"
        ));
        assert!(ledger.already_told_retry(
            "refs/agents/alpha",
            "6666666666666666666666666666666666666666"
        ));
        assert!(!ledger.skip_behind(
            "refs/agents/alpha",
            "6666666666666666666666666666666666666666"
        ));
    }

    #[test]
    fn transient_host_failure_detects_os_disk_and_memory_exhaustion_only() {
        assert!(is_transient_host_failure(&[(
            "tests".to_owned(),
            "error: failed to write file: No space left on device (os error 28)".to_owned(),
        )]));
        assert!(is_transient_host_failure(&[(
            "clippy".to_owned(),
            "fatal: Cannot allocate memory (os error 12)".to_owned(),
        )]));
        assert!(is_transient_host_failure(&[(
            "tests".to_owned(),
            "There is not enough space on the disk.".to_owned(),
        )]));
        assert!(!is_transient_host_failure(&[(
            "tests".to_owned(),
            "test scaleway_enospc_fallback ... FAILED".to_owned(),
        )]));
    }
}
