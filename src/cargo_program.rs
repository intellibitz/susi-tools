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
    if gates_sccache.is_some_and(|v| v == "1") || cargo_build_wrapper.is_some() {
        return false;
    }
    match rustc_wrapper {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => Path::new(v)
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("sccache")),
    }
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

pub(crate) fn join_sccache_basedirs(work: &Path, existing: Option<&OsStr>) -> Option<OsString> {
    let base =
        strip_windows_verbatim(std::fs::canonicalize(work).unwrap_or_else(|_| work.to_path_buf()));
    let mut dirs = vec![base.clone()];
    if let Some(existing) = existing.filter(|v| !v.is_empty()) {
        for entry in std::env::split_paths(existing) {
            if !entry.as_os_str().is_empty() && !paths_equal(&entry, &base) {
                dirs.push(entry);
            }
        }
    }
    std::env::join_paths(dirs).ok()
}

pub(crate) fn prepend_sccache_basedir(cmd: &mut Command, work: &Path) {
    if let Some(joined) =
        join_sccache_basedirs(work, std::env::var_os("SCCACHE_BASEDIRS").as_deref())
    {
        cmd.env("SCCACHE_BASEDIRS", joined);
    }
}

/// Disables `sccache` wrapper overhead for incremental dev/test Cargo invocations unless
/// explicitly forced, and ensures active `sccache` runs strip the exact checkout root `work` so
/// builds in distinct worktrees hit the shared cache.
pub(crate) fn configure_sccache(cmd: &mut Command, work: &Path, args: &[&str]) {
    if !args_use_release_profile(args)
        && should_bypass_sccache(
            std::env::var_os("RUSTC_WRAPPER").as_deref(),
            std::env::var_os("CARGO_BUILD_RUSTC_WRAPPER").as_deref(),
            std::env::var_os("SUSI_GATES_SCCACHE").as_deref(),
        )
    {
        cmd.env_remove("RUSTC_WRAPPER");
        cmd.env("CARGO_BUILD_RUSTC_WRAPPER", "");
    } else {
        prepend_sccache_basedir(cmd, work);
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
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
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

fn prepend_bin_to_path(bin_dir: &Path, existing: Option<&OsStr>) -> Option<OsString> {
    let Some(existing) = existing.filter(|v| !v.is_empty()) else {
        return Some(bin_dir.as_os_str().to_os_string());
    };
    let mut entries: Vec<PathBuf> = std::env::split_paths(existing).collect();
    if entries
        .first()
        .is_some_and(|first| paths_equal(first, bin_dir))
    {
        return None;
    }
    entries.retain(|entry| !paths_equal(entry, bin_dir));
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
    let home = home_dir();
    if !should_bypass_shim(path.as_deref(), cargo_home.as_deref(), home.as_deref()) {
        return None;
    }
    let key = CacheKey {
        work: work.to_path_buf(),
        path,
        cargo_home,
        rustup_home: std::env::var_os("RUSTUP_HOME"),
        rustup_toolchain: std::env::var_os("RUSTUP_TOOLCHAIN"),
    };
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(found) = guard.get(&key) {
            return found.clone();
        }
    }
    let resolved = toolchain_from_env(work).or_else(|| resolve_via_rustup(work));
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
}
