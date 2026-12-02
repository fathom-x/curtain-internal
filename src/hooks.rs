//! The code behind the git hooks of a public tree, and `curtain start`.
use crate::attribution::Agents;
use crate::check::{Checker, Options};
use crate::config::Repo;
use crate::git;
use anyhow::{Context, Result, bail};
use std::io::Read;
use std::path::Path;

/// commit-msg (and applypatch-msg): applies the attribution policies to the message file.
/// It cannot fix an author or committer: `curtain setup` sets those and `curtain check`
/// verifies them.
pub fn commit_msg(repo: &Repo, file: &Path) -> Result<()> {
    let text = std::fs::read_to_string(file)
        .with_context(|| format!("could not read {}", file.display()))?;
    let new = Agents::from_config(&repo.config)?.rewrite(&text);
    if new != text {
        std::fs::write(file, new)?;
        eprintln!("curtain: rewrote AI attribution lines (this commit becomes public)");
    }
    Ok(())
}

const ZERO: &str = "0000000000000000000000000000000000000000";

/// pre-push: refuses a push anywhere but the staging branches, then checks what it adds.
/// Early notice only; the gate is the required status on the pull request.
pub fn pre_push(repo: &Repo, remote: &str) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let Some((_, tree)) = repo.tree_containing(&cwd) else {
        bail!(
            "pre-push: {} is not a public tree of {}",
            cwd.display(),
            crate::config::FILE
        );
    };
    let prefix = tree.prefix();
    if remote != "origin" {
        bail!(
            "pre-push: refused. Push to origin (the staging branches, {prefix}<topic>); \
             the sync workflow publishes."
        );
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let checker = Checker::new(repo, tree)?;
    let dir = &checker.dir;
    let mut failed = false;
    for line in input.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let [_, local_sha, remote_ref, remote_sha] = f[..] else {
            continue;
        };
        if !remote_ref.starts_with(&format!("refs/heads/{prefix}")) {
            bail!(
                "pre-push: refused, {remote_ref} is not a staging branch: \
                 git push origin HEAD:{prefix}<topic>"
            );
        }
        if local_sha == ZERO {
            continue; // a branch deletion
        }
        let known = remote_sha != ZERO
            && git::ok(dir, ["cat-file", "-e", &format!("{remote_sha}^{{commit}}")]);
        let base = if known {
            Some(remote_sha.to_string())
        } else {
            // A new branch: the range starts where it leaves the trunk.
            git::try_git(
                dir,
                [
                    "merge-base",
                    local_sha,
                    &format!("origin/{prefix}{}", tree.trunk),
                ],
            )
            .or_else(|| {
                git::try_git(
                    dir,
                    ["merge-base", local_sha, &format!("upstream/{}", tree.trunk)],
                )
            })
        };
        let report = match base {
            Some(base) if base == local_sha => continue,
            Some(base) => {
                eprintln!(
                    "pre-push: checking {remote_ref} ({}..{})",
                    git::short(&base),
                    git::short(local_sha)
                );
                checker.range(&base, local_sha, Options::default())?
            }
            // Nothing is published yet: every commit of the branch is new.
            None => checker.range(crate::check::EMPTY_BASE, local_sha, Options::default())?,
        };
        for w in &report.warnings {
            eprintln!("WARN  {w}");
        }
        for e in &report.errors {
            eprintln!("ERROR {e}");
        }
        failed |= !report.ok();
    }
    if failed {
        bail!("pre-push: refused, see the errors above");
    }
    Ok(())
}

/// `curtain start <topic>`: a work branch cut from the staging trunk.
pub fn start(repo: &Repo, tree_name: Option<&str>, topic: &str) -> Result<()> {
    let (_, tree) = repo.pick_tree(tree_name)?;
    let dir = repo.tree_path(tree);
    let prefix = tree.prefix();
    let topic = topic.strip_prefix(&prefix).unwrap_or(topic);
    if tree.is_published_branch(topic) {
        bail!("{topic} is a mainline branch; choose a topic name");
    }
    // The branch name says what the change is, never who or what wrote it.
    let lower = topic.to_lowercase();
    let people: Vec<String> = repo
        .config
        .contributors
        .keys()
        .map(|k| k.to_lowercase())
        .collect();
    let mut tools: Vec<String> = crate::presets::names()
        .iter()
        .map(|s| s.to_string())
        .collect();
    tools.extend(repo.config.agents().map(|(n, _)| n.to_lowercase()));
    tools.extend(
        [
            "ai",
            "agent",
            "bot",
            "llm",
            "chatgpt",
            "openai",
            "anthropic",
        ]
        .map(String::from),
    );
    // Only a path segment counts: `claude/fix` says who, `fix-claude-preset` says what.
    let named = lower
        .split('/')
        .find(|part| people.iter().chain(&tools).any(|w| w == part));
    if let Some(w) = named {
        bail!(
            "refused: {topic:?} names {w:?}. A branch name says what the change is, never \
             who or what wrote it (it shows in the private repository's pull requests)."
        );
    }
    if !git::ok(
        &dir,
        ["check-ref-format", "--branch", &format!("{prefix}{topic}")],
    ) {
        bail!("{prefix}{topic} is not a valid branch name");
    }
    let _ = git::git(&dir, ["fetch", "--quiet", "origin"]);
    let base = [
        format!("origin/{prefix}{}", tree.trunk),
        format!("upstream/{}", tree.trunk),
    ]
    .into_iter()
    .find(|r| git::rev(&dir, r).is_some());
    let branch = format!("{prefix}{topic}");
    match base {
        Some(base) => {
            git::git(
                &dir,
                ["checkout", "--quiet", "--no-track", "-b", &branch, &base],
            )?;
            println!("curtain start: {branch} in {}/, from {base}", tree.path);
        }
        None => {
            // Nothing is published and nothing is staged: this branch starts the history.
            git::git(&dir, ["checkout", "--quiet", "--orphan", &branch])?;
            println!(
                "curtain start: {branch} in {}/, the first branch of an empty tree",
                tree.path
            );
        }
    }
    println!(
        "Commit there, then: git -C {} push origin {branch}",
        tree.path
    );
    Ok(())
}
