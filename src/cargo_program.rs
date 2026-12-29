// SPDX-License-Identifier: Apache-2.0
//! Direct `cargo` and `rustfmt` process resolution on Windows (and windowless spawning),
//! bypassing `rustup.exe` `.cargo/bin` proxy shims when the first `cargo` on `PATH` is the
//! user's rustup shim.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq, Eq)]
struct ToolchainBins {
    cargo: PathBuf,
    bin_dir: PathBuf,
    rustfmt: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    work: PathBuf,
    path: Option<OsString>,
    cargo_home: Option<OsString>,
    rustup_home: Option<OsString>,
    rustup_toolchain: Option<OsString>,
}

static CACHE: OnceLock<Mutex<HashMap<CacheKey, Option<ToolchainBins>>>> = OnceLock::new();

/// Suppresses console window creation for child processes on Windows.
pub fn without_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// Returns a `Command` for `cargo` running in `work`, bypassing `.cargo/bin` rustup shims
/// whenever `cargo` on `PATH` resolves to the active `CARGO_HOME/bin` shim directory.
pub fn command(work: &Path) -> Command {
    let mut cmd = if let Some(bins) = resolve_for(work) {
        let mut cmd = Command::new(&bins.cargo);
        if let Some(joined) =
            prepend_bin_to_path(&bins.bin_dir, std::env::var_os("PATH").as_deref())
        {
            cmd.env("PATH", joined);
        }
        cmd.env("CARGO", &bins.cargo);
        cmd
    } else {
        Command::new("cargo")
    };
    cmd.current_dir(work);
    without_window(&mut cmd);
    cmd
}

pub(crate) fn should_bypass_sccache(
    rustc_wrapper: Option<&OsStr>,
    cargo_build_wrapper: Option<&OsStr>,
    gates_sccache: Option<&OsStr>,
) -> bool {
    if gates_sccache.is_some_and(|v| v == "1") || cargo_build_wrapper.is_some_and(|v| !v.is_empty())
    {
        return false;
    }
    match rustc_wrapper {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => is_sccache_binary(v),
    }
}

fn is_sccache_binary(path: &OsStr) -> bool {
    Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("sccache"))
}

fn active_sccache_binary(
    rustc_wrapper: Option<&OsStr>,
    cargo_build_wrapper: Option<&OsStr>,
    sccache_exe: Option<&OsStr>,
    allow_exe_fallback: bool,
) -> Option<PathBuf> {
    let explicit = cargo_build_wrapper
        .filter(|v| !v.is_empty())
        .or_else(|| rustc_wrapper.filter(|v| !v.is_empty()));
    if let Some(wrapper) = explicit {
        return is_sccache_binary(wrapper).then(|| PathBuf::from(wrapper));
    }
    if allow_exe_fallback {
        if let Some(exe) = sccache_exe.filter(|v| !v.is_empty()) {
            let path = PathBuf::from(exe);
            if is_sccache_binary(exe) && path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

pub(crate) fn args_use_release_profile(args: &[&str]) -> bool {
    args.contains(&"--release")
        || args.contains(&"--profile=release")
        || args.windows(2).any(|w| w == ["--profile", "release"])
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path
}

fn plain_canonical_path(path: &Path) -> PathBuf {
    strip_windows_verbatim(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn normalize_basedir_key(path: &Path) -> String {
    let plain = plain_canonical_path(path);
    let mut s = plain.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) {
        s.make_ascii_lowercase();
    }
    s
}

pub(crate) fn parse_sccache_basedirs(stats: &str) -> Vec<PathBuf> {
    for line in stats.lines() {
        let Some(rest) = line.trim_start().strip_prefix("Base directories") else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() || rest == "(none)" {
            return Vec::new();
        }
        return rest
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty() && *part != "(none)")
            .map(PathBuf::from)
            .collect();
    }
    Vec::new()
}

pub(crate) fn sccache_basedirs_cover(basedirs: &[PathBuf], work: &Path) -> bool {
    let target = normalize_basedir_key(work);
    basedirs
        .iter()
        .any(|entry| normalize_basedir_key(entry) == target)
}

pub(crate) fn merge_sccache_basedirs(
    work: &Path,
    server_dirs: &[PathBuf],
    existing: Option<&OsStr>,
) -> Option<OsString> {
    let base = plain_canonical_path(work);
    let mut dirs = vec![base.clone()];
    let mut seen = vec![normalize_basedir_key(&base)];
    let mut push_unique = |entry: PathBuf| {
        if entry.as_os_str().is_empty() {
            return;
        }
        let key = normalize_basedir_key(&entry);
        if !seen.contains(&key) {
            seen.push(key);
            dirs.push(entry);
        }
    };
    for entry in server_dirs {
        push_unique(entry.clone());
    }
    if let Some(existing) = existing.filter(|v| !v.is_empty()) {
        for entry in std::env::split_paths(existing) {
            push_unique(entry);
        }
    }
    std::env::join_paths(dirs).ok()
}

pub(crate) fn join_sccache_basedirs(work: &Path, existing: Option<&OsStr>) -> Option<OsString> {
    merge_sccache_basedirs(work, &[], existing)
}

/// Ensures the running `sccache` daemon (if used) was started with `work` in its
/// `SCCACHE_BASEDIRS`, because `sccache` reads `SCCACHE_BASEDIRS` only at daemon startup.
#[cfg(not(test))]
fn ensure_sccache_server_basedirs(sccache: &Path, work: &Path, existing: Option<&OsStr>) {
    static SERVER_SYNC: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = SERVER_SYNC
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut stats_cmd = Command::new(sccache);
    stats_cmd
        .arg("--show-stats")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    without_window(&mut stats_cmd);
    let (running, server_dirs) = match stats_cmd.output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            (true, parse_sccache_basedirs(&text))
        }
        _ => (false, Vec::new()),
    };
    if running && sccache_basedirs_cover(&server_dirs, work) {
        return;
    }
    let Some(merged) = merge_sccache_basedirs(work, &server_dirs, existing) else {
        return;
    };
    if running {
        let mut stop_cmd = Command::new(sccache);
        stop_cmd
            .arg("--stop-server")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        without_window(&mut stop_cmd);
        let _ = stop_cmd.status();
    }
    let mut start_cmd = Command::new(sccache);
    start_cmd
        .arg("--start-server")
        .env("SCCACHE_BASEDIRS", &merged)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    without_window(&mut start_cmd);
    let _ = start_cmd.status();
}

#[cfg(test)]
fn ensure_sccache_server_basedirs(_sccache: &Path, _work: &Path, _existing: Option<&OsStr>) {}

/// Disables `sccache` wrapper overhead for incremental dev/test Cargo invocations unless
/// explicitly forced, and ensures active `sccache` runs enable `SCCACHE_EXE` for release builds
/// and cover `work` in the running `sccache` daemon's `SCCACHE_BASEDIRS` so cross-worktree builds
/// hit the shared cache.
struct SccacheEnv<'a> {
    rustc_wrapper: Option<&'a OsStr>,
    cargo_build_wrapper: Option<&'a OsStr>,
    gates_sccache: Option<&'a OsStr>,
    sccache_exe: Option<&'a OsStr>,
    existing_basedirs: Option<&'a OsStr>,
}

pub(crate) fn configure_sccache(cmd: &mut Command, work: &Path, args: &[&str]) {
    let rustc_wrapper = std::env::var_os("RUSTC_WRAPPER");
    let cargo_build_wrapper = std::env::var_os("CARGO_BUILD_RUSTC_WRAPPER");
    let gates_sccache = std::env::var_os("SUSI_GATES_SCCACHE");
    let sccache_exe = std::env::var_os("SCCACHE_EXE");
    let existing_basedirs = std::env::var_os("SCCACHE_BASEDIRS");
    configure_sccache_with_env(
        cmd,
        work,
        args,
        &SccacheEnv {
            rustc_wrapper: rustc_wrapper.as_deref(),
            cargo_build_wrapper: cargo_build_wrapper.as_deref(),
            gates_sccache: gates_sccache.as_deref(),
            sccache_exe: sccache_exe.as_deref(),
            existing_basedirs: existing_basedirs.as_deref(),
        },
    );
}

fn configure_sccache_with_env(cmd: &mut Command, work: &Path, args: &[&str], env: &SccacheEnv<'_>) {
    let is_release = args_use_release_profile(args);
    if !is_release
        && should_bypass_sccache(
            env.rustc_wrapper,
            env.cargo_build_wrapper,
            env.gates_sccache,
        )
    {
        cmd.env_remove("RUSTC_WRAPPER");
        cmd.env("CARGO_BUILD_RUSTC_WRAPPER", "");
    } else {
        if let Some(sccache) = active_sccache_binary(
            env.rustc_wrapper,
            env.cargo_build_wrapper,
            env.sccache_exe,
            is_release,
        ) {
            if env.rustc_wrapper.is_none_or(OsStr::is_empty)
                && env.cargo_build_wrapper.is_none_or(OsStr::is_empty)
            {
                if env.cargo_build_wrapper.is_some_and(OsStr::is_empty) {
                    cmd.env_remove("CARGO_BUILD_RUSTC_WRAPPER");
                }
                cmd.env("RUSTC_WRAPPER", &sccache);
            }
            ensure_sccache_server_basedirs(&sccache, work, env.existing_basedirs);
        }
        if let Some(joined) = join_sccache_basedirs(work, env.existing_basedirs) {
            cmd.env("SCCACHE_BASEDIRS", joined);
        }
    }
}

/// Returns a `Command` for `rustfmt` running in `work`, using the toolchain's sibling
/// `rustfmt` binary directly when resolved.
pub fn rustfmt_command(work: &Path) -> Command {
    let mut cmd = if let Some(rustfmt) = resolve_for(work).and_then(|bins| bins.rustfmt) {
        Command::new(rustfmt)
    } else {
        Command::new("rustfmt")
    };
    cmd.current_dir(work);
    without_window(&mut cmd);
    cmd
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_owned()
    }
}

fn home_dir() -> Option<PathBuf> {
    crate::agent::home_dir()
}

fn cargo_home_bin(cargo_home: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    let base = match cargo_home.filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => home?.join(".cargo"),
    };
    Some(base.join("bin"))
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

fn first_program_dir(program: &str, path: &OsStr) -> Option<PathBuf> {
    let file = exe_name(program);
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .find(|dir| dir.join(&file).is_file())
}

pub(crate) fn should_bypass_shim(
    path: Option<&OsStr>,
    cargo_home: Option<&OsStr>,
    home: Option<&Path>,
) -> bool {
    let (Some(path), Some(shim_dir)) = (path, cargo_home_bin(cargo_home, home)) else {
        return false;
    };
    let Some(first_dir) = first_program_dir("cargo", path) else {
        return false;
    };
    paths_equal(&first_dir, &shim_dir)
}

fn path_matches_canonical(entry: &Path, target: &Path, target_canonical: Option<&Path>) -> bool {
    if let (Some(ct), Ok(ce)) = (target_canonical, std::fs::canonicalize(entry)) {
        return ce == ct;
    }
    if cfg!(windows) {
        entry
            .to_string_lossy()
            .eq_ignore_ascii_case(&target.to_string_lossy())
    } else {
        entry == target
    }
}

fn prepend_bin_to_path(bin_dir: &Path, existing: Option<&OsStr>) -> Option<OsString> {
    let Some(existing) = existing.filter(|v| !v.is_empty()) else {
        return Some(bin_dir.as_os_str().to_os_string());
    };
    let bin_canon = std::fs::canonicalize(bin_dir).ok();
    let mut entries: Vec<PathBuf> = std::env::split_paths(existing).collect();
    if entries
        .first()
        .is_some_and(|first| path_matches_canonical(first, bin_dir, bin_canon.as_deref()))
    {
        return None;
    }
    entries.retain(|entry| !path_matches_canonical(entry, bin_dir, bin_canon.as_deref()));
    let mut updated = Vec::with_capacity(entries.len() + 1);
    updated.push(bin_dir.to_path_buf());
    updated.extend(entries);
    std::env::join_paths(updated).ok()
}

fn has_toolchain_override_file(work: &Path) -> bool {
    work.ancestors().any(|dir| {
        dir.join("rust-toolchain.toml").is_file() || dir.join("rust-toolchain").is_file()
    })
}

fn toolchain_from_env(work: &Path) -> Option<ToolchainBins> {
    if has_toolchain_override_file(work) {
        return None;
    }
    if std::env::var_os("RUSTUP_TOOLCHAIN").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let cargo = PathBuf::from(std::env::var_os("CARGO")?);
    if !cargo.is_file() {
        return None;
    }
    let bin_dir = cargo.parent()?.to_path_buf();
    if !bin_dir.join(exe_name("rustc")).is_file() {
        return None;
    }
    let rustfmt = bin_dir.join(exe_name("rustfmt"));
    Some(ToolchainBins {
        cargo,
        bin_dir,
        rustfmt: rustfmt.is_file().then_some(rustfmt),
    })
}

fn resolve_via_rustup(work: &Path) -> Option<ToolchainBins> {
    let mut cmd = Command::new("rustup");
    cmd.args(["which", "cargo"])
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    without_window(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8(out.stdout).ok()?;
    let cargo = PathBuf::from(raw.trim());
    if !cargo.is_file() {
        return None;
    }
    let bin_dir = cargo.parent()?.to_path_buf();
    let rustfmt = bin_dir.join(exe_name("rustfmt"));
    Some(ToolchainBins {
        cargo,
        bin_dir,
        rustfmt: rustfmt.is_file().then_some(rustfmt),
    })
}

fn resolve_for(work: &Path) -> Option<ToolchainBins> {
    let path = std::env::var_os("PATH");
    let cargo_home = std::env::var_os("CARGO_HOME");
    let key = CacheKey {
        work: work.to_path_buf(),
        path: path.clone(),
        cargo_home: cargo_home.clone(),
        rustup_home: std::env::var_os("RUSTUP_HOME"),
        rustup_toolchain: std::env::var_os("RUSTUP_TOOLCHAIN"),
    };
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(found) = guard.get(&key) {
            return found.clone();
        }
    }
    let home = home_dir();
    let resolved = if should_bypass_shim(path.as_deref(), cargo_home.as_deref(), home.as_deref()) {
        toolchain_from_env(work).or_else(|| resolve_via_rustup(work))
    } else {
        None
    };
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 32 {
            guard.clear();
        }
        guard.insert(key, resolved.clone());
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_cargo_before_cargo_home_is_not_bypassed() {
        let root = std::env::temp_dir().join(format!("susi-tools-cargo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cargo_bin = root.join(".cargo/bin");
        let custom_bin = root.join("custom");
        std::fs::create_dir_all(&cargo_bin).unwrap();
        std::fs::create_dir_all(&custom_bin).unwrap();
        let exe = exe_name("cargo");
        std::fs::write(cargo_bin.join(&exe), b"").unwrap();
        std::fs::write(custom_bin.join(&exe), b"").unwrap();

        let shim_first = std::env::join_paths([&cargo_bin, &custom_bin]).unwrap();
        assert!(should_bypass_shim(
            Some(&shim_first),
            Some(root.join(".cargo").as_os_str()),
            Some(&root),
        ));

        let custom_first = std::env::join_paths([&custom_bin, &cargo_bin]).unwrap();
        assert!(!should_bypass_shim(
            Some(&custom_first),
            Some(root.join(".cargo").as_os_str()),
            Some(&root),
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepend_bin_places_toolchain_before_existing_without_duplicating() {
        let tc = PathBuf::from(if cfg!(windows) {
            r"C:\rustup\toolchains\stable\bin"
        } else {
            "/rustup/toolchains/stable/bin"
        });
        let cargo_bin = PathBuf::from(if cfg!(windows) {
            r"C:\Users\u\.cargo\bin"
        } else {
            "/home/u/.cargo/bin"
        });
        let existing = std::env::join_paths([&cargo_bin, &tc]).unwrap();
        let joined = prepend_bin_to_path(&tc, Some(&existing)).unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parts, vec![tc.clone(), cargo_bin]);
        assert_eq!(prepend_bin_to_path(&tc, Some(&joined)), None);
    }

    #[test]
    fn args_use_release_profile_detects_release_flags() {
        assert!(!args_use_release_profile(&["build", "--workspace"]));
        assert!(!args_use_release_profile(&["nextest", "run"]));
        assert!(args_use_release_profile(&["build", "--release"]));
        assert!(args_use_release_profile(&["build", "--profile=release"]));
        assert!(args_use_release_profile(&["build", "--profile", "release"]));
    }

    #[test]
    fn join_sccache_basedirs_prepends_checkout_root_without_duplicating() {
        let root = std::env::temp_dir().join(format!("susi-tools-sccache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let parent = root.join("agent");
        let worktree = parent.join("wt-1");
        std::fs::create_dir_all(&worktree).unwrap();

        let joined = join_sccache_basedirs(&worktree, Some(parent.as_os_str())).unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parts.len(), 2);
        assert!(paths_equal(&parts[0], &worktree));
        assert!(paths_equal(&parts[1], &parent));

        let deduped = join_sccache_basedirs(&worktree, Some(&joined)).unwrap();
        assert_eq!(std::env::split_paths(&deduped).count(), 2);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn should_bypass_sccache_ignores_empty_cargo_build_wrapper() {
        assert!(should_bypass_sccache(
            Some(OsStr::new("sccache.exe")),
            Some(OsStr::new("")),
            None,
        ));
        assert!(!should_bypass_sccache(
            Some(OsStr::new("sccache.exe")),
            Some(OsStr::new("sccache.exe")),
            None,
        ));
        assert!(!should_bypass_sccache(
            Some(OsStr::new("sccache.exe")),
            None,
            Some(OsStr::new("1")),
        ));
    }

    #[test]
    fn parse_and_cover_sccache_basedirs_handles_none_and_multiple_worktrees() {
        assert!(parse_sccache_basedirs("Base directories                (none)\n").is_empty());
        let (stats, covered, missing) = if cfg!(windows) {
            (
                "Cache location                  Local disk: \"C:/cache/sccache\"\n\
                 Base directories                c:/example/agent/demo-repo/, c:/example/agent/wt-1/\n",
                Path::new(r"C:\example\agent\wt-1"),
                Path::new(r"C:\example\agent\wt-2"),
            )
        } else {
            (
                "Cache location                  Local disk: \"/cache/sccache\"\n\
                 Base directories                /example/agent/demo-repo/, /example/agent/wt-1/\n",
                Path::new("/example/agent/wt-1"),
                Path::new("/example/agent/wt-2"),
            )
        };
        let parsed = parse_sccache_basedirs(stats);
        assert_eq!(parsed.len(), 2);
        assert!(sccache_basedirs_cover(&parsed, covered));
        assert!(!sccache_basedirs_cover(&parsed, missing));

        let merged = merge_sccache_basedirs(missing, &parsed, None).unwrap();
        assert_eq!(std::env::split_paths(&merged).count(), 3);
    }

    #[test]
    fn configure_sccache_clears_empty_cargo_build_wrapper_on_release() {
        let root =
            std::env::temp_dir().join(format!("susi-tools-sccache-release-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let fake_sccache = root.join(if cfg!(windows) {
            "sccache.exe"
        } else {
            "sccache"
        });
        std::fs::write(&fake_sccache, b"").unwrap();

        let mut release_cmd = Command::new("cargo");
        configure_sccache_with_env(
            &mut release_cmd,
            &root,
            &["build", "--release"],
            &SccacheEnv {
                rustc_wrapper: None,
                cargo_build_wrapper: Some(OsStr::new("")),
                gates_sccache: None,
                sccache_exe: Some(fake_sccache.as_os_str()),
                existing_basedirs: None,
            },
        );
        let envs: Vec<(OsString, Option<OsString>)> = release_cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert!(envs.contains(&(
            OsString::from("RUSTC_WRAPPER"),
            Some(fake_sccache.into_os_string()),
        )));
        assert!(envs.contains(&(OsString::from("CARGO_BUILD_RUSTC_WRAPPER"), None)));

        let mut dev_cmd = Command::new("cargo");
        configure_sccache_with_env(
            &mut dev_cmd,
            &root,
            &["test"],
            &SccacheEnv {
                rustc_wrapper: Some(OsStr::new("sccache")),
                cargo_build_wrapper: None,
                gates_sccache: None,
                sccache_exe: None,
                existing_basedirs: None,
            },
        );
        let dev_envs: Vec<(OsString, Option<OsString>)> = dev_cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert!(dev_envs.contains(&(OsString::from("RUSTC_WRAPPER"), None)));
        assert!(dev_envs.contains(&(
            OsString::from("CARGO_BUILD_RUSTC_WRAPPER"),
            Some(OsString::new()),
        )));

        let _ = std::fs::remove_dir_all(&root);
    }
}
