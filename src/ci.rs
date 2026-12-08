//! The commands the generated workflows run. They talk to GitHub through the `gh` CLI.
use crate::check::{self, Checker, Options};
use crate::config::{Approval, Repo, Require, Tree};
use crate::{git, setup, signing};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::process::Command;

pub const STATUS_CONTEXT: &str = "curtain-gate";

pub fn gh(args: &[&str]) -> Result<String> {
    let out = Command::new("gh")
        .args(args)
        .output()
        .context("could not run the GitHub CLI (gh)")?;
    if !out.status.success() {
        bail!(
            "gh {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn gh_json(args: &[&str]) -> Result<Value> {
    Ok(serde_json::from_str(&gh(args)?)?)
}

/// "owner/name" of a GitHub URL.
pub fn slug_of(url: &str) -> Option<String> {
    let rest = url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit_once("github.com")?
        .1
        .trim_start_matches([':', '/']);
    let mut parts = rest.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    (!owner.is_empty() && !name.is_empty() && parts.next().is_none())
        .then(|| format!("{owner}/{name}"))
}

/// The private repository on GitHub: from Actions, else from the origin remote.
pub fn private_slug(repo: &Repo) -> Result<String> {
    if let Ok(s) = std::env::var("GITHUB_REPOSITORY")
        && !s.is_empty()
    {
        return Ok(s);
    }
    git::try_git(&repo.root, ["remote", "get-url", "origin"])
        .as_deref()
        .and_then(slug_of)
        .ok_or_else(|| anyhow!("this repository's origin is not a GitHub repository"))
}

struct Pull {
    base: String,
    head: String,
    state: String,
    draft: bool,
}

fn pull(slug: &str, pr: u64) -> Result<Pull> {
    let v = gh_json(&["api", &format!("repos/{slug}/pulls/{pr}")])?;
    let text = |p: &str| {
        v.pointer(p)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    Ok(Pull {
        base: text("/base/ref"),
        head: text("/head/sha"),
        state: text("/state"),
        draft: v["draft"].as_bool().unwrap_or(false),
    })
}

/// The tree and public branch a staging mainline branch belongs to.
fn staging_target<'a>(repo: &'a Repo, base: &str) -> Option<(&'a Tree, String)> {
    repo.config.tree.values().find_map(|t| {
        let branch = base.strip_prefix(&t.prefix())?;
        t.is_mainline(branch).then(|| (t, branch.to_string()))
    })
}

fn set_status(slug: &str, sha: &str, state: &str, description: &str) -> Result<()> {
    let mut args = vec![
        "api".to_string(),
        format!("repos/{slug}/statuses/{sha}"),
        "-f".into(),
        format!("state={state}"),
        "-f".into(),
        format!("context={STATUS_CONTEXT}"),
        "-f".into(),
        format!("description={description}"),
    ];
    if let (Ok(server), Ok(run)) = (
        std::env::var("GITHUB_SERVER_URL"),
        std::env::var("GITHUB_RUN_ID"),
    ) {
        args.push("-f".into());
        args.push(format!("target_url={server}/{slug}/actions/runs/{run}"));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    gh(&args).map(|_| ())
}

/// `curtain ci gate --pr N`: checks what a pull request adds and reports the required status.
pub fn gate(repo: &Repo, pr: u64) -> Result<()> {
    let slug = private_slug(repo)?;
    let p = pull(&slug, pr)?;
    let default_branch = gh_json(&["api", &format!("repos/{slug}")])?["default_branch"]
        .as_str()
        .unwrap_or("main")
        .to_string();
    let failed = if let Some((tree, branch)) = staging_target(repo, &p.base) {
        gate_staging(repo, tree, &branch, &p)?
    } else if p.base == default_branch {
        gate_private(repo, pr, &p)?
    } else {
        println!(
            "curtain gate: {} is neither a staging mainline nor {default_branch}; nothing to check",
            p.base
        );
        return Ok(());
    };
    if failed {
        set_status(&slug, &p.head, "failure", "Findings: see the run")?;
        bail!("curtain gate: findings on pull request {pr}");
    }
    set_status(&slug, &p.head, "success", "Fit to publish")?;
    Ok(())
}

fn gate_staging(repo: &Repo, tree: &Tree, branch: &str, p: &Pull) -> Result<bool> {
    setup::checkout(repo, tree)?;
    let checker = Checker::new(repo, tree)?;
    let dir = &checker.dir;
    git::git(dir, ["fetch", "--quiet", "origin", &p.head])?;
    let require = repo.config.signing.require;
    let opts = Options {
        identity_only: false,
        require_head_signature: require == Require::Landed
            || (require == Require::Releases && tree.is_release_line(branch)),
    };
    let base = format!("origin/{}", p.base);
    let report = checker.range(&base, &p.head, opts)?;
    report.print(&format!("{} <- {}", p.base, git::short(&p.head)));
    let mut failed = !report.ok();
    // The public branch only ever fast-forwards, so the pull request must contain it.
    let public = format!("upstream/{branch}");
    if git::rev(dir, &public).is_some() && !git::is_ancestor(dir, &public, &p.head) {
        println!(
            "::error::the public {branch} has commits this branch lacks: merge {} (once the \
             sync has mirrored them) into the topic branch",
            p.base
        );
        failed = true;
    }
    Ok(failed)
}

/// A pull request into the private default branch: pointers and key changes.
fn gate_private(repo: &Repo, pr: u64, p: &Pull) -> Result<bool> {
    git::git(
        &repo.root,
        [
            "fetch",
            "--quiet",
            "origin",
            &format!("refs/pull/{pr}/head"),
        ],
    )?;
    let base = git::git(&repo.root, ["merge-base", "HEAD", &p.head])?;
    let mut failed = false;
    for tree in repo.config.tree.values() {
        let (old, new) = (
            check::pointer(repo, tree, &base),
            check::pointer(repo, tree, &p.head),
        );
        let Some(new) = new else { continue };
        if old.as_deref() == Some(new.as_str()) {
            continue;
        }
        setup::checkout(repo, tree)?;
        let dir = repo.tree_path(tree);
        if check::on_staging_mainline(tree, &dir, &new) {
            println!(
                "{}/ -> {} is on a staging mainline branch",
                tree.path,
                git::short(&new)
            );
        } else {
            println!(
                "::error::{}/ points at {}, which is not on {}{} or a release line: land it \
                 there through a pull request first (the sync moves the pointer by itself)",
                tree.path,
                git::short(&new),
                tree.prefix(),
                tree.trunk
            );
            failed = true;
        }
    }
    for e in signing::key_change_errors(&repo.root, Some(&base), &p.head)? {
        println!("::error::{e}");
        failed = true;
    }
    Ok(failed)
}

/// Whether a role may land by dispatching the workflow (`[land] approval = "dispatch"`).
/// Write access is enough to dispatch a workflow, so it is not enough to approve.
fn dispatch_may_land(role: &str) -> bool {
    matches!(role, "admin" | "maintain")
}

/// `curtain ci land <pr>`: fast-forwards a staging mainline to an approved, green head.
pub fn land(repo: &Repo, pr: u64) -> Result<()> {
    let slug = private_slug(repo)?;
    let p = pull(&slug, pr)?;
    let no = |why: &str| anyhow!("not landed: {why}");
    if p.state != "open" {
        return Err(no("the pull request is not open"));
    }
    if p.draft {
        return Err(no("the pull request is a draft"));
    }
    let number = pr.to_string();
    let decision = gh(&[
        "pr",
        "view",
        &number,
        "--repo",
        &slug,
        "--json",
        "reviewDecision",
        "--jq",
        ".reviewDecision",
    ])?;
    match repo.config.land.approval {
        Approval::Review => {
            if decision != "APPROVED" {
                return Err(no(&format!(
                    "the pull request is not approved (review decision: {decision})"
                )));
            }
        }
        Approval::Dispatch => {
            // The dispatch is the approval, so only a maintainer's counts. The triggering
            // actor is whoever started this run (a re-run included); `role_name`, not the
            // legacy `permission` field, which reports maintain as write.
            let who = std::env::var("GITHUB_TRIGGERING_ACTOR")
                .ok()
                .filter(|s| !s.is_empty())
                .or_else(|| std::env::var("GITHUB_ACTOR").ok())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| no("no dispatching account (GITHUB_TRIGGERING_ACTOR is unset)"))?;
            let role = gh(&[
                "api",
                &format!("repos/{slug}/collaborators/{who}/permission"),
                "--jq",
                ".role_name",
            ])
            .map_err(|_| no(&format!("could not read {who}'s role on {slug}")))?;
            if !dispatch_may_land(&role) {
                return Err(no(&format!(
                    "{who} has the {role} role; with [land] approval = \"dispatch\", landing \
                     takes maintain or admin"
                )));
            }
            if decision == "CHANGES_REQUESTED" {
                return Err(no(
                    "a review requests changes; resolve it or dismiss the review first",
                ));
            }
        }
    }
    let (tree, _branch) = staging_target(repo, &p.base).ok_or_else(|| {
        no(&format!(
            "{} is not a staging trunk or release line",
            p.base
        ))
    })?;
    let status = gh(&[
        "api",
        &format!("repos/{slug}/commits/{}/status", p.head),
        "--jq",
        &format!(
            "[.statuses[] | select(.context == \"{STATUS_CONTEXT}\")][0].state // \"missing\""
        ),
    ])?;
    if status != "success" {
        return Err(no(&format!(
            "the {STATUS_CONTEXT} status on {} is {status}",
            git::short(&p.head)
        )));
    }
    // Every other check on the head must be green too. A head with no check runs passes.
    let runs = gh(&[
        "api",
        &format!("repos/{slug}/commits/{}/check-runs?per_page=100", p.head),
        "--jq",
        "[.check_runs[] | select(.status != \"completed\" or (.conclusion | IN(\"success\", \"skipped\", \"neutral\") | not)) | .name] | join(\", \")",
    ])?;
    if !runs.is_empty() {
        return Err(no(&format!(
            "these checks failed or are still running: {runs}"
        )));
    }
    setup::checkout(repo, tree)?;
    let dir = repo.tree_path(tree);
    git::git(&dir, ["fetch", "--quiet", "origin", &p.head])?;
    if !git::is_ancestor(&dir, &format!("origin/{}", p.base), &p.head) {
        return Err(no(&format!(
            "{} has moved: merge it into the topic branch, let the checks run, and dispatch again",
            p.base
        )));
    }
    git::git(
        &dir,
        [
            "push",
            "--no-verify",
            "origin",
            &format!("{}:refs/heads/{}", p.head, p.base),
        ],
    )?;
    println!(
        "landed: {} -> {} (pull request {pr})",
        p.base,
        git::short(&p.head)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_maintainer_lands_by_dispatch() {
        assert!(dispatch_may_land("admin"));
        assert!(dispatch_may_land("maintain"));
        for role in ["write", "triage", "read", ""] {
            assert!(!dispatch_may_land(role), "{role}");
        }
    }

    #[test]
    fn slugs() {
        assert_eq!(
            slug_of("https://github.com/acme/widget.git").unwrap(),
            "acme/widget"
        );
        assert_eq!(
            slug_of("git@github.com:acme/widget").unwrap(),
            "acme/widget"
        );
        assert_eq!(
            slug_of("https://x-access-token:abc@github.com/acme/widget").unwrap(),
            "acme/widget"
        );
        assert!(slug_of("/tmp/widget").is_none());
    }
}
