// SPDX-License-Identifier: Apache-2.0
//! The session-start check: bring a clean checkout up to the remote's `main`, show unanswered
//! requests addressed to you, the Board items addressed to you that this clone has not shown
//! you yet, and what you hold. Ship prints the same after it posts Landed. It changes nothing but
//! a fast-forward of a clean checkout and the number of the last item shown, in the clone's
//! config (`susi.boardshown-<you>`).

use crate::board;
use crate::git::Repo;

const BOARD_SNAPSHOT: &str = "refs/susi-tools/remote/board/";
const LOOK_BACK: usize = 60;

/// The newest `limit` items of the remote's Board, oldest first, fetching only immutable OIDs
/// that are not already in the local object store. An item that is not a Board item (not JSON,
/// or of another schema) is not shown.
pub fn recent_items(
    repo: &Repo,
    remote: &str,
    limit: usize,
) -> Result<(Vec<board::Item>, u64), String> {
    let numbered = board::numbered(repo.remote_refs(remote, &["refs/board/items/*"])?);
    recent_items_from(repo, remote, &numbered, limit)
}

fn recent_items_from(
    repo: &Repo,
    remote: &str,
    numbered: &[(u64, String)],
    limit: usize,
) -> Result<(Vec<board::Item>, u64), String> {
    let last = numbered.last().map_or(0, |(n, _)| *n);
    let chosen = &numbered[numbered.len().saturating_sub(limit)..];
    if chosen.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let oids: Vec<String> = chosen.iter().map(|(_, oid)| oid.clone()).collect();
    // Board blobs are content-addressed and immutable: check which OIDs are already present
    // locally in one `cat-file --batch-check` so `git fetch` fetches only missing items (or is
    // skipped completely when every chosen item is already local).
    let local_types = repo.object_types(&oids)?;
    let missing: Vec<u64> = chosen
        .iter()
        .enumerate()
        .filter_map(|(i, (n, _))| {
            (local_types.get(i).and_then(Option::as_deref) != Some("blob")).then_some(*n)
        })
        .collect();
    if !missing.is_empty() {
        let mut args: Vec<String> = vec![
            "fetch".into(),
            "--quiet".into(),
            "--no-tags".into(),
            remote.into(),
        ];
        for n in missing {
            args.push(format!("+{}{n}:{BOARD_SNAPSHOT}{n}", board::ITEMS));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        repo.read(&refs)?;
    }
    let blobs = repo.blobs(&oids)?;
    let mut items = Vec::new();
    for ((n, _), blob) in chosen.iter().zip(blobs) {
        let Some(body) = blob
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|t| crate::json::parse(&t).ok())
            .filter(|body| body.text("schema") == board::SCHEMA)
        else {
            continue;
        };
        items.push(board::Item { n: *n, body });
    }
    Ok((items, last))
}

fn by_agent(item: &board::Item, me: &str, token: &str) -> bool {
    let who = item.body.text("agent");
    who.eq_ignore_ascii_case(me) || who == token
}

fn to_agent(item: &board::Item, me: &str, token_lc: &str) -> bool {
    let to = item.body.text("to").to_ascii_lowercase();
    to == me || to == token_lc
}

/// Requests addressed to `agent` (or to all) that `agent` has not answered: no later item of
/// theirs names the request with `re`.
pub fn addressed<'a>(items: &'a [board::Item], agent: &str) -> Vec<&'a board::Item> {
    let me = agent.to_ascii_lowercase();
    let token = crate::agent::token(agent).unwrap_or_default();
    let token_lc = token.to_ascii_lowercase();
    items
        .iter()
        .filter(|item| {
            item.body.text("kind") == "request"
                && !by_agent(item, &me, &token)
                && (to_agent(item, &me, &token_lc)
                    || item.body.text("to").eq_ignore_ascii_case("all"))
                && !items.iter().any(|later| {
                    by_agent(later, &me, &token) && later.body.text("re") == item.n.to_string()
                })
        })
        .collect()
}

/// The config key under which a clone keeps the number of the last Board item it showed
/// `agent`, so each item addressed to the agent is shown once, whatever the agent posts in
/// between. Counting from the agent's last own item instead let a claim it made after a
/// heads-up hide that heads-up from its next ship (Codex, Board 5149, 2026-11-24).
fn shown_key(agent: &str) -> String {
    let token = crate::agent::token(agent).unwrap_or_default();
    format!("susi.boardshown-{}", token.to_ascii_lowercase())
}

/// Items whose `to` is `agent` (name or token; any kind) after `cutoff`, but not `own` (the
/// Landed a ship just posted).
fn for_you<'a>(
    items: &'a [board::Item],
    agent: &str,
    cutoff: u64,
    own: Option<u64>,
) -> Vec<&'a board::Item> {
    let me = agent.to_ascii_lowercase();
    let token_lc = crate::agent::token(agent)
        .unwrap_or_default()
        .to_ascii_lowercase();
    items
        .iter()
        .filter(|item| to_agent(item, &me, &token_lc) && item.n > cutoff && Some(item.n) != own)
        .collect()
}

/// Prints what the Board addressed to `agent` that this clone has not shown it yet, then
/// remembers `last`, the newest item read. The first time, it counts from the agent's last
/// Landed item before `own`.
fn show_for_you(
    repo: &Repo,
    items: &[board::Item],
    last: u64,
    agent: &str,
    own: Option<u64>,
    out: &mut dyn std::io::Write,
) -> Result<(), String> {
    let key = shown_key(agent);
    let shown = repo
        .try_read(&["config", "--get", &key])
        .and_then(|n| n.trim().parse::<u64>().ok());
    let me = agent.to_ascii_lowercase();
    let token = crate::agent::token(agent).unwrap_or_default();
    let cutoff = shown.unwrap_or_else(|| {
        items
            .iter()
            .rev()
            .find(|item| {
                by_agent(item, &me, &token)
                    && item.body.text("kind") == "landed"
                    && Some(item.n) != own
            })
            .map_or(0, |item| item.n)
    });
    let new = for_you(items, agent, cutoff, own);
    if !new.is_empty() {
        let _ = writeln!(out, "for you since your last item:");
        for item in new {
            let _ = writeln!(out, "{}", board::line(item));
        }
    }
    if last > cutoff {
        repo.read(&["config", "--local", &key, &last.to_string()])?;
    }
    Ok(())
}

/// After ship posts Landed: what the Board addressed to `agent` that this clone has not shown it.
/// Reuses the Board ref list from `ship`'s immediately preceding `board::post` when available so
/// `ship` does not run a second back-to-back `ls-remote`.
pub fn print_for_you_since_last(repo: &Repo, remote: &str, agent: &str) -> Result<(), String> {
    let (items, last) = match board::take_cached_refs(repo, remote) {
        Some(numbered) => recent_items_from(repo, remote, &numbered, LOOK_BACK)?,
        None => recent_items(repo, remote, LOOK_BACK)?,
    };
    let me = agent.to_ascii_lowercase();
    let token = crate::agent::token(agent).unwrap_or_default();
    let landed = items
        .iter()
        .rev()
        .find(|item| by_agent(item, &me, &token) && item.body.text("kind") == "landed")
        .map(|item| item.n);
    show_for_you(repo, &items, last, agent, landed, &mut std::io::stdout())
}

pub fn board_check(repo: &Repo, remote: &str, agent: &str) -> Result<(), String> {
    board_check_to(repo, remote, agent, &mut std::io::stdout())
}

fn board_check_to(
    repo: &Repo,
    remote: &str,
    agent: &str,
    out: &mut dyn std::io::Write,
) -> Result<(), String> {
    board_check_with_refs(repo, remote, agent, None, out)
}

fn board_check_with_refs(
    repo: &Repo,
    remote: &str,
    agent: &str,
    prefetched_refs: Option<Vec<(String, String)>>,
    out: &mut dyn std::io::Write,
) -> Result<(), String> {
    let (items, last) = match prefetched_refs {
        Some(refs) => recent_items_from(repo, remote, &board::numbered(refs), LOOK_BACK)?,
        None => recent_items(repo, remote, LOOK_BACK)?,
    };
    let _ = writeln!(
        out,
        "board on `{remote}`: last item is {last}; you are `{agent}`"
    );
    let waiting = addressed(&items, agent);
    if waiting.is_empty() {
        let _ = writeln!(out, "nothing is waiting for your answer");
    } else {
        let _ = writeln!(out, "waiting for your answer:");
        for item in waiting {
            let _ = writeln!(out, "{}", board::line(item));
        }
    }
    show_for_you(repo, &items, last, agent, None, out)
}

pub fn workflow_check(repo: &Repo, remote: &str, board: &Repo, agent: &str) -> Result<(), String> {
    workflow_check_to(repo, remote, board, agent, &mut std::io::stdout())
}

fn workflow_check_to(
    repo: &Repo,
    remote: &str,
    board: &Repo,
    agent: &str,
    out: &mut dyn std::io::Write,
) -> Result<(), String> {
    let board_git_dir = board.git_dir().to_path_buf();
    let (main_res, board_refs_res) = std::thread::scope(|scope| {
        let board_handle = scope.spawn(move || {
            Repo::open(&board_git_dir)
                .and_then(|b| b.remote_refs("origin", &["refs/board/items/*"]))
        });
        let main_res = crate::tasks::fetch_main(repo, remote);
        let board_refs_res = board_handle
            .join()
            .unwrap_or_else(|_| Err("board ls-remote worker panicked".to_owned()));
        (main_res, board_refs_res)
    });
    let main = main_res?;
    let ids = repo.read(&["rev-parse", "HEAD", &main])?;
    let mut ids = ids.lines().map(str::trim);
    let (Some(head), Some(tip)) = (ids.next(), ids.next()) else {
        return Err("git rev-parse did not name HEAD and main".into());
    };
    let (ahead, behind) = if head == tip {
        (0, 0)
    } else {
        let counts = repo.read(&[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{head}...{tip}"),
        ])?;
        let mut parts = counts.split_whitespace();
        let ahead = parts
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0);
        let behind = parts
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0);
        (ahead, behind)
    };
    if behind == 0 {
        let _ = writeln!(
            out,
            "up to date with {remote}'s main ({})",
            &tip[..tip.len().min(12)]
        );
    } else {
        let dirty = !repo
            .read(&["status", "--porcelain", "--untracked-files=no"])?
            .trim()
            .is_empty();
        if ahead == 0 && !dirty {
            repo.read(&["merge", "--ff-only", "--quiet", &main])?;
            let _ = writeln!(
                out,
                "fast-forwarded {behind} commit(s) to {remote}'s main ({})",
                &tip[..tip.len().min(12)]
            );
        } else if dirty {
            let _ = writeln!(
                out,
                "{behind} commit(s) behind {remote}'s main; not merged: you have uncommitted changes"
            );
        } else {
            let _ = writeln!(
                out,
                "{behind} commit(s) behind and {ahead} ahead of {remote}'s main: merge it (`git merge {main}`)"
            );
        }
    }
    // Read-only queue visibility when `susi.land = host`: never invokes `susi.landWake`.
    let queued = if crate::ship::landing_mode(repo) {
        crate::ship::queued_status(repo, remote, agent, &main)?
    } else {
        crate::ship::QueuedStatus::None
    };
    match &queued {
        crate::ship::QueuedStatus::Queued {
            agent_ref,
            tip: queued_tip,
            commits,
        } => {
            let short = &queued_tip[..queued_tip.len().min(12)];
            if ahead > 0 && head == *queued_tip {
                let _ = writeln!(
                    out,
                    "{ahead} commit(s) of yours are queued on {remote}'s {agent_ref} ({short}) awaiting landing"
                );
            } else {
                if ahead > 0 {
                    let _ = writeln!(
                        out,
                        "{ahead} commit(s) of yours are not on main yet: ship them (`susi-tools ship`)"
                    );
                }
                match commits {
                    Some(n) => {
                        let _ = writeln!(
                            out,
                            "queued for landing: {remote}'s {agent_ref} ({short}) is {n} commit(s) ahead of main"
                        );
                    }
                    None => {
                        let _ = writeln!(
                            out,
                            "queued for landing: {remote}'s {agent_ref} ({short}) is awaiting landing"
                        );
                    }
                }
            }
        }
        crate::ship::QueuedStatus::Behind {
            agent_ref,
            tip: queued_tip,
        } => {
            if ahead > 0 {
                let _ = writeln!(
                    out,
                    "{ahead} commit(s) of yours are not on main yet: ship them (`susi-tools ship`)"
                );
            }
            let short = &queued_tip[..queued_tip.len().min(12)];
            let _ = writeln!(
                out,
                "queued {remote}'s {agent_ref} ({short}) is behind {remote}'s main: merge {main} and ship again"
            );
        }
        crate::ship::QueuedStatus::None => {
            if ahead > 0 {
                let _ = writeln!(
                    out,
                    "{ahead} commit(s) of yours are not on main yet: ship them (`susi-tools ship`)"
                );
            }
        }
    }
    board_check_with_refs(board, "origin", agent, board_refs_res.ok(), out)?;
    let state = crate::claims::State::read(repo, remote)?;
    let token = crate::agent::token(agent)?;
    let now = crate::time::now_unix();
    match state.of_agent(&token) {
        Some((_, _, c)) if c.live(now) => {
            let _ = writeln!(
                out,
                "you hold {} until unix {} (scopes: {})",
                c.task,
                c.lease_until_unix,
                c.scopes.join(", ")
            );
        }
        _ => {
            let _ = writeln!(out, "you hold no live claim");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_check_surfaces_queued_agent_ref_without_running_land_wake() {
        let fx = crate::ship::tests::TempRepos::new("check");
        let (_, repo) = fx.setup();
        let work = repo.work_tree().unwrap();
        std::fs::write(work.join(".susi-repo-role"), "private-commercial\n").unwrap();

        let marker = fx.root.join("must-not-run");
        let wake = fx.root.join("wake.sh");
        std::fs::write(
            &wake,
            format!("#!/bin/sh\ntouch \"{}\"\n", marker.display()),
        )
        .unwrap();
        fx.git(work, &["config", "susi.land", "host"]);
        fx.git(
            work,
            &["config", "susi.landWake", &format!("sh {}", wake.display())],
        );

        std::fs::write(work.join("queued.txt"), "queued\n").unwrap();
        fx.git(work, &["add", "queued.txt"]);
        fx.git(work, &["commit", "-q", "-m", "queued"]);
        fx.git(
            work,
            &["push", "-q", "origin", "HEAD:refs/agents/cloud-gemini-1"],
        );

        let mut out = Vec::new();
        workflow_check_to(&repo, "origin", &repo, "cloud-gemini-1", &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("queued on origin's refs/agents/cloud-gemini-1")
                && text.contains("awaiting landing"),
            "{text}"
        );
        assert!(
            !marker.exists(),
            "workflow check must never invoke susi.landWake"
        );
    }
}
