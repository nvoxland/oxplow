//! Finding a binary this build made. The app ships its sidecars beside its
//! executable; in development they are built into `target/<profile>/`,
//! while a test binary runs from below it — `target/<profile>/deps/`, or
//! with newer cargo `target/<profile>/build/<pkg>/<hash>/out/`. So a
//! binary is looked for beside the executable, then in each folder above.

use std::path::{Path, PathBuf};

/// The first file `name` in `dir` or a folder above it.
pub fn beside_or_above(dir: &Path, name: &str) -> Option<PathBuf> {
    dir.ancestors()
        .map(|d| d.join(name))
        .find(|candidate| candidate.is_file())
}

/// [`beside_or_above`] the running executable's folder.
pub fn built(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    beside_or_above(exe.parent()?, name)
}

/// The `cargo build` arguments that put a binary where the test binary in
/// `exe_dir` was built (`<target>/<profile>/deps/`, or
/// `<target>/<profile>/build/<pkg>/<hash>/out/`): its target dir, and
/// `--release` for a release build. `None` outside a cargo target dir.
pub fn build_args_for(exe_dir: &Path) -> Option<Vec<String>> {
    let profile = exe_dir
        .ancestors()
        .find(|d| {
            matches!(
                d.file_name().and_then(|n| n.to_str()),
                Some("deps" | "build")
            )
        })?
        .parent()?;
    let target = profile.parent()?;
    let mut args = vec![
        "--target-dir".to_string(),
        target.to_string_lossy().into_owned(),
    ];
    if profile.file_name().and_then(|n| n.to_str()) == Some("release") {
        args.push("--release".into());
    }
    Some(args)
}

/// [`build_args_for`] the running executable's folder.
pub fn build_args() -> Vec<String> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| build_args_for(exe.parent()?))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binary_is_found_beside_an_executable_or_above_a_test_binary() {
        let target = tempfile::tempdir().unwrap();
        let profile = target.path().join("debug");
        let deps = profile.join("deps");
        let out = profile.join("build/oxplow-app/abc123/out");
        std::fs::create_dir_all(&deps).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(profile.join("tool"), "").unwrap();
        for dir in [&profile, &deps, &out] {
            assert_eq!(beside_or_above(dir, "tool"), Some(profile.join("tool")));
        }
        assert_eq!(beside_or_above(&out, "missing"), None);
    }

    /// A test binary's build of another binary goes where the test was
    /// built (`--target-dir`, `--release`): under `cargo llvm-cov` that is
    /// `target/llvm-cov-target`, not cargo's default.
    #[test]
    fn a_test_binary_names_the_target_dir_and_profile_it_was_built_into() {
        let target = Path::new("/w/target/llvm-cov-target");
        let deps = target.join("debug/deps");
        let out = target.join("release/build/oxplow-app/abc123/out");
        assert_eq!(
            build_args_for(&deps),
            Some(vec![
                "--target-dir".into(),
                target.to_string_lossy().into_owned()
            ])
        );
        assert_eq!(
            build_args_for(&out),
            Some(vec![
                "--target-dir".into(),
                target.to_string_lossy().into_owned(),
                "--release".into()
            ])
        );
        assert_eq!(build_args_for(Path::new("/usr/bin")), None);
    }
}
