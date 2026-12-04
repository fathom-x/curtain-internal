//! Thin wrappers over the `git` command line. Curtain shells out to git so that it uses the
//! caller's own configuration, credentials, gpg and ssh setup.
use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output, Stdio};

pub fn command(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.current_dir(dir);
    // Inside a hook git exports the repository it is running in. Curtain works on two
    // repositories (the private one and the tree), so each call finds its own from `dir`.
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
        "GIT_COMMON_DIR",
    ] {
        c.env_remove(var);
    }
    // Never stop for a username and password: a credential helper or an SSH key answers, or
    // the command fails with a message curtain can act on.
    c.env("GIT_TERMINAL_PROMPT", "0");
    c
}

fn run<I, S>(dir: &Path, args: I) -> Result<Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    command(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("could not run git in {}", dir.display()))
}

/// Runs git and returns its stdout, trimmed of the final newline. Fails on a non-zero exit.
pub fn git<I, S>(dir: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let out = run(dir, &args)?;
    if !out.status.success() {
        let shown: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
        bail!(
            "git {} failed in {}: {}",
            shown.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    while s.ends_with('\n') {
        s.pop();
    }
    Ok(s)
}

/// Runs git and returns stdout only when it succeeded with non-empty output.
pub fn try_git<I, S>(dir: &Path, args: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let out = run(dir, args).ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// True when git exits zero.
pub fn ok<I, S>(dir: &Path, args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run(dir, args).map(|o| o.status.success()).unwrap_or(false)
}

/// Resolves a ref to a commit id, or None when it does not exist.
pub fn rev(dir: &Path, name: &str) -> Option<String> {
    try_git(
        dir,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ],
    )
}

pub fn is_ancestor(dir: &Path, a: &str, b: &str) -> bool {
    ok(dir, ["merge-base", "--is-ancestor", a, b])
}

pub fn short(sha: &str) -> &str {
    &sha[..sha.len().min(10)]
}
