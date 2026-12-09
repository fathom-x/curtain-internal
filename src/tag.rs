//! `curtain tag <version>`: tag a release of the public tree in the private repository, where
//! the tree's own release workflow builds it. The public trunk is the commit tagged: the
//! staging trunk is fast-forwarded to it first if the public side is ahead, and the tag is
//! created through the GitHub API, because the pre-push hook of a public tree pushes staging
//! branches only. Write access is enough; no admin rights are needed.
use crate::ci::{self, gh};
use crate::config::Repo;
use crate::sync::{self, Action};
use crate::{git, setup};
use anyhow::{Result, bail};

/// `v1.2.3` from `1.2.3` or `v1.2.3`.
fn tag_name(version: &str) -> Result<String> {
    let v = version.trim().trim_start_matches('v');
    let ok = !v.is_empty()
        && v.chars().next().is_some_and(|c| c.is_ascii_digit())
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    if !ok {
        bail!("{version:?} is not a version (1.2.3 or v1.2.3)");
    }
    Ok(format!("v{v}"))
}

/// The `[package] version` of a Cargo.toml, if the commit has one at its root.
fn cargo_version(dir: &std::path::Path, sha: &str) -> Option<String> {
    let text = git::try_git(dir, ["show", &format!("{sha}:Cargo.toml")])?;
    let doc: toml::Table = text.parse().ok()?;
    doc.get("package")?
        .get("version")?
        .as_str()
        .map(str::to_string)
}

pub fn run(repo: &Repo, tree_name: Option<&str>, version: &str, dry_run: bool) -> Result<()> {
    let tag = tag_name(version)?;
    let (_, tree) = repo.config.tree(tree_name)?;
    let prefix = tree.prefix();
    let trunk = &tree.trunk;
    setup::checkout(repo, tree)?;
    let dir = repo.tree_path(tree);
    sync::fetch(&dir)?;
    let slug = ci::private_slug(repo)?;

    let row = sync::plan(tree, &dir)
        .into_iter()
        .find(|r| &r.branch == trunk)
        .expect("the plan always has the trunk");
    let Some(public) = row.public.clone() else {
        bail!("the public repository has no {trunk} branch to release");
    };
    match row.action {
        Action::Same | Action::Publish => {}
        Action::Mirror if dry_run => println!(
            "would fast-forward {prefix}{trunk} to the public {trunk} ({})",
            git::short(&public)
        ),
        Action::Mirror => {
            if let Err(e) = sync::mirror(tree, &dir, std::slice::from_ref(&row)) {
                bail!(
                    "could not fast-forward {prefix}{trunk} to the public {trunk} ({e:#}).\n\
                     If a ruleset limits {prefix}{trunk} to the staging deploy key, mirror it with \
                     the sync workflow, then run this again:\n  \
                     gh workflow run curtain-sync.yml --repo {slug}"
                );
            }
        }
        Action::Diverged => {
            bail!("{prefix}{trunk} and the public {trunk} have diverged: run `curtain sync` first")
        }
    }

    let version = tag.trim_start_matches('v');
    if let Some(crate_version) = cargo_version(&dir, &public)
        && crate_version != version
    {
        bail!(
            "the public {trunk} ({}) has version {crate_version} in Cargo.toml, not {version}: \
             bump it in a pull request first",
            git::short(&public)
        );
    }
    if let Some(existing) = git::try_git(
        &dir,
        ["ls-remote", "--tags", "origin", &format!("refs/tags/{tag}")],
    )
    .filter(|s| !s.is_empty())
    {
        bail!(
            "{slug} already has {tag} (at {}); a release tag is never moved",
            git::short(existing.split_whitespace().next().unwrap_or(""))
        );
    }
    if dry_run {
        println!("would tag {tag} at {} in {slug}", git::short(&public));
        return Ok(());
    }
    gh(&[
        "api",
        &format!("repos/{slug}/git/refs"),
        "-f",
        &format!("ref=refs/tags/{tag}"),
        "-f",
        &format!("sha={public}"),
    ])?;
    println!(
        "tagged {tag} at {} in {slug}; its release workflow builds it: \
         https://github.com/{slug}/actions",
        git::short(&public)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn tag_names() {
        assert_eq!(super::tag_name("0.1.3").unwrap(), "v0.1.3");
        assert_eq!(super::tag_name("v1.2.3-rc1").unwrap(), "v1.2.3-rc1");
        assert!(super::tag_name("latest").is_err());
        assert!(super::tag_name("v1 2").is_err());
        assert!(super::tag_name("").is_err());
    }
}
