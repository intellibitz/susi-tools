// SPDX-License-Identifier: Apache-2.0
//! `susi-tools hook <stage>`, what the Git hooks of Susi and Susi Tools run, and the agent root
//! the root rule checks (`workflow root init`), driven end to end against made-up repositories.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::git_program;

const ZERO: &str = "0000000000000000000000000000000000000000";

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let root =
            std::env::temp_dir().join(format!("susi-tools-githook-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("gitconfig"),
            "[user]\n\tname = fixture\n\temail = fixture@example.test\n[commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n",
        )
        .unwrap();
        let fx = Fixture { root };
        fx.git(
            &fx.root,
            &["init", "-q", "--template=", "--bare", "origin.git"],
        );
        fx.git(
            &fx.root,
            &["clone", "-q", "--template=", "origin.git", "work"],
        );
        fx.write("first.txt", "first\n");
        fx.git(&fx.work(), &["add", "-A"]);
        fx.git(&fx.work(), &["commit", "-q", "-m", "first"]);
        fx.git(&fx.work(), &["push", "-q", "origin", "HEAD:main"]);
        fx.git(&fx.work(), &["fetch", "-q", "origin"]);
        fx
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.work().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn git_out(&self, dir: &Path, args: &[&str], input: Option<&[u8]>) -> String {
        let mut child = Command::new(git_program::path())
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.unwrap_or_default())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.git_out(dir, args, None)
    }

    /// `hook <args>` in `dir` with a clean environment: no agent, no escape hatch, no isolation
    /// settings, the fixture as home; `env` adds to it.
    fn hook(&self, dir: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Output {
        let args: Vec<&str> = std::iter::once("hook")
            .chain(args.iter().copied())
            .collect();
        self.run(dir, &args, stdin, env)
    }

    /// The program with `args` in `dir`, in the same clean environment as `hook`.
    fn run(&self, dir: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_susi-tools"));
        cmd.current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &self.root)
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for var in [
            "SUSI_AGENT",
            "SUSI_HOME",
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_TARGET_DIR",
            "TMPDIR",
            "TEMP",
            "TMP",
            "SUSI_ALLOW_FOREIGN_ROOT",
            "SUSI_ALLOW_STALE",
            "SUSI_ALLOW_NO_REUSE",
            "SUSI_ALLOW_SHARED_HOME",
        ] {
            cmd.env_remove(var);
        }
        for (name, value) in env {
            cmd.env(name, value);
        }
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// `git commit <args>` in the clone with only `stages` installed, each as the one-line hook
    /// Susi's and Susi Tools' repositories have, calling this build; the environment is the one
    /// `hook` gives, plus `env`.
    fn commit_through(&self, stages: &[&str], args: &[&str], env: &[(&str, &str)]) -> Output {
        let hooks = self.root.join(format!("hooks-{}", stages.join("-")));
        std::fs::create_dir_all(&hooks).unwrap();
        let program = env!("CARGO_BIN_EXE_susi-tools").replace('\\', "/");
        for stage in stages {
            let file = hooks.join(stage);
            std::fs::write(
                &file,
                format!("#!/bin/sh\nexec \"{program}\" hook {stage} \"$@\"\n"),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let mut cmd = Command::new(git_program::path());
        cmd.current_dir(self.work())
            .arg("-c")
            .arg(format!("core.hooksPath={}", hooks.display()))
            .arg("commit")
            .args(args)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &self.root);
        for var in [
            "SUSI_AGENT",
            "SUSI_ALLOW_FOREIGN_ROOT",
            "SUSI_ALLOW_STALE",
            "SUSI_ALLOW_NO_REUSE",
        ] {
            cmd.env_remove(var);
        }
        for (name, value) in env {
            cmd.env(name, value);
        }
        cmd.output().unwrap()
    }

    fn message(&self, text: &str) -> String {
        let path = self.root.join("MSG");
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// Record a claim on `task` the way `susi-tools` keeps the remote's claims.
    fn claim(&self, task: &str, agent: &str, scopes: &[&str]) {
        let scopes: Vec<String> = scopes.iter().map(|s| format!("\"{s}\"")).collect();
        let json = format!(
            "{{\"branch\":\"main\",\"scopes\":[{}],\"task\":\"{task}\",\"agent\":\"{agent}\",\"claimed_unix\":1,\"lease_until_unix\":9999999999}}",
            scopes.join(",")
        );
        let oid = self.git_out(
            &self.work(),
            &["hash-object", "-w", "--stdin"],
            Some(json.as_bytes()),
        );
        self.git(
            &self.work(),
            &[
                "update-ref",
                &format!("refs/susi-tools/remote/claims/{task}"),
                &oid,
            ],
        );
    }
}

fn err(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn every_stage_answers_help_and_an_unknown_stage_is_a_usage_error() {
    let fx = Fixture::new("help");
    let help = fx.hook(&fx.work(), &["--help"], "", &[]);
    assert!(help.status.success(), "{}", err(&help));
    assert!(String::from_utf8_lossy(&help.stdout).contains("pre-push"));
    let unknown = fx.hook(&fx.work(), &["pre-rebase"], "", &[]);
    assert_eq!(unknown.status.code(), Some(2), "{}", err(&unknown));
}

#[test]
fn pre_commit_refuses_secrets_new_large_blobs_debug_calls_and_unequal_pointers() {
    let fx = Fixture::new("pre-commit");
    let work = fx.work();
    let stage = |rel: &str, text: &str| {
        fx.git(&work, &["reset", "-q", "--hard"]);
        fx.git(&work, &["clean", "-qfd"]);
        fx.write(rel, text);
        fx.git(&work, &["add", "-A"]);
    };

    stage("notes.txt", "just words\n");
    let plain = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(plain.status.success(), "{}", err(&plain));

    stage("config.txt", &format!("token = ghp_{}\n", "a".repeat(36)));
    let secret = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(!secret.status.success());
    assert!(
        err(&secret).contains("Secrets never enter source"),
        "{}",
        err(&secret)
    );

    stage("licence.txt", &format!("ACME-LIC-v1.{}\n", "A".repeat(40)));
    let foreign = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(foreign.status.success(), "{}", err(&foreign));
    let own = fx.hook(
        &work,
        &["pre-commit", "--token-prefix", "ACME-LIC-v1"],
        "",
        &[],
    );
    assert!(
        !own.status.success(),
        "the repository's own licence token is a secret"
    );

    stage("vendor/up/key.txt", &format!("ghp_{}\n", "a".repeat(36)));
    let vendored = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(
        vendored.status.success(),
        "vendored code stays as received: {}",
        err(&vendored)
    );

    stage("big.bin", &"x".repeat(1_048_576));
    let big = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(!big.status.success());
    assert!(err(&big).contains("1 MiB"), "{}", err(&big));

    stage("src/lib.rs", "pub fn f(x: u8) -> u8 {\n    dbg!(x)\n}\n");
    let debug = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(!debug.status.success());
    assert!(err(&debug).contains("dbg!"), "{}", err(&debug));

    fx.git(&work, &["reset", "-q", "--hard"]);
    fx.write("CLAUDE.md", "Read AGENTS.md.\n");
    fx.write("GEMINI.md", "Read the contract.\n");
    fx.git(&work, &["add", "-A"]);
    let pointers = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(!pointers.status.success());
    assert!(
        err(&pointers).contains("byte-identical"),
        "{}",
        err(&pointers)
    );
}

#[test]
fn the_root_rule_refuses_only_another_agents_root_or_a_damaged_marker() {
    let fx = Fixture::new("root");
    let alpha = fx.root.join("agents/alpha");
    let init = |agent: &str, dir: &Path| {
        fx.run(
            &fx.root,
            &[
                "workflow",
                "root",
                "init",
                "--agent",
                agent,
                dir.to_str().unwrap(),
            ],
            "",
            &[],
        )
    };
    let made = init("alpha", &alpha);
    assert!(made.status.success(), "{}", err(&made));
    let marker = std::fs::read_to_string(alpha.join(".susi-agent-root")).unwrap();
    assert!(
        marker.contains("\"schema\":\"susi-agent-root-v1\""),
        "{marker}"
    );
    assert!(marker.contains("\"agent\":\"alpha\""), "{marker}");
    let again = init("alpha", &alpha);
    assert!(
        again.status.success(),
        "marking it again changes nothing: {}",
        err(&again)
    );
    let inside = init("beta", &alpha.join("inner"));
    assert!(!inside.status.success(), "a root inside another is refused");

    // A checkout in alpha's root: alpha, under any spelling, and an agent who does not say
    // who it is may commit there; beta may not, and may commit outside it.
    let clone = alpha.join("work");
    fx.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--template=",
            "origin.git",
            clone.to_str().unwrap(),
        ],
    );
    let own = fx.hook(&clone, &["pre-commit"], "", &[("SUSI_AGENT", "Alpha")]);
    assert!(own.status.success(), "{}", err(&own));
    let foreign = fx.hook(&clone, &["pre-commit"], "", &[("SUSI_AGENT", "beta")]);
    assert!(!foreign.status.success());
    assert!(
        err(&foreign).contains("is the root of agent `alpha`; you are `beta`"),
        "{}",
        err(&foreign)
    );
    let nobody = fx.hook(&clone, &["pre-commit"], "", &[]);
    assert!(nobody.status.success(), "{}", err(&nobody));
    let outside = fx.hook(&fx.work(), &["pre-commit"], "", &[("SUSI_AGENT", "beta")]);
    assert!(outside.status.success(), "{}", err(&outside));

    std::fs::write(alpha.join(".susi-agent-root"), "not json").unwrap();
    let damaged = fx.hook(&clone, &["pre-commit"], "", &[("SUSI_AGENT", "alpha")]);
    assert!(!damaged.status.success(), "a damaged marker refuses");
}

#[test]
fn a_role_has_no_root_and_no_agent_works_as_one() {
    // The lead is a role, held by an agent from its own root: a root of the role's own was shared
    // by every vendor that led (CachyOS's ~/susi-agents/lead, 2026-11-25 and 26; T-CLAUDE-383).
    let fx = Fixture::new("role");
    let lead = fx.root.join("agents/lead");
    let made = fx.run(
        &fx.root,
        &[
            "workflow",
            "root",
            "init",
            "--agent",
            "lead",
            lead.to_str().unwrap(),
        ],
        "",
        &[],
    );
    assert!(!made.status.success(), "a role's root was made");
    assert!(
        err(&made).contains("is a role, not an agent"),
        "{}",
        err(&made)
    );

    // A root marked for the role before this rule: nobody commits there, whoever they say they are.
    std::fs::create_dir_all(&lead).unwrap();
    std::fs::write(
        lead.join(".susi-agent-root"),
        format!(
            r#"{{"schema":"susi-agent-root-v1","agent":"lead","aliases":[],"created_unix":1,"dir":"{}"}}"#,
            // The marker is JSON: a Windows path's backslashes must be escaped, or the marker
            // itself reads as malformed (T-DEEPSEEK-1, 2026-12-01).
            lead.display().to_string().replace('\\', "\\\\")
        ),
    )
    .unwrap();
    let clone = lead.join("work");
    fx.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--template=",
            "origin.git",
            clone.to_str().unwrap(),
        ],
    );
    for who in [&[("SUSI_AGENT", "claude")][..], &[][..]] {
        let out = fx.hook(&clone, &["pre-commit"], "", who);
        assert!(
            !out.status.success(),
            "a commit in a role's root, as {who:?}"
        );
        assert!(
            err(&out).contains("is the root of the role `lead`"),
            "{}",
            err(&out)
        );
    }

    // And no agent calls itself by the role's name, inside a root or out of one.
    for dir in [clone, fx.work()] {
        let out = fx.hook(&dir, &["pre-commit"], "", &[("SUSI_AGENT", "Lead")]);
        assert!(
            !out.status.success(),
            "an agent named lead in {}",
            dir.display()
        );
        assert!(
            err(&out).contains("is a role, not an agent"),
            "{}",
            err(&out)
        );
    }
}

#[test]
fn pre_commit_refuses_only_far_behind_and_never_when_the_remote_is_silent() {
    let fx = Fixture::new("fresh");
    let other = fx.root.join("other");
    fx.git(
        &fx.root,
        &["clone", "-q", "--template=", "origin.git", "other"],
    );
    for n in ["a", "b", "c"] {
        std::fs::write(other.join(format!("{n}.txt")), n).unwrap();
        fx.git(&other, &["add", "-A"]);
        fx.git(&other, &["commit", "-q", "-m", n]);
    }
    fx.git(&other, &["push", "-q", "origin", "HEAD:main"]);

    let work = fx.work();
    fx.git(&work, &["config", "susi.maxBehind", "2"]);
    let behind = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(!behind.status.success());
    assert!(
        err(&behind).contains("3 commits behind"),
        "{}",
        err(&behind)
    );

    fx.git(&work, &["config", "susi.maxBehind", "5"]);
    let within = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(within.status.success(), "{}", err(&within));

    fx.git(&work, &["config", "susi.maxBehind", "0"]);
    fx.git(
        &work,
        &[
            "remote",
            "set-url",
            "origin",
            fx.root.join("gone.git").to_str().unwrap(),
        ],
    );
    let silent = fx.hook(&work, &["pre-commit"], "", &[]);
    assert!(silent.status.success(), "{}", err(&silent));
}

#[test]
fn commit_msg_refuses_a_sized_task_that_states_no_reuse_decision() {
    let fx = Fixture::new("reuse");
    let work = fx.work();
    let record = |reuse: &str| {
        fx.write(
            ".agents/tasks/T-A-1.json",
            &format!(r#"{{"id":"T-A-1","size":"m","created_unix":1795000000{reuse}}}"#),
        )
    };
    record("");
    fx.write("code.rs", "// code\n");
    fx.git(&work, &["add", "code.rs"]);
    let msg = fx.message("feat: a thing\n\nTask: T-A-1\n");
    let owed = fx.hook(&work, &["commit-msg", &msg], "", &[]);
    assert!(!owed.status.success());
    assert!(
        err(&owed).contains("T-A-1 is a task of size m and it states no reuse decision"),
        "{}",
        err(&owed)
    );

    record(r#","reuse":{"decision":"build","searched":"here","reason":"nothing fit"}"#);
    let stated = fx.hook(&work, &["commit-msg", &msg], "", &[]);
    assert!(stated.status.success(), "{}", err(&stated));

    // A commit that only adds the record (what `tasks start` makes) owes nothing yet.
    record("");
    fx.git(&work, &["reset", "-q"]);
    fx.git(&work, &["add", ".agents/tasks/T-A-1.json"]);
    let record_only = fx.hook(&work, &["commit-msg", &msg], "", &[]);
    assert!(record_only.status.success(), "{}", err(&record_only));

    // A task of another repository's queue, claimed here: no record here, nothing to check.
    fx.git(&work, &["reset", "-q"]);
    fx.git(&work, &["add", "code.rs"]);
    fx.claim("T-B-9", "alpha", &["code.rs"]);
    let msg = fx.message("feat: another\n\nTask: T-B-9\n");
    let elsewhere = fx.hook(&work, &["commit-msg", &msg], "", &[("SUSI_AGENT", "alpha")]);
    assert!(elsewhere.status.success(), "{}", err(&elsewhere));
}

#[test]
fn commit_msg_wants_a_task_recorded_or_claimed_here_and_keeps_to_the_claim() {
    let fx = Fixture::new("commit-msg");
    let work = fx.work();
    fx.write("src/a.rs", "pub fn a() {}\n");
    fx.write("docs/b.md", "b\n");
    fx.git(&work, &["add", "src/a.rs"]);
    let run = |text: &str, env: &[(&str, &str)]| {
        let file = fx.message(text);
        fx.hook(&work, &["commit-msg", &file], "", env)
    };

    let none = run("feat: a\n", &[]);
    assert!(!none.status.success());
    assert!(err(&none).contains("names no task"), "{}", err(&none));
    let wip = run("wip\n", &[]);
    assert!(!wip.status.success());
    let local = run("feat: a\n\nTask: LOCAL-core-work\n", &[]);
    assert!(!local.status.success(), "a LOCAL- trailer names no task");
    assert!(err(&local).contains("names no task"), "{}", err(&local));
    let unknown = run("feat: a\n\nTask: T-A-1\n", &[]);
    assert!(!unknown.status.success());
    assert!(
        err(&unknown).contains("neither an open task"),
        "{}",
        err(&unknown)
    );

    // Recorded here: a small task owes no reuse decision. A comment line names nothing.
    fx.write(
        ".agents/tasks/T-A-1.json",
        r#"{"id":"T-A-1","size":"s","created_unix":1795000000}"#,
    );
    assert!(run("feat: a\n\nTask: T-A-1\n", &[]).status.success());
    assert!(
        run("chore: a comment line\n# Task: T-Z-9\n\nTask: T-A-1\n", &[])
            .status
            .success()
    );

    // Claimed here, from another repository's queue: the claim is yours and covers the change.
    fx.claim("T-B-2", "alpha", &["src"]);
    let mine = run("feat: a\n\nTask: T-B-2\n", &[("SUSI_AGENT", "Alpha")]);
    assert!(mine.status.success(), "{}", err(&mine));
    let theirs = run("feat: a\n\nTask: T-B-2\n", &[("SUSI_AGENT", "beta")]);
    assert!(!theirs.status.success());
    assert!(
        err(&theirs).contains("claimed by alpha"),
        "{}",
        err(&theirs)
    );
    fx.git(&work, &["add", "docs/b.md"]);
    let outside = run("feat: a\n\nTask: T-B-2\n", &[("SUSI_AGENT", "alpha")]);
    assert!(!outside.status.success());
    assert!(err(&outside).contains("docs/b.md"), "{}", err(&outside));

    // A task recorded but not claimed keeps off paths another agent's live claim holds on
    // another open task; its owner, and a claim on a task no longer open, stop nothing.
    fx.git(&work, &["reset", "-q"]);
    fx.git(&work, &["add", "src/a.rs"]);
    fx.write(
        ".agents/tasks/T-A-3.json",
        r#"{"id":"T-A-3","size":"s","created_unix":1795000000}"#,
    );
    fx.claim("T-A-3", "alpha", &["src/"]);
    let inside = run("feat: a\n\nTask: T-A-1\n", &[("SUSI_AGENT", "beta")]);
    assert!(!inside.status.success());
    assert!(
        err(&inside).contains("src/a.rs is inside src/, which alpha claims for T-A-3"),
        "{}",
        err(&inside)
    );
    let owner = run("feat: a\n\nTask: T-A-1\n", &[("SUSI_AGENT", "alpha")]);
    assert!(owner.status.success(), "{}", err(&owner));
    std::fs::remove_file(work.join(".agents/tasks/T-A-3.json")).unwrap();
    let closed = run("feat: a\n\nTask: T-A-1\n", &[("SUSI_AGENT", "beta")]);
    assert!(closed.status.success(), "{}", err(&closed));

    // A commit of task records alone owes nothing.
    fx.git(&work, &["reset", "-q"]);
    fx.git(&work, &["add", ".agents/tasks/T-A-1.json"]);
    assert!(run("chore(tasks): add T-A-1\n", &[]).status.success());
}

#[test]
fn the_hooks_check_the_index_being_committed_by_commit_a_and_commit_path() {
    let fx = Fixture::new("index");
    let work = fx.work();
    fx.write("docs/b.md", "b\n");
    fx.git(&work, &["add", "-A"]);
    fx.git(&work, &["commit", "-q", "-m", "docs"]);
    fx.git(&work, &["push", "-q", "origin", "HEAD:main"]);

    // `git commit -a` stages a tracked file into a temporary index: pre-commit checks that one.
    fx.write("first.txt", &format!("token = ghp_{}\n", "a".repeat(36)));
    let all = fx.commit_through(&["pre-commit"], &["-q", "-a", "-m", "feat: x"], &[]);
    assert!(!all.status.success(), "a secret went in with commit -a");
    assert!(
        err(&all).contains("Secrets never enter source"),
        "{}",
        err(&all)
    );
    fx.git(&work, &["checkout", "--", "first.txt"]);

    // `git commit <path>` commits that path alone, whatever else is staged: commit-msg checks
    // the claim's scope against what is committed.
    fx.claim("T-B-2", "alpha", &["src"]);
    fx.write("src/a.rs", "pub fn a() {}\n");
    fx.git(&work, &["add", "src/a.rs"]);
    fx.write("docs/b.md", "b, changed\n");
    let path = fx.commit_through(
        &["commit-msg"],
        &["-q", "-m", "feat: x\n\nTask: T-B-2", "--", "docs/b.md"],
        &[("SUSI_AGENT", "alpha")],
    );
    assert!(
        !path.status.success(),
        "a file outside the claim went in with commit <path>"
    );
    assert!(err(&path).contains("docs/b.md"), "{}", err(&path));
    let scoped = fx.commit_through(
        &["commit-msg"],
        &["-q", "-m", "feat: x\n\nTask: T-B-2", "--", "src/a.rs"],
        &[("SUSI_AGENT", "alpha")],
    );
    assert!(scoped.status.success(), "{}", err(&scoped));
}

#[test]
fn pre_push_lets_through_only_main_agent_refs_release_tags_and_records() {
    let fx = Fixture::new("pre-push");
    let work = fx.work();
    let first = fx.git(&work, &["rev-parse", "HEAD"]);
    fx.write("second.txt", "second\n");
    fx.git(&work, &["add", "-A"]);
    fx.git(&work, &["commit", "-q", "-m", "second"]);
    let second = fx.git(&work, &["rev-parse", "HEAD"]);
    let blob = fx.git_out(&work, &["hash-object", "-w", "--stdin"], Some(b"{}"));
    let push = |records: &[(&str, &str, &str)]| {
        let input: String = records
            .iter()
            .map(|(local, remote_ref, remote)| format!("x {local} {remote_ref} {remote}\n"))
            .collect();
        fx.hook(&work, &["pre-push", "origin"], &input, &[])
    };
    let ok = |records: &[(&str, &str, &str)]| {
        let out = push(records);
        assert!(out.status.success(), "{records:?}: {}", err(&out));
    };
    let refused = |records: &[(&str, &str, &str)], why: &str| {
        let out = push(records);
        assert!(!out.status.success(), "{records:?} passed");
        assert!(err(&out).contains(why), "{records:?}: {}", err(&out));
    };

    ok(&[(&second, "refs/heads/main", &first)]);
    refused(&[(&first, "refs/heads/main", &second)], "no force pushes");
    refused(&[(ZERO, "refs/heads/main", &first)], "never deleted");
    refused(&[(&second, "refs/heads/feature", ZERO)], "only main");
    ok(&[(&second, "refs/agents/alpha", &first)]);
    ok(&[(ZERO, "refs/agents/alpha", &first)]);
    refused(&[(&second, "refs/agents/a/b", ZERO)], "one segment");
    ok(&[(&second, "refs/tags/v1.2.3", ZERO)]);
    refused(&[(&second, "refs/tags/v1.2.3", &first)], "created once");
    refused(&[(&second, "refs/tags/snapshot-1", ZERO)], "release tag");
    ok(&[(&blob, "refs/claims/T-A-1", ZERO)]);
    refused(&[(&second, "refs/claims/T-A-1", ZERO)], "must name a blob");
    ok(&[(&blob, "refs/board/items/7", ZERO)]);
    refused(&[(&blob, "refs/board/items/7", &blob)], "append-only");
    refused(
        &[(&blob, "refs/board/items/07", ZERO)],
        "refs/board/items/<n>",
    );
    refused(
        &[(&second, "refs/inbox/a/b", ZERO)],
        "unsupported ref namespace",
    );

    // Batched multi-ref pre-push (as `backup-push` sends for `refs/board/*`): annotated release
    // tag, agent ref, claim blob, and 50 Board blobs pass together; a commit disguised as a Board
    // item in the middle of a batch is still refused.
    fx.git(&work, &["tag", "-a", "v2.0.0", "-m", "release", &second]);
    let annotated = fx.git(&work, &["rev-parse", "refs/tags/v2.0.0"]);
    let mut batch: Vec<(String, String, String)> = vec![
        (
            second.clone(),
            "refs/agents/alpha".to_owned(),
            first.clone(),
        ),
        (annotated, "refs/tags/v2.0.0".to_owned(), ZERO.to_owned()),
        (
            blob.clone(),
            "refs/claims/T-A-2".to_owned(),
            ZERO.to_owned(),
        ),
    ];
    for n in 1..=50 {
        batch.push((
            blob.clone(),
            format!("refs/board/items/{n}"),
            ZERO.to_owned(),
        ));
    }
    let batch_refs: Vec<(&str, &str, &str)> = batch
        .iter()
        .map(|(l, r, o)| (l.as_str(), r.as_str(), o.as_str()))
        .collect();
    ok(&batch_refs);
    batch.push((
        second.clone(),
        "refs/board/items/51".to_owned(),
        ZERO.to_owned(),
    ));
    let bad_batch: Vec<(&str, &str, &str)> = batch
        .iter()
        .map(|(l, r, o)| (l.as_str(), r.as_str(), o.as_str()))
        .collect();
    refused(&bad_batch, "must name a blob");
}

#[test]
fn a_public_repository_is_pushed_only_through_its_firewall() {
    let fx = Fixture::new("firewall");
    let work = fx.work();
    let first = fx.git(&work, &["rev-parse", "HEAD"]);
    fx.write(".susi-repo-role", "public-core\n");
    fx.write("clean.txt", "nothing private\n");
    fx.git(&work, &["add", "clean.txt"]);
    fx.git(&work, &["commit", "-q", "-m", "clean"]);
    let clean = fx.git(&work, &["rev-parse", "HEAD"]);
    let push = |local: &str, remote: &str| {
        let input = format!("refs/heads/main {local} refs/heads/main {remote}\n");
        fx.hook(&work, &["pre-push", "origin"], &input, &[])
    };

    let unguarded = push(&clean, &first);
    assert!(
        !unguarded.status.success(),
        "a public push with no firewall named passed"
    );
    assert!(
        err(&unguarded).contains("pushed only through its firewall"),
        "{}",
        err(&unguarded)
    );

    // A stand-in for the firewall Susi keeps: it refuses a made-up mark and notes what it read.
    let seen = fx.root.join("firewall-input.txt");
    let script = fx.root.join("firewall.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nwhile read old new ref; do echo \"$old $new $ref\" >> '{}'; if git grep -q MADE-UP-TEST-MARK \"$new\" -- .; then echo \"REJECTED: test mark in $ref\" >&2; exit 1; fi; done\nexit 0\n",
            seen.display()
        ),
    )
    .unwrap();
    fx.git(
        &work,
        &["config", "susi.publicFirewall", script.to_str().unwrap()],
    );
    let passed = push(&clean, &first);
    assert!(passed.status.success(), "{}", err(&passed));
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap().trim(),
        format!("{first} {clean} refs/heads/main"),
        "the firewall reads what a server's pre-receive reads"
    );

    fx.write("leak.txt", "MADE-UP-TEST-MARK\n");
    fx.git(&work, &["add", "leak.txt"]);
    fx.git(&work, &["commit", "-q", "-m", "leak"]);
    let leak = fx.git(&work, &["rev-parse", "HEAD"]);
    let refused = push(&leak, &clean);
    assert!(
        !refused.status.success(),
        "the firewall's refusal was ignored"
    );
    assert!(
        err(&refused).contains("test mark in refs/heads/main"),
        "{}",
        err(&refused)
    );
}

#[test]
fn post_checkout_lists_finished_worktrees_when_a_new_one_is_added() {
    let fx = Fixture::new("post-checkout");
    let work = fx.work();
    let done = fx.root.join("wt-done");
    fx.git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "a/done",
            done.to_str().unwrap(),
        ],
    );
    let fresh = fx.root.join("wt-fresh");
    fx.git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "a/fresh",
            fresh.to_str().unwrap(),
        ],
    );
    let head = fx.git(&fresh, &["rev-parse", "HEAD"]);
    let added = fx.hook(&fresh, &["post-checkout", ZERO, &head, "1"], "", &[]);
    assert!(added.status.success());
    assert!(err(&added).contains("wt-done"), "{}", err(&added));
    let switched = fx.hook(&fresh, &["post-checkout", &head, &head, "1"], "", &[]);
    assert!(switched.status.success());
    assert!(
        err(&switched).is_empty(),
        "only a new worktree is advised: {}",
        err(&switched)
    );
}

#[test]
fn isolation_refuses_a_shared_or_checkout_home_and_one_home_for_two_worktrees() {
    let fx = Fixture::new("isolation");
    let work = fx.work();
    fx.write("a.txt", "a\n");
    fx.git(&work, &["add", "-A"]);
    let unset = fx.hook(&work, &["pre-commit", "--isolation"], "", &[]);
    assert!(!unset.status.success());
    assert!(
        err(&unset).contains("SUSI_HOME is unset"),
        "{}",
        err(&unset)
    );
    let inside = work.join("state");
    let inside = fx.hook(
        &work,
        &["pre-commit", "--isolation"],
        "",
        &[("SUSI_HOME", inside.to_str().unwrap())],
    );
    assert!(!inside.status.success());
    assert!(
        err(&inside).contains("inside the checkout"),
        "{}",
        err(&inside)
    );
    let shared = fx.root.join(".susi");
    let shared = fx.hook(
        &work,
        &["pre-commit", "--isolation"],
        "",
        &[("SUSI_HOME", shared.to_str().unwrap())],
    );
    assert!(!shared.status.success());
    assert!(err(&shared).contains("shared default"), "{}", err(&shared));

    let home = fx.root.join("agent-home");
    std::fs::create_dir_all(&home).unwrap();
    let own = fx.hook(
        &work,
        &["pre-commit", "--isolation"],
        "",
        &[("SUSI_HOME", home.to_str().unwrap())],
    );
    assert!(own.status.success(), "{}", err(&own));
    assert!(home.join(".agent-isolation").is_file());

    let other = fx.root.join("wt-other");
    fx.git(
        &work,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "a/other",
            other.to_str().unwrap(),
        ],
    );
    std::fs::write(other.join("b.txt"), "b\n").unwrap();
    fx.git(&other, &["add", "-A"]);
    let second = fx.hook(
        &other,
        &["pre-commit", "--isolation"],
        "",
        &[("SUSI_HOME", home.to_str().unwrap())],
    );
    assert!(!second.status.success());
    assert!(
        err(&second).contains("was claimed by the worktree"),
        "{}",
        err(&second)
    );
}

#[test]
fn isolation_refuses_shared_home_across_separate_clones_and_reclaims_when_deleted() {
    let fx = Fixture::new("isolation-separate-clones");
    let clone_a = fx.root.join("clone-a");
    let clone_b = fx.root.join("clone-b");
    fx.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--template=",
            "origin.git",
            clone_a.to_str().unwrap(),
        ],
    );
    fx.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--template=",
            "origin.git",
            clone_b.to_str().unwrap(),
        ],
    );
    let home = fx.root.join("shared-home");
    std::fs::create_dir_all(&home).unwrap();

    let first = fx.hook(
        &clone_a,
        &["pre-commit", "--isolation"],
        "",
        &[("SUSI_HOME", home.to_str().unwrap())],
    );
    assert!(first.status.success(), "{}", err(&first));

    // A separate clone (not a linked worktree) must not reuse a live clone's SUSI_HOME.
    let second = fx.hook(
        &clone_b,
        &["pre-commit", "--isolation"],
        "",
        &[("SUSI_HOME", home.to_str().unwrap())],
    );
    assert!(!second.status.success());
    assert!(
        err(&second).contains("was claimed by the worktree"),
        "{}",
        err(&second)
    );

    // Once the owning clone is removed, the stale marker must not permanently block reuse.
    std::fs::remove_dir_all(&clone_a).unwrap();
    let reclaimed = fx.hook(
        &clone_b,
        &["pre-commit", "--isolation"],
        "",
        &[("SUSI_HOME", home.to_str().unwrap())],
    );
    assert!(reclaimed.status.success(), "{}", err(&reclaimed));
}
