// SPDX-License-Identifier: Apache-2.0
//! Backups after a ship. A clone may name backup repositories (`git config --add susi.backup
//! <url>`); once `ship` has landed `main` on the remote, a detached `susi-tools backup-push`
//! fetches the records from the remote and pushes `main`, release tags and the records to each
//! backup, never forced. The backups stay current from whichever machine ships, with no machine
//! kept on to copy them and no agent waiting on them (2026-11-23: "remove the laptop dependency
//! completely"). Each backup's outcome is a line of `<git dir>/susi-backup.log`.

use crate::git::Repo;
use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Stdio};

/// Maximum `refs/board/*` refs sent in a single `git push` (keeps Windows argv well under 32 KB
/// and avoids GitHub hanging up on tens of thousands of refs in one push).
const BOARD_PUSH_CHUNK: usize = 200;

/// Returns `ref:ref` specs for local `refs/board/*` entries absent from `remote`, never forcing
/// or overwriting remote refs that already exist.
fn missing_board_specs(local: &[(String, String)], remote: &[(String, String)]) -> Vec<String> {
    let present: HashSet<&str> = remote.iter().map(|(name, _)| name.as_str()).collect();
    let mut specs: Vec<String> = local
        .iter()
        .filter(|(name, _)| name.starts_with("refs/board/") && !present.contains(name.as_str()))
        .map(|(name, _)| format!("{name}:{name}"))
        .collect();
    specs.sort();
    specs
}

/// What a backup carries besides `main`: release tags, agents' published work, the Board and
/// the finished task records. Claims are leases, mutable by design, and never copied.
const CARRIED: [&str; 5] = [
    "refs/tags/*:refs/tags/*",
    "refs/agents/*:refs/agents/*",
    "refs/board/*:refs/board/*",
    "refs/closed/*:refs/closed/*",
    "refs/abandoned/*:refs/abandoned/*",
];

/// What a public repository's backups carry besides `main`: nothing. Its contract publishes only
/// `main` and signed release tags, never an unsigned one, and a signed tag is published by hand;
/// a clone also holds old snapshot tags that are no release, which the push guard refuses.
const CARRIED_PUBLIC: [&str; 0] = [];

/// What `repo`'s backups carry besides `main`.
fn carried(public: bool) -> &'static [&'static str] {
    if public {
        &CARRIED_PUBLIC
    } else {
        &CARRIED
    }
}

/// The backup URLs this clone names.
pub fn urls(repo: &Repo) -> Vec<String> {
    repo.try_read(&["config", "--get-all", "susi.backup"])
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Starts the background push of `head` to every backup; says whether one was started. A failure
/// to start it is reported and never fails the ship, which has already landed.
pub fn spawn(repo: &Repo, remote: &str, head: &str) -> bool {
    if urls(repo).is_empty() {
        return false;
    }
    let started = (|| {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(repo.git_dir().join("susi-backup.log"))
            .map_err(|e| e.to_string())?;
        let dir: &Path = repo.work_tree().unwrap_or_else(|_| repo.git_dir());
        Command::new(exe)
            .args(["backup-push", remote, head])
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .spawn()
            .map(drop)
            .map_err(|e| e.to_string())
    })();
    match started {
        Ok(()) => true,
        Err(why) => {
            eprintln!(
                "susi-tools: the backups were not started ({why}); the next ship tries again"
            );
            false
        }
    }
}

fn reject_flag_arg(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.starts_with('-')
        || value.contains('\0')
        || value.contains('\n')
        || value.contains('\r')
    {
        return Err(format!("invalid {label} {value:?}"));
    }
    Ok(())
}

/// The detached half: the records from `remote`, then `head` and the records to each backup.
pub fn push(repo: &Repo, remote: &str, head: &str) -> Result<(), String> {
    reject_flag_arg("remote", remote)?;
    reject_flag_arg("head", head)?;
    let carried = carried(crate::githook::is_public(repo));
    let fetched = if carried.is_empty() {
        Ok(String::new())
    } else {
        let mut fetch = vec!["fetch", "--quiet", "--no-tags", "--", remote];
        fetch.extend(carried);
        repo.read(&fetch)
    };
    let main = format!("{head}:refs/heads/main");
    let mut failed = Vec::new();
    for url in urls(repo) {
        if let Err(why) = reject_flag_arg("backup url", &url) {
            println!("{} backup {url}: FAILED: {why}", crate::time::now_unix());
            failed.push(url.clone());
            continue;
        }
        // The critical set first: `main`, the tags and the agents' and tasks' records. The Board
        // refs go separately: a backup whose Board history diverged (an item its push got before
        // the origin's moved) rejects them without failing the backup, because published history
        // is never rewritten to line them up.
        let critical: Vec<&str> = carried
            .iter()
            .copied()
            .filter(|spec| !spec.starts_with("refs/board/"))
            .collect();
        let board: Vec<&str> = carried
            .iter()
            .copied()
            .filter(|spec| spec.starts_with("refs/board/"))
            .collect();
        let mut args = vec!["push", "--quiet", "--", url.as_str(), main.as_str()];
        args.extend(&critical);
        let outcome = repo.read(&args);
        println!(
            "{} backup {url}: {}",
            crate::time::now_unix(),
            match &outcome {
                Ok(_) => "current".to_owned(),
                Err(why) => format!("FAILED: {why}"),
            }
        );
        if outcome.is_err() {
            failed.push(url.clone());
            continue;
        }
        if !board.is_empty() {
            let result = (|| -> Result<usize, String> {
                let local_board = repo.refs_under(&["refs/board/"])?;
                let remote_board = repo.remote_refs(&url, &["refs/board/*"])?;
                let missing = missing_board_specs(&local_board, &remote_board);
                for chunk in missing.chunks(BOARD_PUSH_CHUNK) {
                    let mut board_args = Vec::with_capacity(4 + chunk.len());
                    board_args.extend(["push", "--quiet", "--", url.as_str()]);
                    board_args.extend(chunk.iter().map(String::as_str));
                    repo.read(&board_args)?;
                }
                Ok(missing.len())
            })();
            match result {
                Ok(0) => {}
                Ok(count) => println!(
                    "{} backup {url}: pushed {count} new Board ref(s)",
                    crate::time::now_unix()
                ),
                Err(why) => println!(
                    "{} backup {url}: the Board refs were not pushed (their history diverged; \
                     published history is never rewritten): {why}",
                    crate::time::now_unix()
                ),
            }
        }
    }
    if let Err(why) = fetched {
        println!(
            "{} the records were not fetched from {remote}: {why}",
            crate::time::now_unix()
        );
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("backups not current: {}", failed.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_public_backup_carries_main_only() {
        assert!(
            super::carried(true).is_empty(),
            "a public backup carries main only"
        );
        assert!(super::carried(false).contains(&"refs/board/*:refs/board/*"));
        assert!(super::carried(false)
            .iter()
            .all(|spec| !spec.contains("claims")));
    }

    #[test]
    fn missing_board_specs_skips_remote_and_non_board_refs() {
        let local = vec![
            ("refs/board/items/3".to_owned(), "aaa".to_owned()),
            ("refs/board/items/1".to_owned(), "bbb".to_owned()),
            ("refs/board/items/2".to_owned(), "ccc".to_owned()),
            ("refs/heads/main".to_owned(), "ddd".to_owned()),
        ];
        let remote = vec![("refs/board/items/2".to_owned(), "eee".to_owned())];
        assert_eq!(
            super::missing_board_specs(&local, &remote),
            vec![
                "refs/board/items/1:refs/board/items/1".to_owned(),
                "refs/board/items/3:refs/board/items/3".to_owned(),
            ]
        );
    }
}
