//! `curtain verify <ref>`: is the commit about to be tagged or deployed signed by a listed
//! person, and was every change to the key list signed by a key listed before it?
use crate::config::{self, Repo};
use crate::git;
use crate::signing::{self, Sig, Verifier};
use anyhow::{Result, anyhow, bail};

pub fn run(repo: &Repo, tree_name: Option<&str>, reference: &str) -> Result<()> {
    let (_, tree) = repo.pick_tree(tree_name)?;
    let dir = repo.tree_path(tree);
    if !repo
        .config
        .humans()
        .any(|(_, c)| !c.signing_keys.is_empty())
    {
        bail!(
            "{} lists no person's signing key, so nothing can be verified",
            config::FILE
        );
    }
    // A tag is resolved to its commit: a signed tag on an unsigned commit does not pass.
    let sha = git::rev(&dir, reference)
        .ok_or_else(|| anyhow!("{reference} is not a commit in {}/", tree.path))?;
    let sig = Verifier::for_worktree(&repo.root, &repo.config)?.verify(&dir, &sha)?;
    let owner = match sig {
        Sig::Good { owner, human: true } => owner,
        Sig::Good { owner, .. } => bail!(
            "{} is signed by the agent {owner}: an agent's signature shows where a commit came \
             from, not that a person approved it",
            git::short(&sha)
        ),
        Sig::Unsigned => bail!("{} is not signed", git::short(&sha)),
        Sig::Unlisted(why) => bail!("{} is {why}", git::short(&sha)),
    };
    let errors = signing::key_change_errors(&repo.root, None, "HEAD")?;
    for e in &errors {
        eprintln!("ERROR {e}");
    }
    if !errors.is_empty() {
        bail!("the key list of {} cannot be trusted", config::FILE);
    }
    if git::try_git(&repo.root, ["rev-parse", "--is-shallow-repository"]).as_deref() == Some("true")
    {
        eprintln!(
            "curtain verify: this is a shallow clone, so only the key-list changes in the \
             fetched history were checked (fetch with full depth to check them all)"
        );
    }
    println!(
        "curtain verify: {} in {}/ is signed by {owner} ({}), and every change to the key list is signed",
        git::short(&sha),
        tree.path,
        repo.config.contributors[&owner]
            .public
            .as_deref()
            .unwrap_or("")
    );
    Ok(())
}
