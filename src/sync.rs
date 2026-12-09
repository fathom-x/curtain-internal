//! Keeping a tree's staging branches and its public repository in step.
//!
//! For the trunk and every release line, the staging branch (the tree's `origin` remote) is
//! compared with the public branch of the same name (its `upstream` remote):
//!
//!   same      nothing to do
//!   publish   staging is ahead: the reviewed commits are pushed, a fast-forward, after
//!             `curtain check` passed on them once more
//!   mirror    public is ahead: the staging branch is fast-forwarded to it
//!   diverged  an error: merge the public branch into a topic branch and open a pull request
//!
//! A release-pointer branch and tags are never pushed from here.
use crate::check::{Checker, EMPTY_BASE, Options};
use crate::config::{Repo, Tree};
use crate::git;
use anyhow::{Result, bail};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Same,
    Publish,
    Mirror,
    Diverged,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Same => "same",
            Action::Publish => "publish",
            Action::Mirror => "mirror",
            Action::Diverged => "diverged",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub branch: String,
    pub action: Action,
    pub staging: Option<String>,
    pub public: Option<String>,
}

pub fn fetch(dir: &Path) -> Result<()> {
    if git::ok(dir, ["remote", "get-url", "origin"]) {
        git::git(dir, ["fetch", "--quiet", "--prune", "origin"])?;
    }
    git::git(dir, ["fetch", "--quiet", "--prune", "upstream"])?;
    Ok(())
}

fn mainlines(tree: &Tree, dir: &Path) -> Vec<String> {
    let prefix = tree.prefix();
    let mut names = BTreeSet::new();
    for strip in [
        format!("refs/remotes/origin/{prefix}"),
        "refs/remotes/upstream/".to_string(),
    ] {
        let refs =
            git::try_git(dir, ["for-each-ref", "--format=%(refname)", &strip]).unwrap_or_default();
        for r in refs.lines() {
            if let Some(b) = r.strip_prefix(&strip)
                && tree.is_mainline(b)
            {
                names.insert(b.to_string());
            }
        }
    }
    names.remove(&tree.trunk);
    let mut out = vec![tree.trunk.clone()];
    out.extend(names);
    out
}

/// What each mainline branch needs, from the remote-tracking refs as last fetched.
pub fn plan(tree: &Tree, dir: &Path) -> Vec<Row> {
    let prefix = tree.prefix();
    mainlines(tree, dir)
        .into_iter()
        .map(|branch| {
            let staging = git::rev(dir, &format!("origin/{prefix}{branch}"));
            let public = git::rev(dir, &format!("upstream/{branch}"));
            let action = match (&staging, &public) {
                (s, p) if s == p => Action::Same,
                (Some(_), None) => Action::Publish,
                (None, Some(_)) => Action::Mirror,
                (Some(s), Some(p)) if git::is_ancestor(dir, p, s) => Action::Publish,
                (Some(s), Some(p)) if git::is_ancestor(dir, s, p) => Action::Mirror,
                _ => Action::Diverged,
            };
            Row {
                branch,
                action,
                staging,
                public,
            }
        })
        .collect()
}

fn sha10(s: &Option<String>) -> &str {
    s.as_deref().map(git::short).unwrap_or("-")
}

pub fn show(tree: &Tree, rows: &[Row]) {
    let prefix = tree.prefix();
    for r in rows {
        println!(
            "{}: {:<12} {:<9} staging {:<10} public {}",
            tree.path,
            r.branch,
            r.action.as_str(),
            sha10(&r.staging),
            sha10(&r.public)
        );
        if r.action == Action::Diverged {
            println!(
                "::error::{prefix}{b} and the public {b} have diverged: merge upstream/{b} into \
                 a {prefix}<topic> branch and open a pull request into {prefix}{b}",
                b = r.branch
            );
        }
    }
}

pub fn mirror(tree: &Tree, dir: &Path, rows: &[Row]) -> Result<()> {
    let prefix = tree.prefix();
    for r in rows.iter().filter(|r| r.action == Action::Mirror) {
        let public = r.public.as_deref().expect("mirror has a public side");
        git::git(
            dir,
            [
                "push",
                "--no-verify",
                "origin",
                &format!("{public}:refs/heads/{prefix}{}", r.branch),
            ],
        )?;
        println!(
            "mirrored: {prefix}{} {} -> {}",
            r.branch,
            sha10(&r.staging),
            git::short(public)
        );
    }
    Ok(())
}

/// Moves the private repository's pointer to the staging trunk when that is a fast-forward,
/// as one commit on the current branch, and pushes it.
fn move_pointer(repo: &Repo, tree: &Tree) -> Result<()> {
    let dir = repo.tree_path(tree);
    let prefix = tree.prefix();
    let have = crate::check::pointer(repo, tree, "HEAD");
    let Some(want) = git::rev(&dir, &format!("origin/{prefix}{}", tree.trunk)) else {
        return Ok(());
    };
    if have.as_deref() == Some(want.as_str()) {
        return Ok(());
    }
    if let Some(have) = &have
        && !git::is_ancestor(&dir, have, &want)
    {
        println!(
            "pointer: {} is at {}, not behind {prefix}{} ({}); left alone",
            tree.path,
            git::short(have),
            tree.trunk,
            git::short(&want)
        );
        return Ok(());
    }
    let range = match &have {
        Some(h) => format!("{h}..{want}"),
        None => want.clone(),
    };
    let log = git::git(&dir, ["log", "--format=  %h %s", "-n", "50", &range])?;
    git::git(&dir, ["checkout", "--quiet", "--detach", &want])?;
    git::git(&repo.root, ["add", "--", &tree.path])?;
    let message = format!(
        "{}/: pointer to {} ({prefix}{})\n\n{log}\n",
        tree.path,
        git::short(&want),
        tree.trunk
    );
    git::git(&repo.root, ["commit", "--quiet", "-m", &message])?;
    // Pushed the way the staging branches are: with the staging deploy key in a workflow.
    let branch = git::git(&repo.root, ["symbolic-ref", "--short", "HEAD"])?;
    let url = crate::setup::staging_url(repo).unwrap_or_else(|| "origin".into());
    git::git(
        &repo.root,
        ["push", &url, &format!("HEAD:refs/heads/{branch}")],
    )?;
    println!(
        "pointer: {} {} -> {}",
        tree.path,
        have.as_deref().map(git::short).unwrap_or("none"),
        git::short(&want)
    );
    Ok(())
}

fn publish(repo: &Repo, tree: &Tree, rows: &[Row], identity_only: bool) -> Result<bool> {
    let checker = Checker::new(repo, tree)?;
    let dir = &checker.dir;
    let url = tree.push_url();
    let mut failed = false;
    for r in rows.iter().filter(|r| r.action == Action::Publish) {
        let staging = r.staging.as_deref().expect("publish has a staging side");
        let old = r
            .public
            .clone()
            .or_else(|| git::rev(dir, &format!("upstream/{}", tree.trunk)))
            .unwrap_or_else(|| EMPTY_BASE.to_string());
        let report = checker.range(
            &old,
            staging,
            Options {
                identity_only,
                require_head_signature: false,
            },
        )?;
        report.print(&format!("{}{}", tree.prefix(), r.branch));
        if !report.ok() {
            println!(
                "::error::{}{} is not published: curtain check refused it",
                tree.prefix(),
                r.branch
            );
            failed = true;
            continue;
        }
        git::git(
            dir,
            [
                "push",
                "--no-verify",
                &url,
                &format!("{staging}:refs/heads/{}", r.branch),
            ],
        )?;
        println!(
            "published: {} {} -> {}",
            r.branch,
            sha10(&r.public),
            git::short(staging)
        );
    }
    Ok(failed)
}

/// A yes/no question on the terminal.
fn ask(question: &str, proposed: bool) -> Result<bool> {
    use std::io::{BufRead, Write};
    loop {
        eprint!(
            "{question} (yes/no) [{}]: ",
            if proposed { "yes" } else { "no" }
        );
        std::io::stderr().flush()?;
        let mut answer = String::new();
        if std::io::stdin().lock().read_line(&mut answer)? == 0 {
            bail!("no answer (end of input)");
        }
        match answer.trim().to_ascii_lowercase().as_str() {
            "" => return Ok(proposed),
            "yes" | "y" => return Ok(true),
            "no" | "n" => return Ok(false),
            _ => eprintln!("  answer yes or no"),
        }
    }
}

/// How many commits `to` has that `from` lacks.
fn ahead(dir: &Path, from: Option<&str>, to: &str) -> String {
    let range = match from {
        Some(f) => format!("{f}..{to}"),
        None => to.to_string(),
    };
    match git::try_git(dir, ["rev-list", "--count", &range]).as_deref() {
        Some("1") => "1 commit".into(),
        Some(n) => format!("{n} commits"),
        None => "commits".into(),
    }
}

/// `curtain sync` in a terminal: shows the plan, then asks about each branch that needs
/// something, and about the pointer. Publishing is proposed as no: the sync workflow is
/// the usual publisher, with the publish key.
pub fn interactive(repo: &Repo, tree_name: Option<&str>) -> Result<()> {
    let trees: Vec<&Tree> = match tree_name {
        Some(n) => vec![repo.config.tree(Some(n))?.1],
        None => repo.config.tree.values().collect(),
    };
    let mut diverged = false;
    let mut failed = false;
    for tree in trees {
        crate::setup::checkout(repo, tree)?;
        let dir = repo.tree_path(tree);
        let prefix = tree.prefix();
        let rows = plan(tree, &dir);
        show(tree, &rows);
        diverged |= rows.iter().any(|r| r.action == Action::Diverged);

        let mut to_mirror = vec![];
        for r in rows.iter().filter(|r| r.action == Action::Mirror) {
            let public = r.public.as_deref().expect("mirror has a public side");
            if ask(
                &format!(
                    "The public {b} has {n} that {prefix}{b} lacks. Fast-forward {prefix}{b} \
                     to it?",
                    b = r.branch,
                    n = ahead(&dir, r.staging.as_deref(), public)
                ),
                true,
            )? {
                to_mirror.push(r.clone());
            }
        }
        mirror(tree, &dir, &to_mirror)?;

        // The pointer follows the staging trunk, mirrored or landed.
        fetch(&dir)?;
        let have = crate::check::pointer(repo, tree, "HEAD");
        let want = git::rev(&dir, &format!("origin/{prefix}{}", tree.trunk));
        if let Some(want) = &want
            && have.as_deref() != Some(want.as_str())
            && have
                .as_deref()
                .is_none_or(|h| git::is_ancestor(&dir, h, want))
        {
            let branch = git::try_git(&repo.root, ["symbolic-ref", "--short", "HEAD"])
                .unwrap_or_else(|| "HEAD".into());
            if ask(
                &format!(
                    "{prefix}{t} is {n} ahead of the {path}/ pointer. Commit the pointer move \
                     on {branch} and push it?",
                    t = tree.trunk,
                    n = ahead(&dir, have.as_deref(), want),
                    path = tree.path
                ),
                true,
            )? {
                move_pointer(repo, tree)?;
            }
        }

        let mut to_publish = vec![];
        for r in rows.iter().filter(|r| r.action == Action::Publish) {
            let staging = r.staging.as_deref().expect("publish has a staging side");
            if ask(
                &format!(
                    "{prefix}{b} has {n} the public {b} lacks. Check them and publish to {url}? \
                     (the sync workflow does this with the publish key)",
                    b = r.branch,
                    n = ahead(&dir, r.public.as_deref(), staging),
                    url = tree.push_url()
                ),
                false,
            )? {
                to_publish.push(r.clone());
            }
        }
        if !to_publish.is_empty() {
            failed |= publish(repo, tree, &to_publish, false)?;
        }
        if rows.iter().all(|r| r.action == Action::Same) && want.as_deref() == have.as_deref() {
            println!("{}: in step, nothing to do", tree.path);
        }
    }
    if diverged {
        bail!("a staging branch and its public branch have diverged");
    }
    if failed {
        bail!("a branch was not published");
    }
    Ok(())
}

pub enum Mode {
    Plan,
    Mirror { pointer: bool },
    Publish { identity_only: bool },
}

pub fn run(repo: &Repo, tree_name: Option<&str>, mode: Mode) -> Result<()> {
    let trees: Vec<&Tree> = match tree_name {
        Some(n) => vec![repo.config.tree(Some(n))?.1],
        None => repo.config.tree.values().collect(),
    };
    let (mut diverged, mut failed, mut need_publish) = (false, false, false);
    for tree in trees {
        crate::setup::checkout(repo, tree)?;
        let dir = repo.tree_path(tree);
        let rows = plan(tree, &dir);
        show(tree, &rows);
        diverged |= rows.iter().any(|r| r.action == Action::Diverged);
        match mode {
            Mode::Plan => need_publish |= rows.iter().any(|r| r.action == Action::Publish),
            Mode::Mirror { pointer } => {
                mirror(tree, &dir, &rows)?;
                if pointer {
                    fetch(&dir)?;
                    move_pointer(repo, tree)?;
                }
            }
            Mode::Publish { identity_only } => failed |= publish(repo, tree, &rows, identity_only)?,
        }
    }
    if let Mode::Plan = mode
        && let Some(out) = std::env::var_os("GITHUB_OUTPUT")
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(out)?;
        writeln!(f, "publish={need_publish}")?;
    }
    if diverged {
        bail!("a staging branch and its public branch have diverged");
    }
    if failed {
        bail!("a branch was not published");
    }
    Ok(())
}
