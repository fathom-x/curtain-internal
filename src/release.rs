//! `curtain release <ref>`: move the public release branch to a signed commit of the trunk.
//!
//! The release branch (`release_pointer`) is fed from the trunk and moves only here: the
//! commit must pass `curtain verify`, already be published on the public trunk, and be a
//! fast-forward of the release branch. A tag named as the reference is pushed with it.
use crate::config::Repo;
use crate::{git, setup, verify};
use anyhow::{Result, anyhow, bail};

pub fn run(repo: &Repo, tree_name: Option<&str>, reference: &str, dry_run: bool) -> Result<()> {
    let (name, tree) = repo.pick_tree(tree_name)?;
    let release = tree.release_pointer.as_deref().ok_or_else(|| {
        anyhow!(
            "[tree.{name}] has no release_pointer: there is no release branch to move (set \
             one with `curtain init --release-pointer main`)"
        )
    })?;
    setup::checkout(repo, tree)?;
    let dir = repo.tree_path(tree);
    let sha = git::rev(&dir, &format!("{reference}^{{commit}}"))
        .ok_or_else(|| anyhow!("{reference} is not a commit in {}/", tree.path))?;
    verify::run(repo, Some(name), &sha)?;
    let trunk = format!("upstream/{}", tree.trunk);
    if git::rev(&dir, &trunk).is_none() || !git::is_ancestor(&dir, &sha, &trunk) {
        bail!(
            "{} is not on the public {}: a release is a commit that was reviewed, landed and \
             published first",
            git::short(&sha),
            tree.trunk
        );
    }
    let current = git::rev(&dir, &format!("upstream/{release}"));
    if let Some(cur) = &current {
        if cur == &sha {
            println!(
                "curtain release: {release} is at {} already",
                git::short(&sha)
            );
            return Ok(());
        }
        if !git::is_ancestor(&dir, cur, &sha) {
            bail!(
                "{release} is at {}, which {} does not contain: a release only moves forward",
                git::short(cur),
                git::short(&sha)
            );
        }
    }
    let tag = git::rev(&dir, &format!("refs/tags/{reference}")).map(|_| reference.to_string());
    let mut refspecs = vec![format!("{sha}:refs/heads/{release}")];
    if let Some(t) = &tag {
        refspecs.push(format!("refs/tags/{t}:refs/tags/{t}"));
    }
    let from = current.as_deref().map(git::short).unwrap_or("none");
    if dry_run {
        println!(
            "curtain release: would move {release} {from} -> {}{} (--dry-run)",
            git::short(&sha),
            tag.as_deref()
                .map(|t| format!(" and push the tag {t}"))
                .unwrap_or_default()
        );
        return Ok(());
    }
    let url = tree.push_url();
    let mut args = vec!["push", "--no-verify", url.as_str()];
    args.extend(refspecs.iter().map(String::as_str));
    git::git(&dir, args)?;
    println!(
        "released: {release} {from} -> {}{}",
        git::short(&sha),
        tag.as_deref()
            .map(|t| format!(" (tag {t})"))
            .unwrap_or_default()
    );
    Ok(())
}
