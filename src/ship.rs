// SPDX-License-Identifier: Apache-2.0
//! Ship: publish a checkout's committed work to the remote's `main` as a fast-forward, then say
//! so on the Board. Nothing is forced, merged or rewritten here: a `main` that has moved on is
//! merged by the agent, who resolves what the merge needs, and then ships again.
//!
//! In a clone set for landing (`git config susi.land host`: a cloud agent's, whose machine is too
//! small for the gates inside the warm line) the same work goes to `refs/agents/<agent>`
//! instead, for a company host to gate and land (`land`, the CEO, 2026-11-24: "Company host
//! lands it").

use crate::git::Repo;
use std::path::Path;
use std::process::{Command, Stdio};

pub enum Shipped {
    Nothing(String),
    FastForward {
        from: String,
        to: String,
        tasks: Vec<String>,
    },
    /// Pushed to `refs/agents/<agent>` for a company host to land.
    ForLanding {
        main: String,
        to: String,
        agent_ref: String,
        tasks: Vec<String>,
        commits: u64,
        wake: Option<String>,
    },
}

/// Status of an agent's `refs/agents/<agent>` queue on `remote` relative to `main_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueuedStatus {
    /// No ref on `remote`, or already on `main_ref`.
    None,
    /// `refs/agents/<agent>` is ahead of `main_ref`, waiting for a host to gate and land.
    Queued {
        agent_ref: String,
        tip: String,
        commits: Option<u64>,
    },
    /// `refs/agents/<agent>` diverged from `main_ref` (needs merge and re-ship).
    Behind { agent_ref: String, tip: String },
}

/// Whether this clone ships for landing (`git config susi.land host`).
pub fn landing_mode(repo: &Repo) -> bool {
    repo.try_read(&["config", "--get", "susi.land"])
        .is_some_and(|v| v.trim() == "host")
}

/// Optional wake command configured via `git config susi.landWake`.
pub fn land_wake_command(repo: &Repo) -> Option<String> {
    repo.try_read(&["config", "--get", "susi.landWake"])
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Spawn `git config susi.landWake` detached (stdin/stdout/stderr null, non-blocking) so cloud
/// ships can wake an idle lander without slowing down `ship` or gates.
pub fn spawn_land_wake(repo: &Repo) -> Option<String> {
    let raw = land_wake_command(repo)?;
    let (program, args) = if Path::new(&raw).is_file() {
        (raw.clone(), Vec::new())
    } else {
        match crate::tasks::words(&raw) {
            Ok(parts) if !parts.is_empty() => (parts[0].clone(), parts[1..].to_vec()),
            Ok(_) => return None,
            Err(why) => {
                eprintln!("susi-tools: invalid susi.landWake `{raw}` ({why}); lander wake skipped");
                return None;
            }
        }
    };
    let dir = repo.work_tree().unwrap_or_else(|_| repo.git_dir());
    match Command::new(&program)
        .args(&args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => {
            drop(child);
            Some(raw)
        }
        Err(why) => {
            eprintln!("susi-tools: lander wake `{raw}` did not start ({why}); work stays queued");
            None
        }
    }
}

/// Inspect `remote`'s `refs/agents/<agent>` against `main_ref` without modifying branches or
/// `refs/remotes/*`.
pub fn queued_status(
    repo: &Repo,
    remote: &str,
    agent: &str,
    main_ref: &str,
) -> Result<QueuedStatus, String> {
    let agent_ref = agent_ref(agent)?;
    let refs = repo.remote_refs(remote, &[&agent_ref])?;
    let Some((_, tip)) = refs.into_iter().find(|(name, _)| name == &agent_ref) else {
        return Ok(QueuedStatus::None);
    };
    let main_oid = repo.read(&["rev-parse", main_ref])?.trim().to_owned();
    if tip == main_oid {
        return Ok(QueuedStatus::None);
    }
    let has_commit = |oid: &str| {
        repo.try_read(&["cat-file", "-e", &format!("{oid}^{{commit}}")])
            .is_some()
    };
    if !has_commit(&tip) {
        let name = agent_ref.strip_prefix("refs/agents/").unwrap_or(&agent_ref);
        let spec = format!("+{agent_ref}:refs/susi-tools/remote/agents/{name}");
        let _ = repo.fetch_once(&["--no-tags", "--refmap=", remote, &spec]);
    }
    if !has_commit(&tip) {
        return Ok(QueuedStatus::Queued {
            agent_ref,
            tip,
            commits: None,
        });
    }
    if repo
        .try_read(&["merge-base", "--is-ancestor", &tip, &main_oid])
        .is_some()
    {
        return Ok(QueuedStatus::None);
    }
    if repo
        .try_read(&["merge-base", "--is-ancestor", &main_oid, &tip])
        .is_some()
    {
        let commits = repo
            .try_read(&["rev-list", "--count", &format!("{main_oid}..{tip}")])
            .and_then(|s| s.trim().parse::<u64>().ok());
        return Ok(QueuedStatus::Queued {
            agent_ref,
            tip,
            commits,
        });
    }
    Ok(QueuedStatus::Behind { agent_ref, tip })
}

/// The ref an agent's work waits in for landing: `refs/agents/<agent>`, one segment.
pub fn agent_ref(agent: &str) -> Result<String, String> {
    let name = crate::agent::normalize(agent)?;
    Ok(format!("refs/agents/{name}"))
}

pub fn ship(repo: &Repo, remote: &str, agent: &str) -> Result<Shipped, String> {
    repo.work_tree()?;
    let dirty = repo.read(&["status", "--porcelain", "--untracked-files=no"])?;
    if !dirty.trim().is_empty() {
        return Err("commit or set aside your changes first: only committed work ships".into());
    }
    let main = crate::tasks::fetch_main(repo, remote)?;
    // HEAD and the remote's main from one `rev-parse`, and where they meet from one `merge-base`:
    // HEAD already on main, a fast-forward, or main moved on.
    let ids = repo.read(&["rev-parse", "HEAD", &main])?;
    let mut ids = ids.lines().map(str::trim);
    let (Some(head), Some(tip)) = (ids.next(), ids.next()) else {
        return Err("git rev-parse did not name HEAD and main".into());
    };
    let (head, tip) = (head.to_owned(), tip.to_owned());
    let base = repo.read(&["merge-base", &head, &tip]).unwrap_or_default();
    let base = base.trim();
    if base == head {
        return Ok(Shipped::Nothing(tip));
    }
    if base != tip {
        return Err(format!(
            "{remote}'s main has moved on: run `git merge {main}` (resolve, commit), then ship again"
        ));
    }
    let tasks = trailers(repo, &format!("{tip}..{head}"))?;
    if landing_mode(repo) {
        let agent_ref = agent_ref(agent)?;
        let commits = repo
            .try_read(&["rev-list", "--count", &format!("{tip}..{head}")])
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(1);
        repo.read(&[
            "push",
            "--quiet",
            "--",
            remote,
            &format!("{head}:{agent_ref}"),
        ])?;
        let wake = spawn_land_wake(repo);
        return Ok(Shipped::ForLanding {
            main: tip,
            to: head,
            agent_ref,
            tasks,
            commits,
            wake,
        });
    }
    require_gates_receipt(repo, &tip, &head)?;
    repo.read(&[
        "push",
        "--quiet",
        "--",
        remote,
        &format!("{head}:refs/heads/main"),
    ])?;
    repo.read(&["update-ref", crate::tasks::MAIN_SNAPSHOT, &head])?;
    Ok(Shipped::FastForward {
        from: tip,
        to: head,
        tasks,
    })
}

/// Direct ships to `main` on a Cargo repository must hold a passing under-the-line `susi-tools gates`
/// receipt on `head`'s tree, except pure `.agents/tasks/*` queue commits (`tasks add`, `start`,
/// `close`, `finish`).
fn require_gates_receipt(repo: &Repo, tip: &str, head: &str) -> Result<(), String> {
    if repo
        .try_read(&["cat-file", "-e", &format!("{head}:Cargo.toml")])
        .is_none()
    {
        return Ok(());
    }
    let changed = repo.read(&[
        "diff",
        "--name-only",
        "--no-renames",
        &format!("{tip}..{head}"),
    ])?;
    if !changed
        .lines()
        .map(str::trim)
        .any(|p| !p.is_empty() && !p.starts_with(".agents/tasks/"))
    {
        return Ok(());
    }
    let tree = repo
        .read(&["rev-parse", &format!("{head}^{{tree}}")])?
        .trim()
        .to_owned();
    if crate::gates::has_passed_tree(repo, &tree) {
        return Ok(());
    }
    Err(format!(
        "refused: {} has no passing `susi-tools gates` run within the {:.1}-second line (non-negotiable). Run `susi-tools gates` first, or set `git config susi.land host` when a company host lander is up",
        &head[..head.len().min(12)],
        crate::speed::line_seconds()
    ))
}

/// The `Task:` trailers of the commits in `range`, in order, once each.
pub fn trailers(repo: &Repo, range: &str) -> Result<Vec<String>, String> {
    let text = repo.read(&[
        "log",
        "--reverse",
        "--format=%(trailers:key=Task,valueonly)",
        range,
    ])?;
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !out.iter().any(|t| t == line) {
            out.push(line.to_owned());
        }
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    #[cfg(unix)]
    use std::time::{Duration, Instant};

    pub(crate) struct TempRepos {
        pub(crate) root: PathBuf,
    }

    impl TempRepos {
        pub(crate) fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("susi-ship-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        pub(crate) fn git(&self, dir: &Path, args: &[&str]) -> String {
            let out = crate::git_program::command()
                .current_dir(dir)
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        pub(crate) fn setup(&self) -> (Repo, Repo) {
            let bare_dir = self.root.join("origin.git");
            let work_dir = self.root.join("work");
            self.git(
                &self.root,
                &["init", "-q", "--bare", "-b", "main", "origin.git"],
            );
            self.git(&self.root, &["init", "-q", "-b", "main", "work"]);
            self.git(
                &work_dir,
                &["remote", "add", "origin", bare_dir.to_str().unwrap()],
            );
            std::fs::write(work_dir.join("README.md"), "base\n").unwrap();
            self.git(&work_dir, &["add", "README.md"]);
            self.git(&work_dir, &["commit", "-q", "-m", "init"]);
            self.git(&work_dir, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
            (
                Repo::open(&bare_dir).unwrap(),
                Repo::open(&work_dir).unwrap(),
            )
        }
    }

    impl Drop for TempRepos {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn agent_ref_normalizes_supported_agent_names() {
        assert_eq!(agent_ref("Antigravity").unwrap(), "refs/agents/antigravity");
        assert_eq!(agent_ref("agy").unwrap(), "refs/agents/antigravity");
        assert_eq!(agent_ref("Cursor").unwrap(), "refs/agents/cursor");
        assert_eq!(agent_ref("Grok").unwrap(), "refs/agents/grok");
        assert_eq!(agent_ref("Gemini").unwrap(), "refs/agents/gemini");
        assert_eq!(agent_ref("Claude").unwrap(), "refs/agents/claude");
        assert_eq!(agent_ref("Codex").unwrap(), "refs/agents/codex");
        assert_eq!(
            agent_ref("cloud-antigravity-demo1").unwrap(),
            "refs/agents/cloud-antigravity-demo1"
        );
        assert!(agent_ref("lead").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn for_landing_tracks_queued_status_and_spawns_land_wake_detached() {
        let fx = TempRepos::new("wake");
        let (bare, work) = fx.setup();
        let work_dir = work.work_tree().unwrap();

        let marker = fx.root.join("wake.ran");
        let script = fx.root.join("wake.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf 'woken\\n' > \"{}\"\nsleep 2\n",
                marker.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fx.git(work_dir, &["config", "susi.land", "host"]);
        fx.git(
            work_dir,
            &["config", "susi.landWake", script.to_str().unwrap()],
        );
        std::fs::write(work_dir.join("work.txt"), "queued\n").unwrap();
        fx.git(work_dir, &["add", "work.txt"]);
        fx.git(work_dir, &["commit", "-q", "-m", "feat: queued work"]);

        let main_ref = crate::tasks::fetch_main(&work, "origin").unwrap();
        assert_eq!(
            queued_status(&work, "origin", "cloud-antigravity-1", &main_ref).unwrap(),
            QueuedStatus::None
        );

        let started = Instant::now();
        let shipped = ship(&work, "origin", "cloud-antigravity-1").unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "ship blocked on susi.landWake for {elapsed:?}"
        );

        let expected_tip = fx.git(work_dir, &["rev-parse", "HEAD"]);
        match shipped {
            Shipped::ForLanding {
                agent_ref,
                to,
                commits,
                wake,
                ..
            } => {
                assert_eq!(agent_ref, "refs/agents/cloud-antigravity-1");
                assert_eq!(to, expected_tip);
                assert_eq!(commits, 1);
                assert_eq!(wake.as_deref(), script.to_str());
            }
            _ => panic!("expected ForLanding"),
        }

        // Detached script must create the marker promptly without blocking `ship`.
        let mut seen = false;
        for _ in 0..40 {
            if marker.is_file() {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(seen, "detached susi.landWake script did not run");

        assert_eq!(
            queued_status(&work, "origin", "cloud-antigravity-1", &main_ref).unwrap(),
            QueuedStatus::Queued {
                agent_ref: "refs/agents/cloud-antigravity-1".into(),
                tip: expected_tip.clone(),
                commits: Some(1),
            }
        );

        // If main advances elsewhere (diverging from the queued ref), status reports Behind.
        let other = fx.root.join("other");
        fx.git(
            &fx.root,
            &[
                "clone",
                "-q",
                bare.git_dir().to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        std::fs::write(other.join("other.txt"), "main moved\n").unwrap();
        fx.git(&other, &["add", "other.txt"]);
        fx.git(&other, &["commit", "-q", "-m", "main moved"]);
        fx.git(&other, &["push", "-q", "origin", "HEAD:refs/heads/main"]);

        // Refresh `MAIN_SNAPSHOT` as `workflow_check` does.
        work.read(&[
            "fetch",
            "--quiet",
            "--no-tags",
            "--refmap=",
            "origin",
            &format!("+refs/heads/main:{main_ref}"),
        ])
        .unwrap();
        assert_eq!(
            queued_status(&work, "origin", "cloud-antigravity-1", &main_ref).unwrap(),
            QueuedStatus::Behind {
                agent_ref: "refs/agents/cloud-antigravity-1".into(),
                tip: expected_tip,
            }
        );
    }
}
