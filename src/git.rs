// SPDX-License-Identifier: Apache-2.0
//! Talking to repositories through the `git` program. Every call names the repository
//! explicitly and takes no optional locks. Reads write nothing. Writes go only through Git itself
//! (objects, refs, commits and pushes): no file of this program's own is ever left in a checkout.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

pub struct Repo {
    git_dir: PathBuf,
    work_tree: Option<PathBuf>,
    /// Fetches this run already made, by remote and refspecs, shared by every `Repo` of this run
    /// for the same git directory. A command that reads the same remote again (a ship, then its
    /// claim's renewal, then the claim `tasks start` makes) reuses the first fetch instead of
    /// starting git and its transport again; a push of this program's own forgets every fetch
    /// whose refspecs cover a ref it pushed, so a lease is never taken from a view older than
    /// that push.
    fetched: Rc<RefCell<HashSet<String>>>,
}

/// The index Git named for the hook stage this run is (see `keep_hook_index`).
static HOOK_INDEX: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keep the index Git hands a hook (`GIT_INDEX_FILE`) for every git this run starts, which
/// otherwise drops the caller's Git variables. During `git commit -a` or `git commit <path>` that
/// index, not the repository's own, holds what is being committed, so the staged files a hook
/// checks are read from it. Only a hook stage asks for this: Git sets the variable for the hook,
/// for this repository.
pub fn keep_hook_index() {
    let Some(index) = std::env::var_os("GIT_INDEX_FILE").filter(|v| !v.is_empty()) else {
        return;
    };
    let index = PathBuf::from(index);
    // Git names it relative to the top of the work tree, where it runs its hooks, if at all.
    let index = match std::env::current_dir() {
        Ok(here) if index.is_relative() => here.join(index),
        _ => index,
    };
    let _ = HOOK_INDEX.set(index);
}

thread_local! {
    /// What `Repo::open` found this run, by the path asked for: one `rev-parse` per repository
    /// per run, however many steps of a command open it (`tasks start` is an add, a ship and a
    /// claim, each with its Board post).
    static OPENED: RefCell<HashMap<PathBuf, (PathBuf, Option<PathBuf>)>> =
        RefCell::new(HashMap::new());
    /// The fetches made this run, by git directory (see `Repo::fetched`).
    static FETCHED: RefCell<HashMap<PathBuf, Rc<RefCell<HashSet<String>>>>> =
        RefCell::new(HashMap::new());
}

/// One ref change in an atomic push. `new: None` deletes the ref. `expect` is the value the ref
/// must still have on the remote (`None`: it must not exist), so a change made meanwhile by
/// anyone else refuses the whole push instead of being overwritten.
pub struct Update {
    pub refname: String,
    pub new: Option<String>,
    pub expect: Option<String>,
}

pub enum PushOutcome {
    Done,
    /// The remote moved under us (a lease did not hold); nothing was changed.
    Stale,
}

impl Repo {
    /// Open a repository: a bare repository, a checkout, or a linked worktree. A path this run
    /// already opened is not asked of git again.
    pub fn open(path: &Path) -> Result<Repo, String> {
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let (git_dir, work_tree) = match OPENED.with(|opened| opened.borrow().get(&key).cloned()) {
            Some(found) => found,
            None => {
                let found = Repo::discover(path)?;
                OPENED.with(|opened| opened.borrow_mut().insert(key, found.clone()));
                found
            }
        };
        let fetched =
            FETCHED.with(|all| all.borrow_mut().entry(git_dir.clone()).or_default().clone());
        Ok(Repo {
            git_dir,
            work_tree,
            fetched,
        })
    }

    /// The git directory, and the work tree of a checkout, as git reports them for `path`.
    fn discover(path: &Path) -> Result<(PathBuf, Option<PathBuf>), String> {
        let out = base_command()
            .arg("-C")
            .arg(path)
            .args([
                "rev-parse",
                "--absolute-git-dir",
                "--is-bare-repository",
                "--show-toplevel",
            ])
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let mut lines = text.lines();
        let git_dir = lines.next().unwrap_or_default().trim().to_owned();
        if git_dir.is_empty() {
            return Err(format!(
                "{} is not a Git repository: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let bare = lines.next().map(str::trim) == Some("true");
        let work_tree = if bare {
            None
        } else {
            lines.next().map(|t| PathBuf::from(t.trim()))
        };
        Ok((PathBuf::from(git_dir), work_tree))
    }

    /// The repository's git directory, as git reported it.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub fn work_tree(&self) -> Result<&Path, String> {
        self.work_tree
            .as_deref()
            .ok_or_else(|| "this needs a checkout, not a bare repository".to_owned())
    }

    fn command(&self) -> Command {
        let mut command = base_command();
        command.arg("--git-dir").arg(&self.git_dir);
        if let Some(work) = &self.work_tree {
            command.arg("--work-tree").arg(work).current_dir(work);
        }
        command
    }

    /// Run a git command and return its standard output, or its error text.
    pub fn read(&self, args: &[&str]) -> Result<String, String> {
        let out = self
            .command()
            .args(args)
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        String::from_utf8(out.stdout)
            .map_err(|e| format!("git {} printed non-UTF-8: {e}", args.join(" ")))
    }

    /// `git fetch --quiet <args>` once per run for the same arguments (see `fetched`).
    pub fn fetch_once(&self, args: &[&str]) -> Result<(), String> {
        let key = args.join("\u{1f}");
        if self.fetched.borrow().contains(&key) {
            return Ok(());
        }
        let mut full = vec!["fetch", "--quiet"];
        full.extend_from_slice(args);
        self.read(&full)?;
        self.fetched.borrow_mut().insert(key);
        Ok(())
    }

    /// Like `read`, but a failure is `None` rather than an error.
    pub fn try_read(&self, args: &[&str]) -> Option<String> {
        self.read(args).ok()
    }

    /// Run a git command with the hooks and terminal of the caller (commits, merges).
    pub fn run_visible(&self, args: &[&str]) -> Result<(), String> {
        let status = self
            .command()
            .args(args)
            .status()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("git {} failed", args.join(" ")))
        }
    }

    /// `(refname, object id)` for every ref under `prefix`.
    pub fn refs(&self, prefix: &str) -> Result<Vec<(String, String)>, String> {
        self.refs_under(&[prefix])
    }

    /// `(refname, object id)` for every ref under any of `prefixes`.
    pub fn refs_under(&self, prefixes: &[&str]) -> Result<Vec<(String, String)>, String> {
        if prefixes.is_empty() {
            return Ok(Vec::new());
        }
        for p in prefixes {
            if p.starts_with('-') || p.contains('\0') {
                return Err(format!("invalid ref prefix {p:?}"));
            }
        }
        let mut args = Vec::with_capacity(3 + prefixes.len());
        args.push("for-each-ref");
        args.push("--format=%(refname) %(objectname)");
        args.push("--");
        args.extend_from_slice(prefixes);
        let text = self.read(&args)?;
        Ok(pairs(&text))
    }

    /// `(refname, object id)` for the remote's refs matching `patterns`, read without fetching.
    pub fn remote_refs(
        &self,
        remote: &str,
        patterns: &[&str],
    ) -> Result<Vec<(String, String)>, String> {
        if remote.is_empty() || remote.starts_with('-') || remote.contains('\0') {
            return Err(format!("invalid remote {remote:?}"));
        }
        for p in patterns {
            if p.starts_with('-') || p.contains('\0') {
                return Err(format!("invalid ref pattern {p:?}"));
            }
        }
        let mut args = vec!["ls-remote", "--", remote];
        args.extend_from_slice(patterns);
        let text = self.read(&args)?;
        Ok(text
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(oid, name)| (name.to_owned(), oid.to_owned()))
            .collect())
    }

    /// Store `bytes` as a blob and return its object id.
    pub fn write_blob(&self, bytes: &[u8]) -> Result<String, String> {
        let mut child = self
            .command()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git hash-object: {e}"))?;
        child
            .stdin
            .take()
            .ok_or("git hash-object has no input")?
            .write_all(bytes)
            .map_err(|e| format!("git hash-object: {e}"))?;
        let out = child
            .wait_with_output()
            .map_err(|e| format!("git hash-object: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git hash-object failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    /// Push every update at once or none of them, each guarded by its expected old value.
    pub fn push_atomic(&self, remote: &str, updates: &[Update]) -> Result<PushOutcome, String> {
        if remote.is_empty() || remote.starts_with('-') || remote.contains('\0') {
            return Err(format!("invalid remote {remote:?}"));
        }
        let mut args: Vec<String> = vec!["push".into(), "--atomic".into(), "--porcelain".into()];
        for u in updates {
            if u.refname.starts_with('-') || u.refname.contains('\0') {
                return Err(format!("invalid refname {:?}", u.refname));
            }
            args.push(format!(
                "--force-with-lease={}:{}",
                u.refname,
                u.expect.as_deref().unwrap_or("")
            ));
        }
        args.push("--".into());
        args.push(remote.to_owned());
        for u in updates {
            args.push(format!("{}:{}", u.new.as_deref().unwrap_or(""), u.refname));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        // Whatever the push does, the refs it names may differ on the remote from what this run
        // fetched: forget each fetch from this remote that covers one of them.
        let pushed: Vec<&str> = updates.iter().map(|u| u.refname.as_str()).collect();
        self.fetched
            .borrow_mut()
            .retain(|fetch| !fetch_covers(fetch, remote, &pushed));
        let out = self
            .command()
            .args(&refs)
            .output()
            .map_err(|e| format!("cannot run git push: {e}"))?;
        if out.status.success() {
            return Ok(PushOutcome::Done);
        }
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if report.contains("stale info")
            || report.contains("fetch first")
            || report.contains("already exists")
        {
            Ok(PushOutcome::Stale)
        } else {
            Err(format!("git push to {remote} failed: {}", report.trim()))
        }
    }

    /// The sizes of many objects in one `git cat-file --batch-check` process, in the order
    /// asked. A missing object is 0.
    pub fn sizes(&self, oids: &[String]) -> Result<Vec<u64>, String> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        for oid in oids {
            if oid.contains('\n') || oid.contains('\r') || oid.contains('\0') {
                return Err(format!("invalid git object spec {oid:?}"));
            }
        }
        let mut child = self
            .command()
            .args(["cat-file", "--batch-check=%(objectsize)"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git cat-file: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("git cat-file has no input")?;
        let request: String = oids.iter().map(|oid| format!("{oid}\n")).collect();
        let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()));
        let out = child
            .wait_with_output()
            .map_err(|e| format!("git cat-file: {e}"))?;
        let _ = writer.join();
        if !out.status.success() {
            return Err(format!(
                "git cat-file --batch-check failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|line| line.trim().parse().unwrap_or(0))
            .collect())
    }

    /// The object type (`blob`, `commit`, `tree`, `tag`) of many object specs in one
    /// `git cat-file --batch-check` process, in the order asked. Missing or unpeelable specs are
    /// `None`.
    pub fn object_types(&self, specs: &[String]) -> Result<Vec<Option<String>>, String> {
        if specs.is_empty() {
            return Ok(Vec::new());
        }
        for spec in specs {
            if spec.contains('\n') || spec.contains('\r') || spec.contains('\0') {
                return Err(format!("invalid git object spec {spec:?}"));
            }
        }
        let mut child = self
            .command()
            .args(["cat-file", "--batch-check=%(objecttype)"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git cat-file: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("git cat-file has no input")?;
        let mut request = String::with_capacity(specs.iter().map(|s| s.len() + 1).sum());
        for spec in specs {
            request.push_str(spec);
            request.push('\n');
        }
        let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()));
        let out = child
            .wait_with_output()
            .map_err(|e| format!("git cat-file: {e}"))?;
        let _ = writer.join();
        if !out.status.success() {
            return Err(format!(
                "git cat-file --batch-check failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|line| {
                let trimmed = line.trim();
                (!trimmed.is_empty() && !trimmed.contains(' ')).then(|| trimmed.to_owned())
            })
            .collect())
    }

    /// The contents of many objects in one `git cat-file --batch` process, in the order asked.
    /// A missing object is `None`.
    pub fn blobs(&self, oids: &[String]) -> Result<Vec<Option<Vec<u8>>>, String> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        for oid in oids {
            if oid.contains('\n') || oid.contains('\r') || oid.contains('\0') {
                return Err(format!("invalid git object spec {oid:?}"));
            }
        }
        let mut child = self
            .command()
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git cat-file: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("git cat-file has no input")?;
        let request: String = oids.iter().map(|oid| format!("{oid}\n")).collect();
        let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()));
        let stdout = child.stdout.take().ok_or("git cat-file has no output")?;
        let mut reader = BufReader::new(stdout);
        let mut found = Vec::with_capacity(oids.len());
        let read_result: Result<(), String> = (|| {
            for _ in oids {
                let mut header = String::new();
                let n = reader
                    .read_line(&mut header)
                    .map_err(|e| format!("reading git cat-file: {e}"))?;
                if n == 0 {
                    return Err("git cat-file closed output unexpectedly".into());
                }
                let trimmed = header.trim_end_matches(['\r', '\n']);
                if trimmed.ends_with(" missing") || trimmed.ends_with(" ambiguous") {
                    found.push(None);
                    continue;
                }
                let fields: Vec<&str> = trimmed.split_whitespace().collect();
                let size: usize = fields
                    .get(2)
                    .and_then(|size| size.parse().ok())
                    .ok_or_else(|| format!("unexpected git cat-file header {header:?}"))?;
                let mut body = vec![0u8; size + 1];
                reader
                    .read_exact(&mut body)
                    .map_err(|e| format!("reading git cat-file: {e}"))?;
                body.pop();
                found.push(Some(body));
            }
            Ok(())
        })();
        if read_result.is_err() {
            let _ = child.kill();
        }
        drop(reader);
        let _ = writer.join();
        let status = child.wait().map_err(|e| format!("git cat-file: {e}"))?;
        read_result?;
        if !status.success() {
            return Err("git cat-file failed".into());
        }
        Ok(found)
    }
}

/// Whether a fetch this run made (its arguments, as `fetch_once` keys them) may hold a stale
/// copy of one of `pushed` on `remote`. A fetch from another remote never does; a fetch with no
/// explicit refspec (the remote's configured ones) always may; otherwise one of its refspecs'
/// sources names the ref, or ends in `*` and starts it.
fn fetch_covers(fetch: &str, remote: &str, pushed: &[&str]) -> bool {
    let args: Vec<&str> = fetch.split('\u{1f}').collect();
    if !args.contains(&remote) {
        return false;
    }
    let sources: Vec<&str> = args
        .iter()
        .filter(|arg| !arg.starts_with('-'))
        .filter_map(|arg| arg.trim_start_matches('+').split_once(':'))
        .map(|(source, _)| source)
        .collect();
    if sources.is_empty() {
        return true;
    }
    pushed.iter().any(|name| {
        sources.iter().any(|source| match source.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == source,
        })
    })
}

fn pairs(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(name, oid)| (name.to_owned(), oid.to_owned()))
        .collect()
}

/// `git` with the caller's Git routing removed, so a stray `GIT_DIR` or `GIT_INDEX_FILE` can
/// never point a read or a write at another repository, and with no optional locks taken; in a
/// hook stage, the index Git named for the hook is kept (`keep_hook_index`).
/// The program is the real `git` (`git_program`), never Git for Windows' launcher.
fn base_command() -> Command {
    let mut command = crate::git_program::command();
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("GIT_")
            && upper != "GIT_CONFIG_GLOBAL"
            && upper != "GIT_CONFIG_NOSYSTEM"
            && upper != "GIT_SSH_COMMAND"
        {
            command.env_remove(&name);
        }
    }
    if let Some(index) = HOOK_INDEX.get() {
        command.env("GIT_INDEX_FILE", index);
    }
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

#[cfg(test)]
mod tests {
    use super::fetch_covers;

    #[test]
    fn a_push_forgets_only_the_fetches_that_cover_what_it_pushed() {
        let claims = [
            "--no-tags",
            "--prune",
            "origin",
            "+refs/heads/main:refs/susi-tools/remote/main",
            "+refs/claims/*:refs/susi-tools/remote/claims/*",
            "+refs/lead/*:refs/susi-tools/remote/leads/*",
        ]
        .join("\u{1f}");
        // A Board item is not in the claims fetch; a claim, the lead ref, and main are.
        assert!(!fetch_covers(&claims, "origin", &["refs/board/items/7"]));
        assert!(fetch_covers(&claims, "origin", &["refs/claims/T-A-1"]));
        assert!(fetch_covers(&claims, "origin", &["refs/lead/current"]));
        assert!(fetch_covers(&claims, "origin", &["refs/heads/main"]));
        assert!(!fetch_covers(&claims, "origin", &["refs/heads/mainline"]));
        // Another remote's fetch is never stale for this push; a fetch of the configured
        // refspecs always may be.
        assert!(!fetch_covers(&claims, "backup", &["refs/claims/T-A-1"]));
        assert!(fetch_covers(
            &["origin"].join("\u{1f}"),
            "origin",
            &["refs/board/items/7"]
        ));
    }
}
