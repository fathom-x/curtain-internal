//! `curtain status`: where this clone stands.
use crate::config::{self, Repo};
use crate::{git, setup, sync};
use anyhow::Result;

pub fn run(repo: &Repo, offline: bool) -> Result<()> {
    match &repo.config.curtain.version {
        Some(v) => println!("curtain {v} (pinned in {})", config::FILE),
        None => println!(
            "curtain {} (no release pinned: run `curtain pin`)",
            config::VERSION
        ),
    }
    for (name, tree) in &repo.config.tree {
        let dir = repo.tree_path(tree);
        println!("\n[{name}] {}/ -> {}", tree.path, tree.upstream);
        if !dir.join(".git").exists() {
            println!("  not checked out: run `curtain setup`");
            continue;
        }
        match setup::current_identity(repo, &dir) {
            Some(who) => println!(
                "  identity  {who}: {}",
                repo.config.contributors[who]
                    .public
                    .as_deref()
                    .unwrap_or("")
            ),
            None => println!("  identity  not set: CURTAIN_IDENTITY=<name> curtain setup"),
        }
        println!(
            "  hooks     {}",
            if setup::hooks_installed(&dir) {
                "installed"
            } else {
                "missing: run `curtain setup`"
            }
        );
        let branch = git::try_git(&dir, ["symbolic-ref", "--short", "-q", "HEAD"])
            .unwrap_or_else(|| "detached".into());
        let head = git::rev(&dir, "HEAD").unwrap_or_default();
        println!("  head      {branch} {}", git::short(&head));
        println!(
            "  signing   require = \"{}\"",
            repo.config.signing.require.as_str()
        );
        if !offline && let Err(e) = sync::fetch(&dir) {
            println!("  (could not fetch, showing the last known state: {e})");
        }
        sync::show(tree, &sync::plan(tree, &dir));
    }
    Ok(())
}
