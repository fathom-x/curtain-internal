//! `curtain setup`: prepare one clone for work in its public trees. Safe to re-run.
use crate::agents;
use crate::config::{self, Kind, Repo, Require, Tree, split_identity};
use crate::git;
use crate::signing::KeySpec;
use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};

pub const HOOKS: &[(&str, &str)] = &[
    ("commit-msg", "commit-msg"),
    // `git am` runs applypatch-msg, not commit-msg, on the message file; the same code serves.
    ("applypatch-msg", "commit-msg"),
    ("pre-push", "pre-push"),
];

/// The commit the private repository records for a tree: staged first, then committed.
pub fn recorded_pointer(repo: &Repo, tree: &Tree) -> Option<String> {
    let staged = git::try_git(&repo.root, ["ls-files", "-s", "--", &tree.path]);
    if let Some(line) = staged
        && let Some(rest) = line.strip_prefix("160000 ")
    {
        return rest.split_whitespace().next().map(str::to_string);
    }
    crate::check::pointer(repo, tree, "HEAD")
}

fn set_remote(dir: &Path, name: &str, url: &str) -> Result<()> {
    if git::ok(dir, ["remote", "get-url", name]) {
        git::git(dir, ["remote", "set-url", name, url])?;
    } else {
        git::git(dir, ["remote", "add", name, url])?;
    }
    Ok(())
}

/// Where the staging branches live: the private repository itself.
pub fn staging_url(repo: &Repo) -> Option<String> {
    std::env::var("CURTAIN_STAGING_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git::try_git(&repo.root, ["remote", "get-url", "origin"]))
}

/// Checks out a public tree and wires its two remotes.
///
///   origin    the private repository, restricted to the staging branches: where work is
///             pushed and reviewed
///   upstream  the public repository, fetch only; the sync workflow publishes
pub fn checkout(repo: &Repo, tree: &Tree) -> Result<()> {
    let dir = repo.tree_path(tree);
    let prefix = tree.prefix();
    let want = recorded_pointer(repo, tree);
    let fresh = !dir.join(".git").exists();
    if fresh {
        if want.is_none() {
            bail!(
                "{} is not a submodule of this repository yet: run `curtain init`",
                tree.path
            );
        }
        let _ = git::git(&repo.root, ["submodule", "init", "-q", "--", &tree.path]);
        std::fs::create_dir_all(&dir)?;
        git::git(&repo.root, ["init", "-q", &tree.path])?;
    }
    match staging_url(repo) {
        Some(url) => {
            set_remote(&dir, "origin", &url)?;
            git::git(
                &dir,
                [
                    "config",
                    "--replace-all",
                    "remote.origin.fetch",
                    &format!("+refs/heads/{prefix}*:refs/remotes/origin/{prefix}*"),
                ],
            )?;
            git::git(&dir, ["config", "remote.origin.tagOpt", "--no-tags"])?;
            git::git(&dir, ["fetch", "--quiet", "--prune", "origin"])
                .context("could not fetch the staging branches")?;
            if let Some(other) = staged_elsewhere(&dir, tree) {
                eprintln!(
                    "curtain setup: the private repository has no {prefix}{trunk} but has \
                     {other}{trunk}. Either set staging_prefix = \"{other}\" under [tree] in \
                     curtain.toml, or rename the staging branches to {prefix}* (see \
                     \"Renaming the staging branches\" in curtain's README)",
                    trunk = tree.trunk
                );
            }
        }
        None => eprintln!(
            "curtain setup: this repository has no origin remote yet, so {} has no staging \
             remote; run `curtain setup` again once it has one",
            tree.path
        ),
    }
    set_remote(&dir, "upstream", &tree.upstream)?;
    git::git(
        &dir,
        [
            "config",
            "remote.upstream.pushurl",
            "disabled://the-sync-workflow-publishes",
        ],
    )?;
    git::git(&dir, ["fetch", "--quiet", "--prune", "--tags", "upstream"])
        .with_context(|| format!("could not fetch {}", tree.upstream))?;
    if fresh && let Some(want) = &want {
        git::git(&dir, ["checkout", "--quiet", "--detach", want]).with_context(|| {
            format!(
                "the recorded commit {} of {} is on neither remote",
                git::short(want),
                tree.path
            )
        })?;
        let _ = git::git(&repo.root, ["submodule", "absorbgitdirs", "--", &tree.path]);
    }
    Ok(())
}

/// Another prefix the staging trunk sits under on origin, when it is not under the
/// configured one: a project from before the default became `internal/`, whose
/// `curtain.toml` never named its prefix.
fn staged_elsewhere(dir: &Path, tree: &Tree) -> Option<String> {
    let prefix = tree.prefix();
    let suffix = format!("/{}", tree.trunk);
    let heads = git::try_git(dir, ["ls-remote", "--heads", "origin"])?;
    let names: Vec<&str> = heads
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1)?.strip_prefix("refs/heads/"))
        .collect();
    if names
        .iter()
        .any(|n| *n == format!("{prefix}{}", tree.trunk))
    {
        return None;
    }
    names
        .iter()
        .filter_map(|n| n.strip_suffix(&suffix))
        .find(|p| !p.is_empty() && !p.contains('/'))
        .map(|p| format!("{p}/"))
}

pub fn hooks_dir(dir: &Path) -> Result<PathBuf> {
    let hooks = PathBuf::from(git::git(dir, ["rev-parse", "--git-path", "hooks"])?);
    Ok(if hooks.is_absolute() {
        hooks
    } else {
        dir.join(hooks)
    })
}

fn shim(hook: &str, runs: &str) -> String {
    format!(
        r#"#!/bin/sh
# {hook} hook of a public tree, installed by `curtain setup`. Do not edit: it is rewritten.
#
# Commits made here become public, so this hook fails closed: without curtain there is
# nothing to remove AI attribution or to check what a push adds.
bin=${{CURTAIN_BIN:-curtain}}
# .curtain/install.sh puts the pinned release here when it is not on PATH.
command -v "$bin" >/dev/null 2>&1 || bin="${{CURTAIN_INSTALL_DIR:-$HOME/.local/bin}}/curtain"
if ! command -v "$bin" >/dev/null 2>&1; then
  echo "curtain: not installed, so this {what} is refused (commits here become public)." >&2
  echo "curtain: install it from the private repository's root: sh .curtain/install.sh" >&2
  exit 1
fi
exec "$bin" hook {runs} "$@"
"#,
        what = if runs == "pre-push" { "push" } else { "commit" },
    )
}

pub fn install_hooks(dir: &Path) -> Result<PathBuf> {
    let hooks = hooks_dir(dir)?;
    std::fs::create_dir_all(&hooks)?;
    for (name, runs) in HOOKS {
        let path = hooks.join(name);
        std::fs::write(&path, shim(name, runs))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(hooks)
}

pub fn hooks_installed(dir: &Path) -> bool {
    hooks_dir(dir).is_ok_and(|h| {
        HOOKS.iter().all(|(name, _)| {
            std::fs::read_to_string(h.join(name)).is_ok_and(|s| s.contains("curtain"))
        })
    })
}

/// The listed person a tree's local identity belongs to, if it is one of them.
pub fn current_identity<'a>(repo: &'a Repo, dir: &Path) -> Option<&'a String> {
    let name = git::try_git(dir, ["config", "--local", "user.name"])?;
    let email = git::try_git(dir, ["config", "--local", "user.email"])?;
    let who = format!("{name} <{email}>");
    repo.config
        .humans()
        .find(|(_, c)| c.public.as_deref() == Some(who.as_str()))
        .map(|(n, _)| n)
}

fn set_identity(repo: &Repo, tree: &Tree, wanted: Option<&str>) -> Result<String> {
    let dir = repo.tree_path(tree);
    let humans: Vec<_> = repo.config.humans().map(|(n, _)| n.as_str()).collect();
    let name = match wanted {
        Some(w) => {
            let c = repo
                .config
                .contributors
                .get(w)
                .filter(|c| c.kind == Kind::Human);
            if c.is_none() {
                bail!(
                    "CURTAIN_IDENTITY={w} is not a person listed in {} (listed: {})",
                    config::FILE,
                    humans.join(", ")
                );
            }
            w.to_string()
        }
        None => current_identity(repo, &dir).cloned().ok_or_else(|| {
            anyhow!(
                "set CURTAIN_IDENTITY to one of: {}. There is no default: commits in {}/ \
                 are public under that name, and a session that forgot to say whose it is \
                 would pass every check under someone else's.",
                humans.join(", "),
                tree.path
            )
        })?,
    };
    let c = &repo.config.contributors[&name];
    let (n, e) = split_identity(c.public.as_deref().unwrap_or("")).expect("validated");
    git::git(&dir, ["config", "user.name", n])?;
    git::git(&dir, ["config", "user.email", e])?;

    // Signing: point git at this person's listed key. Curtain never reads a private key.
    let listed: Vec<KeySpec> = c
        .signing_keys
        .iter()
        .filter_map(|k| KeySpec::parse(k).ok())
        .collect();
    if let Some(first) = listed.first() {
        let effective = git::try_git(&dir, ["config", "user.signingkey"]).unwrap_or_default();
        let already = listed.iter().any(|k| match k {
            KeySpec::Pgp(f) => {
                let e = effective
                    .trim_start_matches("0x")
                    .trim_end_matches('!')
                    .to_uppercase();
                !e.is_empty() && f.ends_with(&e)
            }
            KeySpec::Ssh(k) => {
                let literal = effective.trim_start_matches("key::").to_string();
                let from_file =
                    std::fs::read_to_string(shellexpand_home(&effective)).unwrap_or_default();
                literal.starts_with(k.as_str()) || from_file.trim().starts_with(k.as_str())
            }
        });
        if !already {
            match first {
                KeySpec::Pgp(f) => {
                    git::git(&dir, ["config", "gpg.format", "openpgp"])?;
                    git::git(&dir, ["config", "user.signingkey", f])?;
                }
                KeySpec::Ssh(k) => {
                    git::git(&dir, ["config", "gpg.format", "ssh"])?;
                    git::git(&dir, ["config", "user.signingkey", &format!("key::{k}")])?;
                }
            }
        }
        if repo.config.signing.require == Require::All {
            git::git(&dir, ["config", "commit.gpgsign", "true"])?;
        }
    }
    Ok(name)
}

fn shellexpand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(p),
    }
}

/// An agent started inside the public tree does not look above it for instructions, so the
/// tree gets its own short note. It is ignored locally and can never enter a commit.
fn write_tree_note(repo: &Repo, tree: &Tree) -> Result<()> {
    let dir = repo.tree_path(tree);
    let tracked = git::ok(&dir, ["ls-files", "--error-unmatch", "--", "AGENTS.md"]);
    let path = dir.join("AGENTS.md");
    let ours = std::fs::read_to_string(&path).map(|s| s.contains(agents::BEGIN));
    if tracked || matches!(ours, Ok(false)) {
        return Ok(());
    }
    std::fs::write(&path, agents::tree_note(repo, tree))?;
    let exclude = PathBuf::from(git::git(&dir, ["rev-parse", "--git-path", "info/exclude"])?);
    let exclude = if exclude.is_absolute() {
        exclude
    } else {
        dir.join(exclude)
    };
    let current = std::fs::read_to_string(&exclude).unwrap_or_default();
    if !current.lines().any(|l| l == "/AGENTS.md") {
        if let Some(parent) = exclude.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let sep = if current.is_empty() || current.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        std::fs::write(&exclude, format!("{current}{sep}/AGENTS.md\n"))?;
    }
    Ok(())
}

pub fn run(repo: &Repo, identity: Option<&str>) -> Result<()> {
    if repo.config.tree.is_empty() {
        bail!(
            "{} has no [tree.<name>] entry; run `curtain init`",
            config::FILE
        );
    }
    let env = std::env::var("CURTAIN_IDENTITY")
        .ok()
        .filter(|s| !s.is_empty());
    let wanted = identity.map(str::to_string).or(env);
    for tree in repo.config.tree.values() {
        checkout(repo, tree)?;
        let dir = repo.tree_path(tree);
        // Hooks first: even when no identity can be set, nothing leaves this clone unchecked.
        let hooks = install_hooks(&dir)?;
        write_tree_note(repo, tree)?;
        let who = set_identity(repo, tree, wanted.as_deref())?;
        println!(
            "curtain setup: {}/ commits as {} ({who}); hooks in {}",
            tree.path,
            repo.config.contributors[&who]
                .public
                .as_deref()
                .unwrap_or(""),
            hooks.display()
        );
    }
    // A push of the private repository refuses a pointer whose commit was never pushed.
    git::git(&repo.root, ["config", "push.recurseSubmodules", "check"])?;
    git::git(&repo.root, ["config", "diff.submodule", "log"])?;
    git::git(&repo.root, ["config", "status.submoduleSummary", "true"])?;
    Ok(())
}
