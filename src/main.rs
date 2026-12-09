//! Curtain: keep private development, and AI attribution, behind the curtain.
//!
//! A private repository holds one `curtain.toml`. Each tree it names is a public repository
//! mounted as a submodule, whose history is staged in the private repository's own branches,
//! reviewed there, and published unchanged.
mod admin;
mod agents;
mod attribution;
mod check;
mod ci;
mod config;
mod doctor;
mod generated;
mod git;
mod hooks;
mod init;
mod pin;
mod presets;
mod release;
mod settings;
mod setup;
mod signing;
mod status;
mod sync;
mod tag;
mod update;
mod verify;

use anyhow::{Result, anyhow, bail};
use clap::{Parser, Subcommand};
use config::Repo;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "curtain", version, about, max_term_width = 100)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Link a private repository to a public one, or update the link (the setup wizard)
    Init(Box<init::InitArgs>),
    /// Prepare this clone: check out the public tree, wire its remotes, set the identity, install the hooks
    Setup {
        /// Whose clone this is: a person's name in curtain.toml (default: $CURTAIN_IDENTITY)
        #[arg(long, value_name = "NAME")]
        identity: Option<String>,
    },
    /// Create a work branch in the public tree, cut from the staging trunk
    Start {
        topic: String,
        #[arg(long, value_name = "NAME")]
        tree: Option<String>,
    },
    /// Run the hygiene rules on the commits a change adds to the public tree
    Check(CheckArgs),
    /// Check that a commit about to be tagged or deployed is signed by a listed person
    Verify {
        /// A commit or tag of the public tree
        reference: String,
        #[arg(long, value_name = "NAME")]
        tree: Option<String>,
    },
    /// Show the identity, the hooks, and how staging and public compare
    Status {
        /// Do not fetch first
        #[arg(long)]
        offline: bool,
    },
    /// Regenerate AGENTS.md and the other generated files from curtain.toml
    Agents,
    /// Verify the GitHub settings curtain cannot write as files, and print the fix for each gap
    Doctor,
    /// Write those GitHub settings: rulesets, environments, deploy keys, the default branch
    Admin {
        /// Make the changes without asking
        #[arg(long)]
        yes: bool,
        /// Show the plan and stop
        #[arg(long)]
        dry_run: bool,
        /// Also turn publishing on (CURTAIN_PUBLISH)
        #[arg(long)]
        publish: bool,
    },
    /// Move the public release branch to a signed commit of the trunk (run by the release workflow)
    Release {
        /// A commit or tag of the public tree, already published on the trunk
        reference: String,
        #[arg(long, value_name = "NAME")]
        tree: Option<String>,
        /// Check everything and stop before the push
        #[arg(long)]
        dry_run: bool,
    },
    /// Pin the curtain release this project runs, with its checksums
    Pin {
        /// The release to pin (default: this curtain's own version)
        version: Option<String>,
    },
    /// Move this project to another curtain release: pin it, install it, regenerate the files
    Update {
        /// The release to move to (default: the latest release of the releases repository)
        version: Option<String>,
        /// Download releases from this GitHub repository (owner/name) from now on; recorded as
        /// [curtain] releases
        #[arg(long, value_name = "OWNER/NAME")]
        from: Option<String>,
    },
    /// Read or change one setting of curtain.toml, then regenerate the files that come from it
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Tag a release of the public tree in this repository, so its release workflow builds it:
    /// fast-forwards the staging trunk to the public trunk if needed, then tags that commit
    Tag {
        /// The version to tag (1.2.3 or v1.2.3)
        version: String,
        #[arg(long, value_name = "NAME")]
        tree: Option<String>,
        /// Check everything and change nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Run by the git hooks of a public tree
    #[command(subcommand)]
    Hook(HookCmd),
    /// Run by the generated workflows
    #[command(subcommand)]
    Ci(CiCmd),
    /// Keep the staging branches and the public repository in step. Alone, in a terminal:
    /// show what each branch needs and ask what to do; the subcommands are the sync
    /// workflow's steps
    Sync {
        #[command(subcommand)]
        mode: Option<SyncCmd>,
        #[arg(long, value_name = "NAME", global = true)]
        tree: Option<String>,
    },
}

#[derive(clap::Args)]
struct CheckArgs {
    /// The commits OLD..NEW of the public tree (default: what the current branch adds to the staging trunk)
    old: Option<String>,
    new: Option<String>,
    #[arg(long, value_name = "NAME")]
    tree: Option<String>,
    /// Identity, committer, date and signature rules only
    #[arg(long)]
    identity_only: bool,
    /// Print the findings but exit 0
    #[arg(long)]
    report: bool,
    /// Require a listed person's signature on the last commit
    #[arg(long)]
    require_head_signature: bool,
    /// Check what a hand-moved pointer adds: the pointer at BASE (a commit of the private repository) to the pointer at HEAD
    #[arg(long, value_name = "BASE", conflicts_with_all = ["old", "new", "public_pr", "keys"])]
    pointer: Option<String>,
    /// Check an outside contributor's pull request on the public repository
    #[arg(long, value_name = "NUMBER", conflicts_with_all = ["old", "new", "keys"])]
    public_pr: Option<u64>,
    /// With --public-pr: the public branch it targets (default: the trunk)
    #[arg(long, value_name = "BRANCH", requires = "public_pr")]
    base: Option<String>,
    /// Check that key-list changes of the private repository since BASE are signed by a listed key
    #[arg(long, value_name = "BASE", conflicts_with_all = ["old", "new"])]
    keys: Option<String>,
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print a setting, as dotted keys: rules.dates_match, tree.public.trunk
    Get { key: String },
    /// Set a setting; VALUE is TOML (true, 3, ["a", "b"]) or plain text for a string
    Set { key: String, value: String },
    /// Remove a setting, so its default applies
    Unset { key: String },
}

#[derive(Subcommand)]
enum HookCmd {
    /// Apply the AI attribution policy to a commit message file
    CommitMsg { file: PathBuf },
    /// Refuse a push outside the staging branches, then check what it adds
    PrePush { remote: String, url: Option<String> },
}

#[derive(Subcommand)]
enum CiCmd {
    /// Check a pull request's commits and report the required status
    Gate {
        #[arg(long, value_name = "NUMBER")]
        pr: u64,
    },
    /// Fast-forward a staging mainline to an approved, green pull request head
    Land { pr: u64 },
}

#[derive(Subcommand)]
enum SyncCmd {
    /// Print what each mainline branch needs
    Plan,
    /// Fast-forward staging branches to what landed publicly first
    Mirror {
        /// Then move the private repository's pointer to the staging trunk
        #[arg(long)]
        pointer: bool,
    },
    /// Check again, then fast-forward the public branches
    Publish {
        #[arg(long)]
        identity_only: bool,
    },
}

fn check_cmd(repo: &Repo, a: CheckArgs) -> Result<()> {
    if let Some(base) = &a.keys {
        let errors = signing::key_change_errors(&repo.root, Some(base), "HEAD")?;
        for e in &errors {
            println!("ERROR {e}");
        }
        println!(
            "curtain check: key-list changes in {base}..HEAD, {} error(s)",
            errors.len()
        );
        if !errors.is_empty() && !a.report {
            bail!("a change to the signing keys is not signed by a listed key");
        }
        return Ok(());
    }
    let (_, tree) = repo.pick_tree(a.tree.as_deref())?;
    let checker = check::Checker::new(repo, tree)?;
    let dir = checker.dir.clone();
    let mut extra_errors = vec![];
    let (old, new) = if let Some(base) = &a.pointer {
        let new = check::pointer(repo, tree, "HEAD")
            .ok_or_else(|| anyhow!("no {} submodule at HEAD", tree.path))?;
        let Some(old) = check::pointer(repo, tree, base) else {
            // The change that adds the submodule: its commit is public history already.
            println!(
                "curtain check: the {} pointer is introduced at {}; nothing to check",
                tree.path,
                git::short(&new)
            );
            return Ok(());
        };
        if old == new {
            println!("curtain check: the {} pointer did not move", tree.path);
            return Ok(());
        }
        if !check::on_staging_mainline(tree, &dir, &new) {
            extra_errors.push(format!(
                "{}/ points at {}, which is not on a staging trunk or release line: land it \
                 there through a pull request first",
                tree.path,
                git::short(&new)
            ));
        }
        (old, new)
    } else if let Some(pr) = a.public_pr {
        setup::checkout(repo, tree)?;
        git::git(
            &dir,
            [
                "fetch",
                "--quiet",
                "upstream",
                &format!("refs/pull/{pr}/head"),
            ],
        )?;
        let head = git::git(&dir, ["rev-parse", "FETCH_HEAD"])?;
        (
            format!("upstream/{}", a.base.as_deref().unwrap_or(&tree.trunk)),
            head,
        )
    } else {
        match (a.old.clone(), a.new.clone()) {
            (Some(old), Some(new)) => (old, new),
            (None, None) => {
                let base = [
                    format!("origin/{}{}", tree.prefix(), tree.trunk),
                    format!("upstream/{}", tree.trunk),
                ]
                .iter()
                .find_map(|r| git::try_git(&dir, ["merge-base", "HEAD", r]));
                (
                    base.unwrap_or_else(|| check::EMPTY_BASE.to_string()),
                    "HEAD".to_string(),
                )
            }
            _ => bail!("give both OLD and NEW, or neither"),
        }
    };
    let mut report = checker.range(
        &old,
        &new,
        check::Options {
            identity_only: a.identity_only,
            require_head_signature: a.require_head_signature,
        },
    )?;
    report.errors.extend(extra_errors);
    let label = format!(
        "{} {}..{}{}",
        tree.path,
        if old.is_empty() {
            "(start)"
        } else {
            git::short(&old)
        },
        git::short(&new),
        if a.identity_only {
            " (identity rules only)"
        } else {
            ""
        }
    );
    report.print(&label);
    if !report.ok() && !a.report {
        bail!("{} error(s)", report.errors.len());
    }
    Ok(())
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Cmd::Init(args) => init::run(*args),
        Cmd::Pin { version } => {
            let root = config::find_root(&std::env::current_dir()?)?;
            pin::run(&root, version.as_deref())
        }
        Cmd::Update { version, from } => {
            let root = config::find_root(&std::env::current_dir()?)?;
            update::run(&root, version.as_deref(), from.as_deref())
        }
        Cmd::Config(ConfigCmd::Get { key }) => settings::get(&key),
        Cmd::Config(ConfigCmd::Set { key, value }) => settings::set(&key, Some(&value)),
        Cmd::Config(ConfigCmd::Unset { key }) => settings::set(&key, None),
        Cmd::Tag {
            version,
            tree,
            dry_run,
        } => tag::run(&Repo::open()?, tree.as_deref(), &version, dry_run),
        Cmd::Setup { identity } => setup::run(&Repo::open()?, identity.as_deref()),
        Cmd::Start { topic, tree } => hooks::start(&Repo::open()?, tree.as_deref(), &topic),
        Cmd::Check(args) => check_cmd(&Repo::open()?, args),
        Cmd::Verify { reference, tree } => verify::run(&Repo::open()?, tree.as_deref(), &reference),
        Cmd::Status { offline } => status::run(&Repo::open()?, offline),
        Cmd::Agents => init::regenerate(&Repo::open()?),
        Cmd::Doctor => doctor::run(&Repo::open()?),
        Cmd::Admin {
            yes,
            dry_run,
            publish,
        } => admin::run(
            &Repo::open()?,
            admin::Options {
                yes,
                dry_run,
                publish,
            },
        ),
        Cmd::Release {
            reference,
            tree,
            dry_run,
        } => release::run(&Repo::open()?, tree.as_deref(), &reference, dry_run),
        Cmd::Hook(HookCmd::CommitMsg { file }) => hooks::commit_msg(&Repo::open()?, &file),
        Cmd::Hook(HookCmd::PrePush { remote, .. }) => hooks::pre_push(&Repo::open()?, &remote),
        Cmd::Ci(CiCmd::Gate { pr }) => ci::gate(&Repo::open()?, pr),
        Cmd::Ci(CiCmd::Land { pr }) => ci::land(&Repo::open()?, pr),
        Cmd::Sync { mode, tree } => {
            let repo = Repo::open()?;
            let mode = match mode {
                Some(SyncCmd::Plan) => sync::Mode::Plan,
                Some(SyncCmd::Mirror { pointer }) => sync::Mode::Mirror { pointer },
                Some(SyncCmd::Publish { identity_only }) => sync::Mode::Publish { identity_only },
                // Without a terminal there is nobody to ask: show the plan and change nothing.
                None if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() => {
                    return sync::interactive(&repo, tree.as_deref());
                }
                None => sync::Mode::Plan,
            };
            sync::run(&repo, tree.as_deref(), mode)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("curtain: {e:#}");
            ExitCode::FAILURE
        }
    }
}
