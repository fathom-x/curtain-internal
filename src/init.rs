//! `curtain init`: the setup wizard. It links a private repository to a public one, or
//! updates an existing link, and writes `curtain.toml` and everything generated from it.
//!
//! Every question has a flag, so the wizard is a front end to the same options. Without a
//! terminal, or with `--yes`, it takes the proposed answers and names the flag for any
//! required answer it lacks. Nothing is written before the review step, and nothing is ever
//! pushed.
use crate::attribution::Agents;
use crate::config::{self, Approval, Config, Policy, Repo, Require, split_identity, valid_name};
use crate::signing::KeySpec;
use crate::{agents, check, generated, git, presets, setup};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use toml_edit::{Array, DocumentMut, Item, Table, Value};

#[derive(clap::Args, Debug, Default)]
pub struct InitArgs {
    /// Link this private repository to the public repository at URL
    #[arg(long, value_name = "URL")]
    pub public: Option<String>,
    /// Create a new private repository around the public repository at URL
    #[arg(long, value_name = "URL", conflicts_with = "public")]
    pub from_public: Option<String>,
    /// With --from-public: where to create the private repository
    pub dir: Option<PathBuf>,
    /// Name of the tree's entry in curtain.toml
    #[arg(long, value_name = "NAME")]
    pub tree: Option<String>,
    /// Where the public tree is mounted
    #[arg(long, value_name = "DIR")]
    pub path: Option<String>,
    /// The public integration branch
    #[arg(long, value_name = "BRANCH")]
    pub trunk: Option<String>,
    /// Prefix of the staging branches in this repository, ending in a slash (default
    /// `internal/`; an existing link keeps its own)
    #[arg(long, value_name = "PREFIX")]
    pub staging_prefix: Option<String>,
    /// Regular expression for release-line branches (default '[0-9]+\.[0-9]+\.x', as in
    /// 1.4.x; '' for none)
    #[arg(long, value_name = "REGEX")]
    pub release_lines: Option<String>,
    /// A public branch that carries releases only; curtain never pushes it
    #[arg(long, value_name = "BRANCH")]
    pub release_pointer: Option<String>,
    /// A staging mainline the branch ruleset protects, as a glob under the staging prefix
    /// (repeat it; default: the trunk, and `[0-9]*.x` with the usual release lines). Every
    /// other staging branch is a topic branch
    #[arg(long = "protected", value_name = "GLOB")]
    pub protected: Vec<String>,
    /// The URL the sync workflow pushes to with the deploy key
    #[arg(long, value_name = "URL")]
    pub upstream_push: Option<String>,
    /// What approves a pull request for the land workflow: review (an approving review) or
    /// dispatch (the maintainer who dispatches it, with the admin or maintain role)
    #[arg(long, value_name = "review|dispatch")]
    pub land_approval: Option<Approval>,
    /// When the sync workflow runs besides after a land: a cron expression, or manual
    #[arg(long, value_name = "CRON|manual")]
    pub sync_schedule: Option<String>,
    /// Deploy keys that exist already: the environment of the private repository holding the
    /// staging key (default curtain-staging)
    #[arg(long, value_name = "NAME")]
    pub staging_environment: Option<String>,
    /// The secret holding the staging key's private half (default CURTAIN_STAGING_KEY)
    #[arg(long, value_name = "NAME")]
    pub staging_secret: Option<String>,
    /// The environment holding the publish key (default curtain-publish)
    #[arg(long, value_name = "NAME")]
    pub publish_environment: Option<String>,
    /// The secret holding the publish key's private half (default CURTAIN_PUBLISH_KEY)
    #[arg(long, value_name = "NAME")]
    pub publish_secret: Option<String>,
    /// A person and their public identity: "Name <email>" or key="Name <email>"
    #[arg(long = "human", value_name = "IDENTITY")]
    pub humans: Vec<String>,
    /// Another email address of a person, kept out of public commits and files: key=address
    #[arg(long = "alias", value_name = "KEY=ADDRESS")]
    pub aliases: Vec<String>,
    /// A public signing key: key=pgp:FINGERPRINT or key="ssh-ed25519 AAAA..."
    #[arg(long = "signing-key", value_name = "KEY=SPEC")]
    pub signing_keys: Vec<String>,
    /// An agent and its attribution policy: name or name=drop|replace|keep (`all` is every agent curtain knows)
    #[arg(long = "agent", value_name = "NAME[=POLICY]")]
    pub agents: Vec<String>,
    /// A pattern that recognises an agent (Rust regex syntax): name=regex
    #[arg(long = "agent-pattern", value_name = "NAME=REGEX")]
    pub agent_patterns: Vec<String>,
    /// The policy for agents nobody listed
    #[arg(long, value_name = "POLICY")]
    pub unlisted_agents: Option<Policy>,
    /// The one line that replaces attribution under the replace policy
    #[arg(long, value_name = "TRAILER", alias = "neutral-trailer")]
    pub replacement_trailer: Option<String>,
    /// Should all releases be signed? yes sets require = "releases", no sets "none"
    #[arg(long, value_name = "yes|no", value_parser = yes_no)]
    pub sign_releases: Option<bool>,
    /// Which public commits must be signed: none, releases, landed or all
    #[arg(long, value_name = "RULE", conflicts_with = "sign_releases")]
    pub require: Option<Require>,
    /// A name that must not appear in the public tree (the private repository's own is automatic)
    #[arg(long = "private-name", value_name = "NAME")]
    pub private_names: Vec<String>,
    /// Bare tracker numbers (#12) in public commits: forbid or allow
    #[arg(long, value_name = "forbid|allow")]
    pub tracker_refs: Option<String>,
    /// An extra pattern (Rust regex syntax) forbidden in added lines and messages
    #[arg(long = "forbid-pattern", value_name = "REGEX")]
    pub forbid_patterns: Vec<String>,
    /// Write AGENTS.md only, no tool-specific agent files
    #[arg(long)]
    pub no_agent_files: bool,
    /// The URL of the private repository. Inside a clone of the public repository, this
    /// alone creates the private repository around it, in a sibling directory
    #[arg(long, visible_alias = "private", value_name = "URL")]
    pub private_url: Option<String>,
    /// Take the proposed answers without prompting
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Show what would be written and stop
    #[arg(long)]
    pub dry_run: bool,
}

fn yes_no(s: &str) -> Result<bool, String> {
    match s.to_ascii_lowercase().as_str() {
        "yes" | "y" | "true" => Ok(true),
        "no" | "n" | "false" => Ok(false),
        _ => Err("answer yes or no".into()),
    }
}

struct Ui {
    interactive: bool,
}

impl Ui {
    fn line(&self, question: &str, proposed: &str) -> Result<String> {
        if !self.interactive {
            return Ok(proposed.to_string());
        }
        let mut out = std::io::stderr();
        if proposed.is_empty() {
            write!(out, "{question}: ")?;
        } else {
            write!(out, "{question} [{proposed}]: ")?;
        }
        out.flush()?;
        let mut answer = String::new();
        if std::io::stdin().lock().read_line(&mut answer)? == 0 {
            bail!("no answer (end of input)");
        }
        let answer = answer.trim();
        Ok(if answer.is_empty() {
            proposed.to_string()
        } else {
            answer.to_string()
        })
    }

    fn confirm(&self, question: &str, proposed: bool) -> Result<bool> {
        loop {
            let a = self.line(
                &format!("{question} (yes/no)"),
                if proposed { "yes" } else { "no" },
            )?;
            match yes_no(&a) {
                Ok(b) => return Ok(b),
                Err(_) => eprintln!("  answer yes or no"),
            }
        }
    }

    /// Asks until `parse` accepts the answer. Without a terminal a bad proposal is an error.
    fn parsed<T>(
        &self,
        question: &str,
        proposed: &str,
        parse: impl Fn(&str) -> Result<T>,
    ) -> Result<T> {
        loop {
            let a = self.line(question, proposed)?;
            match parse(&a) {
                Ok(v) => return Ok(v),
                Err(e) if self.interactive => eprintln!("  {e}"),
                Err(e) => return Err(e),
            }
        }
    }

    /// A multiple-choice question: the options are numbered from 1, and the answer is the
    /// chosen index. Without a terminal it takes `proposed`.
    fn choose(&self, question: &str, options: &[String], proposed: usize) -> Result<usize> {
        if !self.interactive {
            return Ok(proposed);
        }
        eprintln!("{question}");
        for (i, o) in options.iter().enumerate() {
            eprintln!("  {}) {o}", i + 1);
        }
        self.parsed("Choose", &(proposed + 1).to_string(), |s| {
            match s.parse::<usize>() {
                Ok(n) if (1..=options.len()).contains(&n) => Ok(n - 1),
                _ => bail!("answer a number from 1 to {}", options.len()),
            }
        })
    }

    fn step(&self, n: u8, title: &str) {
        if self.interactive {
            eprintln!("\n{n}. {title}");
        }
    }

    /// A line of context before a question, such as what curtain.toml holds already.
    fn note(&self, text: &str) {
        if self.interactive {
            eprintln!("{text}");
        }
    }
}

/// What a re-run's answer changes. A fresh link takes the answer as it is; an existing one
/// gets `None` when the answer is what it holds already (the key is left alone, with its
/// comment), and `Some("")` when the answer removes a value it holds.
fn changed(existing: bool, had: Option<&str>, chosen: Option<String>) -> Option<String> {
    if !existing {
        return chosen;
    }
    if chosen.as_deref() == had {
        return None;
    }
    Some(chosen.unwrap_or_default())
}

/// The value a key has after `changed`: the new one, or what was there.
fn effective(had: Option<&str>, change: &Option<String>) -> Option<String> {
    match change {
        Some(s) if s.is_empty() => None,
        Some(s) => Some(s.clone()),
        None => had.map(str::to_string),
    }
}

const REQUIRE: [Require; 4] = [
    Require::None,
    Require::Releases,
    Require::Landed,
    Require::All,
];

fn valid_trailer(s: &str) -> Result<String> {
    let ok = s.to_ascii_lowercase().starts_with("co-authored-by: ")
        && split_identity(&s["co-authored-by: ".len()..]).is_some();
    if ok {
        Ok(s.to_string())
    } else {
        bail!("write it as Co-authored-by: Name <email>")
    }
}

fn valid_prefix(p: &str) -> Result<String> {
    if !p.ends_with('/') || p.starts_with('/') {
        bail!(
            "--staging-prefix {p:?} must end with a slash and not start with one, as in internal/"
        );
    }
    Ok(p.to_string())
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Human {
    public: String,
    aliases: Vec<String>,
    keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct AgentEntry {
    policy: Option<Policy>,
    patterns: Vec<String>,
}

/// Everything the wizard decides. `None` leaves an existing value alone.
#[derive(Debug, Default)]
struct Answers {
    tree: String,
    path: String,
    upstream: String,
    trunk: String,
    staging_prefix: String,
    release_lines: Option<String>,
    release_pointer: Option<String>,
    protected: Option<Vec<String>>,
    upstream_push: Option<String>,
    land_approval: Option<Approval>,
    sync_schedule: Option<String>,
    keys: Option<config::Keys>,
    humans: BTreeMap<String, Human>,
    agents: BTreeMap<String, AgentEntry>,
    unlisted: Option<Policy>,
    replacement: Option<String>,
    require: Option<Require>,
    private_names: Vec<String>,
    tracker_refs: Option<String>,
    forbid_patterns: Vec<String>,
    no_agent_files: bool,
    /// Remove `[agents] files = []`, which turned the tool-specific files off.
    agent_files_on: bool,
    /// `private_names` is the whole list, not names to add to it.
    private_names_replace: bool,
    /// Signing keys given for agents, by agent.
    agent_keys: BTreeMap<String, Vec<String>>,
    /// Armored PGP public keys to write under `.curtain/keys/`, by fingerprint.
    key_files: BTreeMap<String, String>,
}

fn key_value<'a>(flag: &str, s: &'a str) -> Result<(&'a str, &'a str)> {
    let (k, v) = s
        .split_once('=')
        .ok_or_else(|| anyhow!("--{flag} takes KEY=VALUE, not {s:?}"))?;
    Ok((k.trim(), v.trim()))
}

/// A short config key for a person: the local part of the address, made safe.
fn key_for(identity: &str, taken: &BTreeMap<String, Human>) -> String {
    let (name, email) = split_identity(identity).unwrap_or((identity, identity));
    let first = name.split_whitespace().next().unwrap_or("").to_lowercase();
    let local = email.split('@').next().unwrap_or("").to_lowercase();
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect()
    };
    let base = [clean(&first), clean(&local)]
        .into_iter()
        .find(|k| !k.is_empty())
        .unwrap_or_else(|| "person".into());
    let mut key = base.clone();
    let mut n = 2;
    while taken.contains_key(&key) || presets::get(&key).is_some() {
        key = format!("{base}{n}");
        n += 1;
    }
    key
}

fn parse_identity(s: &str) -> Result<String> {
    split_identity(s)
        .map(|(n, e)| format!("{n} <{e}>"))
        .ok_or_else(|| anyhow!("write an identity as \"Name <email>\", not {s:?}"))
}

/// Release lines named after a semantic version's major and minor parts: `1.4.x`.
/// The answer (and `--agent` value) that lists every agent curtain knows.
const ALL_AGENTS: &str = "all";
/// The hourly choice for the sync schedule.
const HOURLY_SYNC: &str = "17 * * * *";
const SEMVER_RELEASE_LINES: &str = r"[0-9]+\.[0-9]+\.x";
/// Release lines named after a major version: `1.x`.
const MAJOR_RELEASE_LINES: &str = r"[0-9]+\.x";
/// Release lines named after a year and month: `2026.12.x`.
const CALVER_RELEASE_LINES: &str = r"[0-9]{4}\.[0-9]{2}\.x";

/// The HTTPS and SSH forms of a GitHub repository URL.
fn github_forms(url: &str) -> Option<(String, String)> {
    let slug = crate::ci::slug_of(url)?;
    Some((
        format!("https://github.com/{slug}"),
        format!("git@github.com:{slug}.git"),
    ))
}

/// Whether git can read a remote repository with the credentials at hand, without a prompt.
fn reachable(dir: &Path, url: &str) -> bool {
    let mut c = git::command(dir);
    // A probe must not stop at ssh's own questions (an unknown host key, a passphrase).
    if std::env::var_os("GIT_SSH_COMMAND").is_none()
        && git::try_git(dir, ["config", "core.sshCommand"]).is_none()
    {
        c.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    c.args(["ls-remote", "--quiet", "--heads", url])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// How to reach a GitHub repository: SSH or HTTPS, whichever works with this machine's keys
/// and credentials (git never asks for a password here).
/// What a public commit says about an agent that helped write it.
fn ask_policy(ui: &Ui, who: &str, proposed: Policy) -> Result<Policy> {
    const POLICIES: [Policy; 3] = [Policy::Drop, Policy::Replace, Policy::Keep];
    let options = [
        "Drop: remove its co-author trailer, session link and \"Generated with\" footer \
         (recommended)"
            .to_string(),
        "Replace: swap them for one co-author line of your own, such as \
         Co-authored-by: AI <ai@your-domain>, the same for every agent set to replace"
            .to_string(),
        "Keep: leave its attribution as the agent wrote it".to_string(),
    ];
    let i = ui.choose(
        &format!("What should public commits say about {who}?"),
        &options,
        POLICIES.iter().position(|p| *p == proposed).unwrap_or(0),
    )?;
    Ok(POLICIES[i])
}

fn choose_transport(ui: &Ui, root: &Path, url: String) -> Result<String> {
    let Some((https, ssh)) = github_forms(&url) else {
        return Ok(url);
    };
    let ssh_ok = reachable(root, &ssh);
    let https_ok = reachable(root, &https);
    let given_is_ssh = url == ssh || url.starts_with("ssh://") || url.starts_with("git@");
    let proposed = match (ssh_ok, https_ok) {
        (true, _) if given_is_ssh => "ssh",
        (_, true) if !given_is_ssh => "https",
        (true, false) => "ssh",
        (false, true) => "https",
        _ if given_is_ssh => "ssh",
        _ => "https",
    };
    if ui.interactive {
        eprintln!(
            "  git can read {slug} over: SSH {}, HTTPS {}",
            if ssh_ok { "yes" } else { "no" },
            if https_ok { "yes" } else { "no" },
            slug = crate::ci::slug_of(&url).unwrap_or_default()
        );
    }
    let answer = ui.parsed("Reach GitHub over ssh or https?", proposed, |s| match s {
        "ssh" | "https" => Ok(s.to_string()),
        _ => bail!("answer ssh or https"),
    })?;
    let chosen = if answer == "ssh" { ssh } else { https };
    if !ui.interactive && chosen != url && !given_is_ssh {
        eprintln!(
            "curtain init: {url} needs a password here; using {chosen}, which your SSH key reads"
        );
    }
    if !reachable(root, &chosen) {
        eprintln!(
            "curtain init: git cannot read {chosen} with this machine's credentials yet. For \
             SSH, add a key to your GitHub account (ssh -T git@github.com tests it); for HTTPS, \
             sign in with `gh auth login` and run `gh auth setup-git`."
        );
    }
    Ok(if given_is_ssh && answer == "ssh" {
        url
    } else {
        chosen
    })
}

/// The default branch of a remote repository, if it has one.
fn remote_default_branch(dir: &Path, url: &str) -> Option<String> {
    let out = git::try_git(dir, ["ls-remote", "--symref", url, "HEAD"])?;
    out.lines()
        .find_map(|l| l.strip_prefix("ref: refs/heads/"))
        .and_then(|l| l.split_whitespace().next())
        .map(str::to_string)
}

/// The public signing key git already uses in this clone, as a `signing_keys` entry, with
/// the armored key for a PGP one.
fn git_signing_key(dir: &Path) -> Option<(String, Option<String>)> {
    let key = git::try_git(dir, ["config", "user.signingkey"])?;
    let format = git::try_git(dir, ["config", "gpg.format"]).unwrap_or_else(|| "openpgp".into());
    if format == "ssh" {
        let literal = key.trim_start_matches("key::");
        let text = if literal.starts_with("ssh-")
            || literal.starts_with("ecdsa-")
            || literal.starts_with("sk-")
        {
            literal.to_string()
        } else {
            let path = match (key.strip_prefix("~/"), std::env::var_os("HOME")) {
                (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
                _ => PathBuf::from(&key),
            };
            let public = if path.extension().is_some_and(|e| e == "pub") {
                path
            } else {
                path.with_extension("pub")
            };
            std::fs::read_to_string(public).ok()?
        };
        match KeySpec::parse(&text).ok()? {
            KeySpec::Ssh(k) => Some((k, None)),
            _ => None,
        }
    } else if format == "openpgp" {
        let (fpr, armored) = export_pgp(&key)?;
        Some((format!("pgp:{fpr}"), Some(armored)))
    } else {
        None
    }
}

/// The primary fingerprint and armored public key of a key in the caller's keyring.
fn export_pgp(id: &str) -> Option<(String, String)> {
    let out = Command::new("gpg")
        .args(["--batch", "--with-colons", "--fingerprint", id])
        .output()
        .ok()?;
    let listing = String::from_utf8_lossy(&out.stdout).into_owned();
    let fpr = listing
        .lines()
        .find(|l| l.starts_with("fpr:"))?
        .split(':')
        .nth(9)?
        .to_string();
    let key = Command::new("gpg")
        .args(["--batch", "--armor", "--export", &fpr])
        .output()
        .ok()?;
    let armored = String::from_utf8_lossy(&key.stdout).into_owned();
    (key.status.success() && armored.contains("BEGIN PGP PUBLIC KEY")).then_some((fpr, armored))
}

/// Agents that left attribution in this repository's recent history.
fn agents_in_history(root: &Path) -> Vec<String> {
    let Ok(config) = Config::parse("version = 1\n") else {
        return vec![];
    };
    let Ok(scanner) = Agents::from_config(&config) else {
        return vec![];
    };
    let log = git::try_git(root, ["log", "-300", "--format=%b"]).unwrap_or_default();
    let mut found = vec![];
    for line in log.lines() {
        for hit in scanner.scan(line) {
            let name = scanner.agents[hit.agent].name.clone();
            if !found.contains(&name) {
                found.push(name);
            }
        }
    }
    found
}

fn gather(
    args: &InitArgs,
    ui: &Ui,
    root: &Path,
    existing: Option<&Config>,
    url: String,
) -> Result<Answers> {
    let mut a = Answers {
        no_agent_files: args.no_agent_files,
        ..Default::default()
    };
    let fresh = existing.is_none();

    // 2. The public tree.
    ui.step(2, "The public tree");
    a.tree = match (&args.tree, existing) {
        (Some(t), _) => t.clone(),
        (None, Some(c)) if c.tree.len() == 1 => c.tree.keys().next().unwrap().clone(),
        (None, Some(c)) if c.tree.len() > 1 => {
            bail!("curtain.toml has several trees; name one with --tree")
        }
        _ => "public".into(),
    };
    if !valid_name(&a.tree) {
        bail!("--tree {:?} may only use letters, digits, - and _", a.tree);
    }
    let current = existing.and_then(|c| c.tree.get(&a.tree));
    a.upstream = url;
    if current.is_some() {
        ui.note(&format!(
            "curtain.toml links the tree {:?} already; each question proposes what it holds.",
            a.tree
        ));
    }
    a.path = match &args.path {
        Some(p) => p.clone(),
        None => ui.line(
            "Where in this internal repository is the public tree mounted (a submodule \
             directory)?",
            current.map_or("public", |t| t.path.as_str()),
        )?,
    };
    a.trunk = match &args.trunk {
        Some(t) => t.clone(),
        None => ui.line(
            &format!(
                "Trunk of the public repository: the branch every reviewed change lands on \
                 (staged here as {}<trunk>)",
                current.map_or(config::DEFAULT_STAGING_PREFIX.to_string(), |t| t.prefix())
            ),
            current.map_or("dev", |t| t.trunk.as_str()),
        )?,
    };
    let had_lines = current.and_then(|t| t.release_lines.as_deref());
    let chosen_lines = match &args.release_lines {
        Some(r) => (!r.is_empty()).then(|| r.clone()),
        None => {
            let options = [
                format!("Semantic versions: 1.4.x, 2.0.x ({SEMVER_RELEASE_LINES})"),
                format!("Major versions: 1.x, 2.x ({MAJOR_RELEASE_LINES})"),
                format!("Calendar versions: 2026.12.x, 2027.03.x ({CALVER_RELEASE_LINES})"),
                "None: only the trunk and the release branch".to_string(),
                "Custom: a regular expression of my own".to_string(),
            ];
            let proposed = match (current, had_lines) {
                (Some(_), None) => 3,
                (_, Some(SEMVER_RELEASE_LINES)) | (None, None) => 0,
                (_, Some(MAJOR_RELEASE_LINES)) => 1,
                (_, Some(CALVER_RELEASE_LINES)) => 2,
                (_, Some(_)) => 4,
            };
            match ui.choose(
                "Release-line branches of the public repository (maintenance branches that \
                 take backports, which land and publish like the trunk):",
                &options,
                proposed,
            )? {
                0 => Some(SEMVER_RELEASE_LINES.to_string()),
                1 => Some(MAJOR_RELEASE_LINES.to_string()),
                2 => Some(CALVER_RELEASE_LINES.to_string()),
                3 => None,
                _ => {
                    let r = ui.parsed(
                        "Regular expression for release-line branches",
                        had_lines.unwrap_or(""),
                        |s| {
                            if s.is_empty() {
                                bail!("a regular expression is required")
                            }
                            regex::Regex::new(&format!("^(?:{s})$"))
                                .map(|_| s.to_string())
                                .map_err(|e| anyhow!("not a regular expression: {e}"))
                        },
                    )?;
                    Some(r)
                }
            }
        }
    };
    a.release_lines = changed(current.is_some(), had_lines, chosen_lines);
    let lines_now = effective(had_lines, &a.release_lines);
    let had_pointer = current.and_then(|t| t.release_pointer.as_deref());
    let chosen_pointer = match &args.release_pointer {
        Some(r) => (!r.is_empty()).then(|| r.clone()),
        None => {
            // Changes reach the release branch through the trunk. The public repository's
            // default branch is the usual one, unless it is the trunk already (a repository
            // that defaults to dev): then main. A re-run proposes what the link holds.
            let proposed = match current {
                Some(_) => had_pointer.unwrap_or("-").to_string(),
                None => remote_default_branch(root, &a.upstream)
                    .filter(|d| *d != a.trunk)
                    .unwrap_or_else(|| "main".into()),
            };
            let r = ui.line(
                &format!(
                    "Release branch of the public repository, fed by {trunk}: it moves only \
                     when you release, to a signed commit already on {trunk} (- for none)",
                    trunk = a.trunk
                ),
                if proposed == a.trunk || proposed.is_empty() {
                    "-"
                } else {
                    proposed.as_str()
                },
            )?;
            (!r.is_empty() && r != "-").then_some(r)
        }
    };
    a.release_pointer = changed(current.is_some(), had_pointer, chosen_pointer);
    if effective(had_pointer, &a.release_pointer).as_deref() == Some(a.trunk.as_str()) {
        bail!(
            "the release branch and the trunk are both {:?}: changes reach the release \
             branch through the trunk, so they must differ",
            a.trunk
        );
    }
    a.staging_prefix = match (&args.staging_prefix, current) {
        (Some(p), _) => valid_prefix(p)?,
        (None, Some(t)) => ui.parsed(
            "Prefix of the staging branches in this repository",
            &t.prefix(),
            valid_prefix,
        )?,
        _ => config::DEFAULT_STAGING_PREFIX.to_string(),
    };
    let prefix = a.staging_prefix.clone();
    // What the ruleset protects now: the listed globs, or the trunk alone when none are.
    let had_protected: Option<Vec<String>> = current.map(|t| {
        if t.protected.is_empty() {
            vec![a.trunk.clone()]
        } else {
            t.protected.clone()
        }
    });
    a.protected = if !args.protected.is_empty() {
        Some(args.protected.clone())
    } else {
        let release = lines_now.clone();
        let trunk = a.trunk.clone();
        let release_glob = match release.as_deref() {
            Some(SEMVER_RELEASE_LINES | MAJOR_RELEASE_LINES | CALVER_RELEASE_LINES) => {
                Some("[0-9]*.x".to_string())
            }
            _ => None,
        };
        // Mirroring needs a glob for the release lines; a custom expression has none.
        let mirror = match (&release, &release_glob) {
            (None, _) => Some(vec![trunk.clone()]),
            (Some(_), Some(g)) => Some(vec![trunk.clone(), g.clone()]),
            (Some(_), None) => None,
        };
        let mut options = vec![];
        if let Some(m) = &mirror {
            options.push(format!(
                "Mirror the public mainlines: {} (recommended)",
                m.iter()
                    .map(|g| format!("{prefix}{g}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let trunk_only = release.is_some().then_some(options.len());
        if trunk_only.is_some() {
            options.push(format!("The trunk only: {prefix}{trunk}"));
        }
        options.push("Custom: globs of my own".to_string());
        let custom_index = options.len() - 1;
        let proposed = match &had_protected {
            None => 0,
            Some(h) if mirror.as_ref() == Some(h) => 0,
            Some(h) if trunk_only.is_some() && *h == [trunk.clone()] => trunk_only.unwrap(),
            Some(_) => custom_index,
        };
        let choice = ui.choose(
            &format!(
                "Which staging branches does the branch ruleset protect? Only the land and \
                 sync workflows can move them; every other {prefix} branch is a topic branch \
                 that contributors push and rewrite:"
            ),
            &options,
            proposed,
        )?;
        let globs: Vec<String> = if choice == custom_index {
            ui.parsed(
                &format!("Globs under {prefix}, comma-separated"),
                &had_protected
                    .clone()
                    .or_else(|| mirror.clone())
                    .unwrap_or_else(|| vec![trunk.clone()])
                    .join(", "),
                |s| {
                    let globs: Vec<String> = s
                        .split(',')
                        .map(|g| g.trim().to_string())
                        .filter(|g| !g.is_empty())
                        .collect();
                    if globs.is_empty() {
                        bail!("name at least the trunk")
                    }
                    Ok(globs)
                },
            )?
        } else if mirror.is_some() && choice == 0 {
            mirror.clone().unwrap_or_default()
        } else {
            vec![trunk.clone()]
        };
        match &had_protected {
            Some(h) => (globs != *h).then_some(globs),
            None => (globs != [a.trunk.clone()]).then_some(globs),
        }
    };
    a.upstream_push = args.upstream_push.clone().or_else(|| {
        // The sync workflow publishes with an SSH deploy key.
        (fresh || current.is_none_or(|t| t.upstream != a.upstream))
            .then(|| crate::ci::slug_of(&a.upstream).map(|s| format!("git@github.com:{s}.git")))
            .flatten()
    });

    // How changes land and when the sync workflow runs: repository-wide settings, asked
    // with the tree because they move its branches.
    let had_approval = existing.map(|c| c.land.approval);
    let approval = match args.land_approval {
        Some(a) => a,
        None => {
            const APPROVALS: [Approval; 2] = [Approval::Review, Approval::Dispatch];
            let options = [
                "An approving review: the pull request needs a reviewer's approval before a \
                 maintainer dispatches the land workflow (recommended for teams)"
                    .to_string(),
                "The dispatch: the maintainer who dispatches the land workflow is the approval \
                 (admin or maintain role; a review requesting changes still blocks)"
                    .to_string(),
            ];
            let proposed = had_approval.unwrap_or_default();
            APPROVALS[ui.choose(
                "What approves a pull request into a staging mainline for landing?",
                &options,
                APPROVALS.iter().position(|a| *a == proposed).unwrap_or(0),
            )?]
        }
    };
    a.land_approval = match had_approval {
        Some(h) if h == approval => None,
        _ => Some(approval),
    };
    let had_cron = existing.map_or(Some(config::DEFAULT_SYNC_SCHEDULE.to_string()), |c| {
        c.sync.cron().map(str::to_string)
    });
    let schedule = match &args.sync_schedule {
        Some(s) => {
            config::check_schedule(s).context("--sync-schedule")?;
            s.trim().to_string()
        }
        None => {
            let options = [
                format!(
                    "Every 10 minutes ({}): what lands publicly first is mirrored without \
                     anyone asking (recommended)",
                    config::DEFAULT_SYNC_SCHEDULE
                ),
                format!("Hourly ({HOURLY_SYNC})"),
                "Manual: only after a land, or when dispatched by hand".to_string(),
                "Custom: a cron expression of my own".to_string(),
            ];
            let proposed = match had_cron.as_deref() {
                Some(config::DEFAULT_SYNC_SCHEDULE) => 0,
                Some(HOURLY_SYNC) => 1,
                None => 2,
                Some(_) => 3,
            };
            match ui.choose(
                "When does the sync workflow run, besides after every land?",
                &options,
                proposed,
            )? {
                0 => config::DEFAULT_SYNC_SCHEDULE.to_string(),
                1 => HOURLY_SYNC.to_string(),
                2 => config::MANUAL_SYNC.to_string(),
                _ => ui.parsed(
                    "Cron expression (five fields, UTC)",
                    had_cron.as_deref().unwrap_or(config::DEFAULT_SYNC_SCHEDULE),
                    |s| {
                        config::check_schedule(s)?;
                        Ok(s.trim().to_string())
                    },
                )?,
            }
        }
    };
    // What the answer means, compared with what the link means now.
    let means = |s: &str| (s != config::MANUAL_SYNC).then(|| s.to_string());
    // The same meaning keeps the key as written, or absent.
    a.sync_schedule = (existing.is_none() || means(&schedule) != had_cron).then_some(schedule);

    // The deploy keys: the ones `curtain admin` makes, or keys that exist already.
    let had_keys = existing.map(|c| c.keys.clone()).unwrap_or_default();
    let flags = [
        &args.staging_environment,
        &args.staging_secret,
        &args.publish_environment,
        &args.publish_secret,
    ];
    let keys = if flags.iter().any(|f| f.is_some()) {
        let pick = |f: &Option<String>, had: &str| f.clone().unwrap_or_else(|| had.to_string());
        config::Keys {
            staging_environment: pick(&args.staging_environment, &had_keys.staging_environment),
            staging_secret: pick(&args.staging_secret, &had_keys.staging_secret),
            publish_environment: pick(&args.publish_environment, &had_keys.publish_environment),
            publish_secret: pick(&args.publish_secret, &had_keys.publish_secret),
        }
    } else {
        let options = [
            format!(
                "curtain admin makes them: secrets {} and {} in the {} and {} environments \
                 (recommended)",
                config::DEFAULT_STAGING_SECRET,
                config::DEFAULT_PUBLISH_SECRET,
                config::DEFAULT_STAGING_ENVIRONMENT,
                config::DEFAULT_PUBLISH_ENVIRONMENT
            ),
            "They exist already: name their environments and secrets".to_string(),
        ];
        let custom = had_keys != config::Keys::default();
        match ui.choose(
            "The land and sync workflows push with two deploy keys, kept as secrets of this \
             repository's environments. Where are they?",
            &options,
            usize::from(custom),
        )? {
            0 => config::Keys::default(),
            _ => {
                let env = |q: &str, had: &str| {
                    ui.parsed(q, had, |s| {
                        config::check_environment(s.trim())?;
                        Ok(s.trim().to_string())
                    })
                };
                let secret = |q: &str, had: &str| {
                    ui.parsed(q, had, |s| {
                        config::check_secret(s.trim())?;
                        Ok(s.trim().to_string())
                    })
                };
                config::Keys {
                    staging_environment: env(
                        "Environment of the staging key (pushes the staging branches)",
                        &had_keys.staging_environment,
                    )?,
                    staging_secret: secret("Secret of the staging key", &had_keys.staging_secret)?,
                    publish_environment: env(
                        "Environment of the publish key (pushes the public repository)",
                        &had_keys.publish_environment,
                    )?,
                    publish_secret: secret("Secret of the publish key", &had_keys.publish_secret)?,
                }
            }
        }
    };
    keys.validate().context("the deploy keys")?;
    a.keys = (keys != had_keys).then_some(keys);

    // 3. People.
    ui.step(3, "People: who may appear in public history");
    if let Some(c) = existing {
        for (name, h) in c.humans() {
            a.humans.insert(
                name.clone(),
                Human {
                    public: h.public.clone().unwrap_or_default(),
                    aliases: h.aliases.clone(),
                    keys: h.signing_keys.clone(),
                },
            );
        }
    }
    for h in &args.humans {
        let (key, identity) = match h.split_once('=') {
            Some((k, v)) if !k.contains('<') => (Some(k.trim().to_string()), v.trim()),
            _ => (None, h.as_str()),
        };
        let public = parse_identity(identity).context("--human")?;
        let key = key
            .or_else(|| {
                a.humans
                    .iter()
                    .find(|(_, x)| x.public == public)
                    .map(|(k, _)| k.clone())
            })
            .unwrap_or_else(|| key_for(&public, &a.humans));
        if !valid_name(&key) {
            bail!("--human key {key:?} may only use letters, digits, - and _");
        }
        a.humans.entry(key).or_default().public = public;
    }
    let me = match (
        git::try_git(root, ["config", "user.name"]),
        git::try_git(root, ["config", "user.email"]),
    ) {
        (Some(n), Some(e)) => Some(format!("{n} <{e}>")),
        _ => None,
    };
    if a.humans.is_empty() && !ui.interactive {
        // The proposed answer is whoever git commits as in this clone.
        let public = me
            .as_deref()
            .and_then(|m| parse_identity(m).ok())
            .ok_or_else(|| {
                anyhow!("at least one person is required: pass --human \"Name <email>\"")
            })?;
        let key = key_for(&public, &a.humans);
        a.humans.entry(key).or_default().public = public;
    }
    // A re-run lists the people already there and offers to add more.
    let mut adding = a.humans.is_empty();
    if !adding && !fresh && args.humans.is_empty() && ui.interactive {
        ui.note("Listed in curtain.toml:");
        for (key, h) in &a.humans {
            let keys = if h.keys.is_empty() {
                "no signing key".to_string()
            } else {
                h.keys
                    .iter()
                    .map(|k| clip(k))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            ui.note(&format!("  {key}: {} ({keys})", h.public));
        }
        adding = ui.confirm("Add another person?", false)?;
    }
    if adding {
        loop {
            let proposed = if a.humans.is_empty() {
                me.clone().unwrap_or_default()
            } else {
                String::new()
            };
            let public = ui.parsed(
                "Public identity of a person (Name <email>)",
                &proposed,
                parse_identity,
            )?;
            let key = ui.parsed("  Short name for them", &key_for(&public, &a.humans), |k| {
                if valid_name(k) {
                    Ok(k.to_string())
                } else {
                    bail!("letters, digits, - and _ only")
                }
            })?;
            a.humans.entry(key).or_default().public = public;
            if !ui.confirm("Add another person?", false)? {
                break;
            }
        }
    }
    for al in &args.aliases {
        let (key, address) = key_value("alias", al)?;
        let people = names(&a.humans);
        let human = a
            .humans
            .get_mut(key)
            .ok_or_else(|| anyhow!("--alias {key}=...: no person {key:?} (people: {people})"))?;
        if !human.aliases.iter().any(|x| x == address) {
            human.aliases.push(address.to_string());
        }
    }
    for sk in &args.signing_keys {
        let (key, spec) = key_value("signing-key", sk)?;
        let parsed = KeySpec::parse(spec).context("--signing-key")?;
        let entry = match &parsed {
            KeySpec::Pgp(fpr) => {
                if !root.join(KeySpec::key_file(fpr)).is_file() {
                    let (_, armored) = export_pgp(fpr).ok_or_else(|| {
                        anyhow!(
                            "--signing-key {key}=pgp:{fpr}: that key is not in your gpg keyring. \
                             Import it, or put its armored public key at {}",
                            KeySpec::key_file(fpr)
                        )
                    })?;
                    a.key_files.insert(fpr.clone(), armored);
                }
                format!("pgp:{fpr}")
            }
            KeySpec::Ssh(k) => k.clone(),
        };
        if let Some(h) = a.humans.get_mut(key) {
            if !h.keys.contains(&entry) {
                h.keys.push(entry);
            }
        } else {
            // An agent's key: recorded on its entry below.
            a.agents.entry(key.to_string()).or_insert(AgentEntry {
                policy: None,
                patterns: vec![],
            });
            a.agent_keys.entry(key.to_string()).or_default().push(entry);
        }
    }
    // Propose the key git already signs with here, for the person running the wizard.
    if fresh && args.signing_keys.is_empty() {
        let mine = me.as_ref().and_then(|m| {
            a.humans
                .iter()
                .find(|(_, h)| &h.public == m)
                .map(|(k, _)| k.clone())
        });
        if let (Some(key), Some((entry, armored))) = (mine, git_signing_key(root))
            && ui.confirm(
                &format!(
                    "git signs with {}. List it as {key}'s signing key?",
                    clip(&entry)
                ),
                true,
            )?
        {
            if let (Some(fpr), Some(armored)) = (entry.strip_prefix("pgp:"), armored) {
                a.key_files.insert(fpr.to_string(), armored);
            }
            a.humans.get_mut(&key).unwrap().keys.push(entry);
        }
    }
    let any_key = a.humans.values().any(|h| !h.keys.is_empty());
    a.require = match (args.require, args.sign_releases) {
        (Some(r), _) => Some(r),
        (None, Some(yes)) => Some(if yes {
            Require::Releases
        } else {
            Require::None
        }),
        _ if fresh => Some(if ui.confirm("Should all releases be signed?", any_key)? {
            Require::Releases
        } else {
            Require::None
        }),
        _ => {
            let had = existing.map(|c| c.signing.require).unwrap_or_default();
            let options = [
                "None: no signature is required".to_string(),
                "Releases: the commit being shipped, and the head of a pull request into a \
                 release line"
                    .to_string(),
                "Landed: the head of every pull request into a staging mainline".to_string(),
                "All: every public commit".to_string(),
            ];
            let i = ui.choose(
                "Which public commits must carry a listed person's signature?",
                &options,
                REQUIRE.iter().position(|r| *r == had).unwrap_or(0),
            )?;
            (REQUIRE[i] != had).then_some(REQUIRE[i])
        }
    };
    if matches!(a.require, Some(r) if r != Require::None) && !any_key {
        eprintln!(
            "curtain init: signing is required but nobody has a signing key yet; add one with \
             --signing-key KEY=SPEC before the first release"
        );
    }

    // 4. Agents.
    ui.step(
        4,
        "Agents: which ones work here, and what happens to their attribution",
    );
    if let Some(c) = existing {
        for (name, ag) in c.agents() {
            a.agents.entry(name.clone()).or_insert(AgentEntry {
                policy: ag.attribution,
                patterns: ag.patterns.clone(),
            });
        }
    }
    // A re-run asks each listed agent's policy again, proposing the one it has.
    let review_agents = !fresh && args.agents.is_empty() && ui.interactive;
    if review_agents {
        let default = existing.map(|c| c.attribution.default).unwrap_or_default();
        for (name, e) in a.agents.iter_mut() {
            let had = e.policy.unwrap_or(default);
            let p = ask_policy(ui, name, had)?;
            if p != had {
                e.policy = Some(p);
            }
        }
    }
    let listed_before = a.agents.len();
    let mut listed: Vec<(String, Option<Policy>)> = vec![];
    for ag in &args.agents {
        let (name, policy) = match ag.split_once('=') {
            Some((n, p)) => (
                n.trim(),
                Some(p.trim().parse::<Policy>().context("--agent")?),
            ),
            None => (ag.trim(), None),
        };
        if name == ALL_AGENTS {
            listed.extend(
                presets::names()
                    .into_iter()
                    .map(|n| (n.to_string(), policy)),
            );
        } else {
            listed.push((name.to_string(), policy));
        }
    }
    for (name, policy) in &listed {
        let (name, policy) = (name.as_str(), *policy);
        if !valid_name(name) {
            bail!("--agent {name:?} may only use letters, digits, - and _");
        }
        if a.humans.contains_key(name) {
            bail!("--agent {name}: {name} is already a person in curtain.toml");
        }
        let e = a.agents.entry(name.to_string()).or_insert(AgentEntry {
            policy: None,
            patterns: vec![],
        });
        e.policy = policy.or(e.policy);
    }
    for ap in &args.agent_patterns {
        let (name, pattern) = key_value("agent-pattern", ap)?;
        regex::Regex::new(pattern)
            .with_context(|| format!("--agent-pattern {name}: {pattern:?}"))?;
        let e = a.agents.get_mut(name).ok_or_else(|| {
            anyhow!("--agent-pattern {name}=...: list the agent with --agent {name}")
        })?;
        if !e.patterns.iter().any(|p| p == pattern) {
            e.patterns.push(pattern.to_string());
        }
    }
    if (fresh && args.agents.is_empty() && listed_before == 0) || review_agents {
        let answer = if review_agents {
            ui.line(
                &format!(
                    "Any other agents that work here? (comma-separated, or {ALL_AGENTS}; \
                     known: {}; blank for none)",
                    presets::names().join(", ")
                ),
                "",
            )?
        } else {
            let mut proposed: Vec<String> = presets::detect_in_repo(root)
                .iter()
                .map(|s| s.to_string())
                .collect();
            for name in agents_in_history(root) {
                if !proposed.contains(&name) {
                    proposed.push(name);
                }
            }
            ui.line(
                &format!(
                    "Which agents work here? (comma-separated, or {ALL_AGENTS}; known: {})",
                    presets::names().join(", ")
                ),
                &proposed.join(", "),
            )?
        };
        let mut names = vec![];
        let mut all = false;
        for name in split_list(&answer) {
            if name.eq_ignore_ascii_case(ALL_AGENTS) {
                all = true;
                for n in presets::names() {
                    if !names.iter().any(|x| x == n) {
                        names.push(n.to_string());
                    }
                }
            } else if !names.contains(&name) {
                names.push(name);
            }
        }
        // A re-run asked about the agents listed already.
        if review_agents {
            names.retain(|n| !a.agents.contains_key(n));
        }
        // With every known agent, one answer covers them all.
        let shared = if all && !names.is_empty() {
            Some(ask_policy(ui, "these agents", Policy::Drop)?)
        } else {
            None
        };
        for name in names {
            if !valid_name(&name) || a.humans.contains_key(&name) {
                bail!("{name:?} is not usable as an agent name");
            }
            let policy = match shared {
                Some(p) => p,
                None => ask_policy(ui, &name, Policy::Drop)?,
            };
            let mut patterns = vec![];
            if presets::get(&name).is_none() {
                let p = ui.line(
                    &format!("  {name} is not an agent curtain knows. A regex that recognises it"),
                    "",
                )?;
                if p.is_empty() {
                    bail!(
                        "an agent curtain does not know needs a pattern: --agent-pattern {name}=REGEX"
                    );
                }
                regex::Regex::new(&p).context("that pattern")?;
                patterns.push(p);
            }
            a.agents.insert(
                name,
                AgentEntry {
                    policy: Some(policy),
                    patterns,
                },
            );
        }
    }
    a.unlisted = match (args.unlisted_agents, fresh) {
        (Some(p), _) => Some(p),
        (None, true) => Some(ask_policy(ui, "agents nobody listed", Policy::Drop)?),
        (None, false) if ui.interactive => {
            let had = existing
                .map(|c| c.attribution.unlisted_agents)
                .unwrap_or_default();
            let p = ask_policy(ui, "agents nobody listed", had)?;
            (p != had).then_some(p)
        }
        _ => None,
    };
    let default_policy = existing.map(|c| c.attribution.default).unwrap_or_default();
    let replace_used = a.unlisted == Some(Policy::Replace)
        || a.agents
            .values()
            .any(|e| e.policy.unwrap_or(default_policy) == Policy::Replace);
    let have_replacement = existing.and_then(|c| c.attribution.replacement_trailer.clone());
    a.replacement = match (&args.replacement_trailer, replace_used, have_replacement) {
        (Some(t), _, _) => Some(t.clone()),
        (None, true, None) => {
            if !ui.interactive {
                bail!(
                    "the replace policy needs --replacement-trailer \"Co-authored-by: AI <address the project owns>\""
                );
            }
            Some(ui.parsed(
                "The replacement line (Co-authored-by: Name <address the project owns>)",
                "",
                valid_trailer,
            )?)
        }
        (None, true, Some(had)) if ui.interactive => {
            let t = ui.parsed(
                "The replacement line (Co-authored-by: Name <address the project owns>)",
                &had,
                valid_trailer,
            )?;
            (t != had).then_some(t)
        }
        _ => None,
    };

    // 5. Rules.
    ui.step(5, "Rules: what must not appear in the public tree");
    for n in &args.private_names {
        if !a.private_names.contains(n) {
            a.private_names.push(n.clone());
        }
    }
    a.forbid_patterns = args.forbid_patterns.clone();
    for p in &a.forbid_patterns {
        regex::Regex::new(p).with_context(|| format!("--forbid-pattern {p:?}"))?;
    }
    let had_names: Vec<String> = existing
        .map(|c| c.rules.private_names.clone())
        .unwrap_or_default();
    let review_names = !fresh && ui.interactive && args.private_names.is_empty();
    if (fresh && args.private_names.is_empty()) || review_names {
        let own = git::try_git(root, ["remote", "get-url", "origin"])
            .as_deref()
            .and_then(check::repo_name);
        let question = match &own {
            Some(own) => format!(
                "Private names, handles and email addresses to keep out of public commits and \
                 files, besides {own:?}, which is automatic (comma-separated, blank for none)"
            ),
            None => "Private names, handles and email addresses to keep out of public commits \
                     and files; this repository's own name is automatic (comma-separated, blank \
                     for none)"
                .into(),
        };
        let question = if review_names {
            format!("{question}; the answer replaces the list, - for none")
        } else {
            question
        };
        let proposed = if had_names.is_empty() && review_names {
            "-".to_string()
        } else {
            had_names.join(", ")
        };
        let answer = ui.line(&question, &proposed)?;
        for n in split_list(&answer).into_iter().filter(|n| n != "-") {
            // A name the list holds already stays a name.
            if n.contains('@') && !had_names.contains(&n) {
                if a.humans.values().any(|h| {
                    h.public
                        .to_lowercase()
                        .contains(&format!("<{}>", n.to_lowercase()))
                }) {
                    eprintln!("  Skipped {n}: it is a public identity's address");
                    continue;
                }
                // An address is a person's: a commit authored with it is refused too.
                let people: Vec<String> = a.humans.keys().cloned().collect();
                let owner = match people.len() {
                    0 => None,
                    1 => Some(people[0].clone()),
                    _ => {
                        let mut options: Vec<String> = a
                            .humans
                            .iter()
                            .map(|(k, h)| format!("{k}: {}", h.public))
                            .collect();
                        options.push("Nobody listed here".into());
                        let i = ui.choose(&format!("  Whose address is {n}?"), &options, 0)?;
                        people.get(i).cloned()
                    }
                };
                if let Some(owner) = owner {
                    let h = a.humans.get_mut(&owner).expect("listed above");
                    if !h.aliases.contains(&n) {
                        h.aliases.push(n);
                    }
                    continue;
                }
            }
            if !a.private_names.contains(&n) {
                a.private_names.push(n);
            }
        }
        // The answer is the whole list: a name left out of it is removed.
        if review_names {
            if a.private_names == had_names {
                a.private_names.clear();
            } else {
                a.private_names_replace = true;
            }
        }
    }
    let had_refs = match existing.map(|c| c.rules.tracker_refs) {
        Some(config::TrackerRefs::Allow) => "allow",
        _ => "forbid",
    };
    a.tracker_refs = match (&args.tracker_refs, fresh) {
        (Some(t), _) => Some(t.clone()),
        (None, true) => Some(ui.line(
            "Bare tracker numbers like #12 in public commits (forbid, allow)",
            "forbid",
        )?),
        (None, false) if ui.interactive => {
            let t = ui.line(
                "Bare tracker numbers like #12 in public commits (forbid, allow)",
                had_refs,
            )?;
            (t != had_refs).then_some(t)
        }
        _ => None,
    };
    if let Some(t) = &a.tracker_refs
        && t != "forbid"
        && t != "allow"
    {
        bail!("tracker numbers are either forbid or allow, not {t:?}");
    }

    // 6. Agent files.
    ui.step(6, "Agent files");
    let with_files: Vec<&String> = a
        .agents
        .keys()
        .filter(|n| presets::get(n).is_some())
        .collect();
    // `[agents] files = []` turns them off; a list of names is left to the file.
    let had_files = existing.map(|c| c.agents_table.files.clone());
    if !fresh
        && !a.no_agent_files
        && !with_files.is_empty()
        && ui.interactive
        && let Some(files) = had_files
        && files.as_ref().is_none_or(|f| f.is_empty())
    {
        let had_on = files.is_none();
        let list: Vec<&str> = with_files.iter().map(|s| s.as_str()).collect();
        let on = ui.confirm(
            &format!(
                "AGENTS.md is always written. Also write the tool-specific files for {}?",
                list.join(", ")
            ),
            had_on,
        )?;
        a.no_agent_files = had_on && !on;
        a.agent_files_on = !had_on && on;
    }
    if fresh && !a.no_agent_files && !with_files.is_empty() && ui.interactive {
        let list: Vec<&str> = with_files.iter().map(|s| s.as_str()).collect();
        a.no_agent_files = !ui.confirm(
            &format!(
                "AGENTS.md is always written. Also write the tool-specific files for {}?",
                list.join(", ")
            ),
            true,
        )?;
    }
    Ok(a)
}

fn names(humans: &BTreeMap<String, Human>) -> String {
    humans.keys().cloned().collect::<Vec<_>>().join(", ")
}

fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

fn clip(s: &str) -> String {
    if s.len() > 44 {
        format!("{}...", &s[..44])
    } else {
        s.to_string()
    }
}

// ---- Editing curtain.toml in place ---------------------------------------------------------

const HEADER: &str = "version = 1\n";

fn table<'a>(doc: &'a mut DocumentMut, path: &[&str], comment: &str) -> &'a mut Table {
    let mut t = doc.as_table_mut();
    for (i, key) in path.iter().enumerate() {
        let last = i + 1 == path.len();
        if !t.contains_key(key) {
            let mut new = Table::new();
            if last {
                if !comment.is_empty() {
                    let lines: Vec<String> = comment.lines().map(|l| format!("# {l}")).collect();
                    new.decor_mut()
                        .set_prefix(format!("\n{}\n", lines.join("\n")));
                }
            } else {
                new.set_implicit(true);
            }
            t.insert(key, Item::Table(new));
        }
        t = t[key].as_table_mut().expect("a table");
    }
    t
}

/// Sets a key only when its value differs, keeping the comment beside an existing value.
fn set(t: &mut Table, key: &str, new: Value) {
    match t.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            let same = match (&*old, &new) {
                (Value::Array(a), Value::Array(b)) => {
                    a.len() == b.len()
                        && a.iter()
                            .zip(b.iter())
                            .all(|(x, y)| x.as_str() == y.as_str() && x.as_str().is_some())
                }
                (a, b) => {
                    (a.as_str().is_some() && a.as_str() == b.as_str())
                        || (a.as_bool().is_some() && a.as_bool() == b.as_bool())
                }
            };
            if !same {
                let decor = old.decor().clone();
                *old = new;
                *old.decor_mut() = decor;
            }
        }
        None => {
            t.insert(key, Item::Value(new));
        }
    }
}

fn strings(list: &[String]) -> Value {
    let mut a = Array::new();
    for s in list {
        a.push(s.as_str());
    }
    Value::Array(a)
}

/// Adds the items of `add` that an existing array lacks; never removes one.
fn extend(t: &mut Table, key: &str, add: &[String]) {
    let mut all: Vec<String> = t
        .get(key)
        .and_then(Item::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let before = all.len();
    for s in add {
        if !all.contains(s) {
            all.push(s.clone());
        }
    }
    if all.len() != before || (!t.contains_key(key) && !add.is_empty()) {
        set(t, key, strings(&all));
    }
}

fn apply(doc: &mut DocumentMut, a: &Answers, fresh: bool) {
    if fresh {
        let t = table(
            doc,
            &["curtain"],
            "The curtain release this project runs. Hooks, CI and agent sessions refuse any other,\n\
             and .curtain/install.sh downloads it and checks the SHA-256 recorded here.\n\
             `curtain update` changes both.",
        );
        set(t, "version", config::VERSION.into());
    }
    let t = table(
        doc,
        &["tree", &a.tree],
        "A public tree: a submodule whose history is staged here, under staging_prefix, and\n\
         published to upstream by the sync workflow.",
    );
    set(t, "path", a.path.as_str().into());
    set(t, "staging_prefix", a.staging_prefix.as_str().into());
    set(t, "upstream", a.upstream.as_str().into());
    if let Some(p) = &a.upstream_push {
        set(t, "upstream_push", p.as_str().into());
    }
    set(t, "trunk", a.trunk.as_str().into());
    // An empty answer removes the key a re-run found.
    for (key, value) in [
        ("release_lines", &a.release_lines),
        ("release_pointer", &a.release_pointer),
    ] {
        match value.as_deref() {
            Some("") => {
                t.remove(key);
            }
            Some(v) => set(t, key, v.into()),
            None => {}
        }
    }
    if let Some(globs) = &a.protected {
        let mut list = toml_edit::Array::new();
        for g in globs {
            list.push(g.as_str());
        }
        set(t, "protected", list.into());
    }

    if let Some(ap) = a.land_approval {
        let t = table(
            doc,
            &["land"],
            "What approves a pull request into a staging mainline for the land workflow:\n\
             review (an approving review) or dispatch (the maintainer who dispatches it, with\n\
             the admin or maintain role; a review requesting changes still blocks).",
        );
        set(t, "approval", ap.as_str().into());
    }
    if let Some(sc) = &a.sync_schedule {
        let t = table(
            doc,
            &["sync"],
            "When the sync workflow runs besides after every land: a cron expression (UTC),\n\
             or \"manual\" for only after a land or when dispatched by hand.",
        );
        set(t, "schedule", sc.as_str().into());
    }

    if let Some(k) = &a.keys {
        let t = table(
            doc,
            &["keys"],
            "Where the land and sync workflows find their deploy keys: the environment of this\n\
             repository each private key is a secret of, and the secret's name. `curtain admin`\n\
             makes keys under these names, or keeps keys that exist already.",
        );
        set(
            t,
            "staging_environment",
            k.staging_environment.as_str().into(),
        );
        set(t, "staging_secret", k.staging_secret.as_str().into());
        set(
            t,
            "publish_environment",
            k.publish_environment.as_str().into(),
        );
        set(t, "publish_secret", k.publish_secret.as_str().into());
    }

    let mut first = !doc.as_table().contains_key("contributors");
    let mut comment = || {
        let c = if first {
            "Who may appear in public history, and how. A human commits under `public`;\n\
             CURTAIN_IDENTITY picks one per clone. An agent is recognised by a built-in preset\n\
             or its own patterns, and its attribution is dropped, replaced, or kept."
        } else {
            ""
        };
        first = false;
        c
    };
    for (key, h) in &a.humans {
        let t = table(doc, &["contributors", key], comment());
        set(t, "kind", "human".into());
        set(t, "public", h.public.as_str().into());
        extend(t, "aliases", &h.aliases);
        extend(t, "signing_keys", &h.keys);
    }
    for (key, e) in &a.agents {
        let t = table(doc, &["contributors", key], comment());
        set(t, "kind", "agent".into());
        extend(t, "patterns", &e.patterns);
        if let Some(p) = e.policy {
            set(t, "attribution", p.as_str().into());
        } else if !t.contains_key("attribution") {
            set(t, "attribution", "drop".into());
        }
        if let Some(keys) = a.agent_keys.get(key) {
            extend(t, "signing_keys", keys);
        }
    }

    if fresh || a.unlisted.is_some() || a.replacement.is_some() {
        let t = table(
            doc,
            &["attribution"],
            "default: for an agent entry that sets no policy. unlisted_agents: the built-in\n\
             presets still catch agents nobody listed. replacement_trailer: the one line the\n\
             replace policy leaves, at an address the project owns.",
        );
        if fresh {
            set(t, "default", "drop".into());
        }
        if let Some(p) = a.unlisted {
            set(t, "unlisted_agents", p.as_str().into());
        }
        if let Some(n) = &a.replacement {
            set(t, "replacement_trailer", n.as_str().into());
        }
    }

    if fresh
        || !a.private_names.is_empty()
        || a.private_names_replace
        || !a.forbid_patterns.is_empty()
        || a.tracker_refs.is_some()
    {
        let t = table(
            doc,
            &["rules"],
            "What `curtain check` refuses in a public commit. Patterns use Rust regex syntax\n\
             (no lookaround). The private repository's own name is always a private name.",
        );
        if fresh {
            set(t, "committer_matches_author", true.into());
            set(t, "dates_match", true.into());
        }
        if let Some(tr) = &a.tracker_refs {
            set(t, "tracker_refs", tr.as_str().into());
        }
        if fresh {
            set(t, "private_names", strings(&a.private_names));
            set(t, "forbid_patterns", strings(&a.forbid_patterns));
            set(t, "forbid_paths", strings(&config::default_forbid_paths()));
            set(t, "warn_paths", strings(&[]));
        } else if a.private_names_replace {
            set(t, "private_names", strings(&a.private_names));
            extend(t, "forbid_patterns", &a.forbid_patterns);
        } else {
            extend(t, "private_names", &a.private_names);
            extend(t, "forbid_patterns", &a.forbid_patterns);
        }
    }

    if let Some(r) = a.require {
        let t = table(
            doc,
            &["signing"],
            "Which public commits must carry a listed person's signature:\n\
             none | releases | landed | all. `curtain verify <ref>` checks a release commit.",
        );
        set(t, "require", r.as_str().into());
    }
    if a.no_agent_files {
        let t = table(
            doc,
            &["agents"],
            "Which agents get a tool-specific instruction file beside AGENTS.md.",
        );
        set(t, "files", strings(&[]));
    }
    if a.agent_files_on
        && let Some(t) = doc.get_mut("agents").and_then(Item::as_table_mut)
    {
        t.remove("files");
        if t.is_empty() {
            doc.remove("agents");
        }
    }
}

fn diff(old: &str, new: &str, name: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{name}"), &format!("b/{name}"))
        .to_string()
}

fn write_file(root: &Path, rel: &str, content: &str, executable: bool) -> Result<bool> {
    let path = root.join(rel);
    if std::fs::read_to_string(&path).ok().as_deref() == Some(content) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, content).with_context(|| format!("could not write {rel}"))?;
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    let _ = executable;
    Ok(true)
}

/// Everything generated from the config, besides the config: (path, contents, executable).
pub fn generated_files(root: &Path, config: &Config) -> Result<Vec<(String, String, bool)>> {
    let mut files = vec![(
        generated::INSTALL_PATH.to_string(),
        generated::install_script(),
        true,
    )];
    for (path, text) in generated::workflows(config) {
        files.push((path, text, false));
    }
    for (path, text) in agents::planned(root, config)? {
        files.push((path, text, false));
    }
    Ok(files)
}

/// Mounts the public tree: a git repository at its path with both remotes, the staging trunk
/// checked out at the public trunk's head, and the submodule recorded (staged, not committed).
fn link_tree(repo: &Repo, name: &str, private_name: Option<String>) -> Result<bool> {
    let tree = &repo.config.tree[name];
    let dir = repo.tree_path(tree);
    let root = &repo.root;
    if !dir.join(".git").exists() {
        if setup::recorded_pointer(repo, tree).is_some() {
            setup::checkout(repo, tree)?;
            return Ok(true);
        }
        if dir.exists() && std::fs::read_dir(&dir)?.next().is_some() {
            bail!(
                "{}/ exists and is not a git repository. Converting a repository whose product \
                 code sits beside private files is not supported yet: move it aside, or choose \
                 another --path",
                tree.path
            );
        }
        std::fs::create_dir_all(&dir)?;
        git::git(root, ["init", "-q", &tree.path])?;
    }
    let key = format!("submodule.{}", tree.path);
    if git::try_git(root, ["config", "-f", ".gitmodules", &format!("{key}.url")]).is_none() {
        // The submodule's URL is the private repository itself: its staging branches hold
        // the tree's history before it is public.
        let private = private_name
            .or_else(|| {
                root.canonicalize()
                    .ok()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            })
            .unwrap_or_else(|| "private".into());
        git::git(
            root,
            [
                "config",
                "-f",
                ".gitmodules",
                &format!("{key}.path"),
                &tree.path,
            ],
        )?;
        git::git(
            root,
            [
                "config",
                "-f",
                ".gitmodules",
                &format!("{key}.url"),
                &format!("../{private}"),
            ],
        )?;
        git::git(root, ["add", ".gitmodules"])?;
    }
    setup::checkout(repo, tree)?;
    let prefix = tree.prefix();
    let unborn = git::rev(&dir, "HEAD").is_none();
    // A new trunk (a `dev` beside an existing `main`) starts at the release branch.
    let public_trunk = [Some(&tree.trunk), tree.release_pointer.as_ref()]
        .into_iter()
        .flatten()
        .map(|b| format!("upstream/{b}"))
        .find(|r| git::rev(&dir, r).is_some())
        .unwrap_or_else(|| format!("upstream/{}", tree.trunk));
    if unborn && git::rev(&dir, &public_trunk).is_some() {
        let staged = format!("origin/{prefix}{}", tree.trunk);
        let start = if git::rev(&dir, &staged).is_some() {
            staged
        } else {
            public_trunk
        };
        git::git(
            &dir,
            [
                "checkout",
                "--quiet",
                "--no-track",
                "-B",
                &format!("{prefix}{}", tree.trunk),
                &start,
            ],
        )?;
    }
    let has_commit = git::rev(&dir, "HEAD").is_some();
    if has_commit {
        git::git(root, ["add", "--", &tree.path])?;
        let _ = git::git(root, ["submodule", "absorbgitdirs", "--", &tree.path]);
    }
    Ok(has_commit)
}

pub fn run(args: InitArgs) -> Result<()> {
    let ui = Ui {
        interactive: !args.yes && std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
    };
    let cwd = std::env::current_dir()?;
    if args.dir.is_some() && args.from_public.is_none() {
        bail!("a directory argument goes with --from-public");
    }

    if ui.interactive {
        eprintln!(
            "curtain init links this internal repository to a public one.\n\n\
             The public repository is mounted here as a submodule (the public tree). Its history\n\
             is staged on branches of this repository, checked, reviewed in pull requests here,\n\
             and published unchanged. Your agents, their notes and their attribution stay here.\n\n\
             The wizard asks about the public tree, the people who may appear in its history,\n\
             the agents and what happens to their attribution, and the rules. It then shows\n\
             curtain.toml as a diff and the files it will write. Nothing is written before you\n\
             agree, and nothing is ever committed or pushed. Press Enter to take a proposed\n\
             answer in [brackets]."
        );
    }

    // 1. Direction.
    ui.step(1, "Direction");
    let here = git::try_git(&cwd, ["rev-parse", "--show-toplevel"]).map(PathBuf::from);
    let linked = config::find_root(&cwd).ok();
    let mut from_public = args.from_public.clone();
    // The public repository this clone tracks, when this is not a private repository.
    let here_url = match (&here, &linked) {
        (Some(top), None) => git::try_git(top, ["remote", "get-url", "origin"]),
        _ => None,
    };
    if from_public.is_none() && args.public.is_none() && args.private_url.is_some() {
        // --private-url alone, inside a clone of the public repository.
        from_public = Some(here_url.clone().ok_or_else(|| {
            anyhow!(
                "--private-url alone works inside a clone of the public repository with an \
                 `origin` remote; elsewhere pass --from-public <url> as well"
            )
        })?);
    }
    if from_public.is_none() && args.public.is_none() && linked.is_none() {
        if !ui.interactive {
            bail!(
                "pass --public <url> inside the private repository, or --from-public <url> [dir] \
                 to create a private repository around a public one"
            );
        }
        if !ui.confirm(
            "Is this the private repository? (no creates a new private one around a public one)",
            here.is_some(),
        )? {
            let proposed = here_url.clone().unwrap_or_default();
            from_public = Some(ui.parsed("Public repository URL", &proposed, |s| {
                if s.is_empty() {
                    bail!("a URL is required")
                } else {
                    Ok(s.to_string())
                }
            })?);
        }
    }
    let (root, created) = match &from_public {
        Some(url) => {
            let dir = match &args.dir {
                Some(d) => d.clone(),
                None => {
                    let name = args
                        .private_url
                        .as_deref()
                        .and_then(check::repo_name)
                        .unwrap_or_else(|| {
                            format!(
                                "{}-internal",
                                check::repo_name(url).unwrap_or_else(|| "project".into())
                            )
                        });
                    // Never inside the public clone: beside it.
                    let proposed = match here.as_deref().and_then(Path::parent) {
                        Some(parent) => parent.join(&name),
                        None => PathBuf::from(&name),
                    };
                    PathBuf::from(ui.line(
                        "Directory for the new private repository",
                        &proposed.to_string_lossy(),
                    )?)
                }
            };
            if let Some(top) = &here
                && let Ok(top) = top.canonicalize()
                && cwd.join(&dir).starts_with(&top)
                && !dir.join(".git").exists()
            {
                bail!(
                    "{} is inside the clone at {}: the private repository goes beside the \
                     public one, not in it",
                    dir.display(),
                    top.display()
                );
            }
            let created = !dir.join(".git").exists();
            if created {
                std::fs::create_dir_all(&dir)?;
                git::git(
                    &cwd,
                    [
                        std::ffi::OsStr::new("init"),
                        "-q".as_ref(),
                        "-b".as_ref(),
                        "main".as_ref(),
                        dir.as_os_str(),
                    ],
                )?;
            }
            (dir.canonicalize()?, created)
        }
        None => match linked.or(here) {
            Some(root) => (root, false),
            None => bail!("{} is not inside a git repository", cwd.display()),
        },
    };
    let old_text = std::fs::read_to_string(root.join(config::FILE)).ok();
    let existing = old_text.as_deref().map(Config::parse).transpose()?;
    let url = match from_public.or(args.public.clone()) {
        Some(u) => u,
        None => match &existing {
            Some(c) => {
                let (_, t) = c.tree(args.tree.as_deref())?;
                ui.parsed("Public repository URL", &t.upstream, |s| {
                    if s.is_empty() {
                        bail!("a URL is required")
                    } else {
                        Ok(s.to_string())
                    }
                })?
            }
            None => ui.parsed("Public repository URL", "", |s| {
                if s.is_empty() {
                    bail!("a URL is required")
                } else {
                    Ok(s.to_string())
                }
            })?,
        },
    };

    // A new URL (a re-run's answer included) is checked for SSH and HTTPS.
    let had_url = existing
        .as_ref()
        .and_then(|c| c.tree(args.tree.as_deref()).ok())
        .map(|(_, t)| t.upstream.clone());
    let url = if had_url.as_deref() != Some(url.as_str()) {
        choose_transport(&ui, &root, url)?
    } else {
        url
    };
    let answers = gather(&args, &ui, &root, existing.as_ref(), url)?;
    let fresh = existing.is_none();
    let mut doc: DocumentMut = old_text
        .clone()
        .unwrap_or_else(|| config::with_header(HEADER))
        .parse()
        .map_err(|e| anyhow!("{}: {e}", config::FILE))?;
    apply(&mut doc, &answers, fresh);
    let new_text = config::with_header(&doc.to_string());
    let new_config =
        Config::parse(&new_text).context("the answers do not make a valid curtain.toml")?;

    // 7. Review.
    ui.step(7, "Review");
    let mut files: Vec<(String, String, bool)> = answers
        .key_files
        .iter()
        .map(|(fpr, armored)| (KeySpec::key_file(fpr), armored.clone(), false))
        .collect();
    files.extend(generated_files(&root, &new_config)?);
    let changed: Vec<&(String, String, bool)> = files
        .iter()
        .filter(|(p, c, _)| {
            std::fs::read_to_string(root.join(p)).ok().as_deref() != Some(c.as_str())
        })
        .collect();
    let config_changed = old_text.as_deref() != Some(new_text.as_str());
    if config_changed {
        print!(
            "{}",
            diff(old_text.as_deref().unwrap_or(""), &new_text, config::FILE)
        );
    } else {
        println!("{}: no change", config::FILE);
    }
    let tree = &new_config.tree[&answers.tree];
    let mounted = root.join(&tree.path).join(".git").exists();
    println!("\nIn {}:", root.display());
    if config_changed {
        println!("  write   {}", config::FILE);
    }
    for (path, _, _) in &changed {
        println!("  write   {path}");
    }
    if !mounted {
        println!(
            "  mount   {}/ as a submodule tracking {}",
            tree.path, tree.upstream
        );
    }
    println!("  setup   remotes, identity and hooks in {}/", tree.path);
    println!("Nothing is committed and nothing is pushed.");
    if args.dry_run {
        if created {
            let _ = std::fs::remove_dir_all(&root);
        }
        return Ok(());
    }
    if ui.interactive && !ui.confirm("\nWrite this?", true)? {
        if created {
            let _ = std::fs::remove_dir_all(&root);
        }
        bail!("nothing written");
    }

    if config_changed {
        std::fs::write(root.join(config::FILE), &new_text)?;
    }
    for (path, content, executable) in &files {
        write_file(&root, path, content, *executable)?;
    }
    let repo = Repo {
        root: root.clone(),
        config: new_config,
    };
    if let Some(private) = &args.private_url
        && git::try_git(&root, ["remote", "get-url", "origin"]).is_none()
    {
        git::git(&root, ["remote", "add", "origin", private])?;
    }
    let private_name = args
        .private_url
        .as_deref()
        .or(git::try_git(&root, ["remote", "get-url", "origin"]).as_deref())
        .and_then(check::repo_name);
    let has_commit = link_tree(&repo, &answers.tree, private_name)?;

    // The person running the wizard is known: use their identity for this clone.
    let me = git::try_git(&root, ["config", "user.email"]).unwrap_or_default();
    let identity = std::env::var("CURTAIN_IDENTITY")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let mine: Vec<_> = repo
                .config
                .humans()
                .filter(|(_, c)| {
                    c.public
                        .as_deref()
                        .and_then(split_identity)
                        .is_some_and(|(_, e)| e == me)
                })
                .collect();
            match (mine.as_slice(), repo.config.humans().count()) {
                ([(name, _)], _) => Some(name.to_string()),
                (_, 1) => repo.config.humans().next().map(|(n, _)| n.clone()),
                _ => None,
            }
        });
    let setup_note = match setup::run(&repo, identity.as_deref()) {
        Ok(()) => None,
        Err(e) => Some(format!("{e:#}")),
    };

    let tree = &repo.config.tree[&answers.tree];
    let (p, prefix, trunk) = (&tree.path, tree.prefix(), &tree.trunk);
    // An empty public repository: a pull request needs a base branch, so the staging trunk
    // starts with an empty first commit under the identity setup just configured.
    let mut started_empty = false;
    if !has_commit && setup_note.is_none() {
        let dir = repo.tree_path(tree);
        git::git(
            &dir,
            [
                "checkout",
                "--quiet",
                "--orphan",
                &format!("{prefix}{trunk}"),
            ],
        )?;
        git::git(
            &dir,
            ["commit", "--quiet", "--allow-empty", "-m", "Initial commit"],
        )?;
        git::git(&root, ["add", "--", p])?;
        let _ = git::git(&root, ["submodule", "absorbgitdirs", "--", p]);
        started_empty = true;
    }
    // Offer to do the next steps here, each on its own yes, in the order they depend on.
    let has_origin = git::try_git(&root, ["remote", "get-url", "origin"]).is_some();
    let staging = format!("{prefix}{trunk}");
    let mut committed = false;
    let mut trunk_pushed = false;
    let mut applied = false;
    if ui.interactive && setup_note.is_none() && has_origin {
        let mut paths: Vec<String> = vec![config::FILE.into(), p.clone()];
        paths.extend(files.iter().map(|(path, _, _)| path.clone()));
        if root.join(".gitmodules").exists() {
            paths.push(".gitmodules".into());
        }
        let branch = git::try_git(&root, ["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap_or_else(|| "HEAD".into());
        if ui.confirm(
            &format!("\nCommit these files here and push {branch} of the private repository?"),
            true,
        )? {
            let mut add = vec!["add".to_string(), "--".into()];
            add.extend(paths);
            git::git(&root, add.iter().map(String::as_str))?;
            let staged = git::try_git(&root, ["diff", "--cached", "--name-only"])
                .is_some_and(|o| !o.is_empty());
            if staged {
                git::git(
                    &root,
                    [
                        "commit",
                        "--quiet",
                        "-m",
                        "Link the public tree with curtain",
                    ],
                )?;
            }
            match git::git(&root, ["push", "--quiet", "origin", "HEAD"]) {
                Ok(_) => {
                    println!("committed and pushed {branch}");
                    committed = true;
                }
                Err(e) => eprintln!("{e:#}"),
            }
        }
        let dir = repo.tree_path(tree);
        let on_origin = git::try_git(
            &dir,
            [
                "ls-remote",
                "--heads",
                "origin",
                &format!("refs/heads/{staging}"),
            ],
        )
        .is_some_and(|o| !o.is_empty());
        if on_origin {
            trunk_pushed = true;
        } else if (has_commit || started_empty)
            && git::rev(&dir, &format!("refs/heads/{staging}")).is_some()
            && ui.confirm(
                &format!(
                    "Create the staging trunk: push {staging} from {p}/ to the private repository?"
                ),
                true,
            )?
        {
            match git::git(&dir, ["push", "--quiet", "origin", &staging]) {
                Ok(_) => {
                    println!("pushed {staging}");
                    trunk_pushed = true;
                }
                Err(e) => eprintln!("{e:#}"),
            }
        }
        if committed && trunk_pushed {
            let options = [
                "Review the plan, changing nothing".to_string(),
                "Apply it now: it shows the plan first and asks before changing anything"
                    .to_string(),
                "Skip it for now".to_string(),
            ];
            let apply = |dry_run: bool, yes: bool| {
                crate::admin::run(
                    &repo,
                    crate::admin::Options {
                        yes,
                        dry_run,
                        publish: false,
                    },
                )
                .map_err(|e| eprintln!("curtain admin: {e:#}"))
                .is_ok()
            };
            match ui.choose(
                "\nThe repository settings (`curtain admin`, admin rights on both repositories):",
                &options,
                0,
            )? {
                0 => {
                    if apply(true, false) && ui.confirm("Apply this plan now?", false)? {
                        applied = apply(false, true);
                    }
                }
                1 => applied = apply(false, false),
                _ => {}
            }
        }
    }

    println!("\nWhat is left, by hand:");
    let mut n = 0;
    let mut step = |text: String| {
        n += 1;
        println!("  {n}. {text}");
    };
    if let Some(note) = setup_note {
        step(format!("Finish the setup of this clone: {note}"));
    }
    if git::try_git(&root, ["remote", "get-url", "origin"]).is_none() {
        step(
            "Create the private repository on GitHub, add it as `origin`, and run `curtain setup`."
                .into(),
        );
    }
    if !committed {
        step("Review the changes, commit them and push the private repository.".into());
    }
    if !trunk_pushed && started_empty {
        step(format!(
            "The public repository is empty, so {p}/ starts with an empty first commit on \
             {prefix}{trunk}. Create the staging trunk from it: git -C {p} push origin {prefix}{trunk}"
        ));
    } else if !trunk_pushed && has_commit {
        step(format!(
            "Create the staging trunk: git -C {p} push origin {prefix}{trunk}"
        ));
    } else if !trunk_pushed {
        step(format!(
            "The public repository is empty: once this clone is set up, make an empty first \
             commit on {prefix}{trunk} in {p}/, push it, and `git add {p}` here."
        ));
    }
    let release = tree
        .release_pointer
        .as_ref()
        .map(|r| {
            format!(
                " On {}: the first sync creates {trunk}; protect {r} so only a release moves \
                 it, and make {trunk} the default branch, so pull requests target it.",
                tree.upstream
            )
        })
        .unwrap_or_default();
    if applied {
        step("Run `curtain admin` again after the first sync.".into());
    } else {
        step(format!(
            "With admin rights on both repositories, run `curtain admin`: it shows its plan, then \
         adds a branch ruleset targeting the staging mainlines ({}) that restricts updates, \
         blocks force pushes and deletions, requires the `curtain-gate` status and lets only \
         deploy keys bypass it (which also keeps the merge button disabled). Leave the rest of \
         {prefix}* out of it: those are topic branches.{release} It also creates the \
         `{}` and `{}` environments, limited to the default branch, and the two deploy keys \
         stored in them, or keeps keys that exist already. Run it again after the first sync.",
            tree.ruleset_targets().join(", "),
            repo.config.keys.staging_environment,
            repo.config.keys.publish_environment
        ));
    }
    step("Turn publishing on: curtain admin --publish".into());
    if repo.config.curtain.sha256.is_empty() {
        step("Record the release checksums CI installs from: curtain pin".into());
    }
    println!(
        "`curtain doctor` checks the repository settings. Each other clone runs `CURTAIN_IDENTITY=<name> curtain setup`."
    );
    Ok(())
}

/// `curtain agents`: regenerates the agent files, and the other generated files with them.
pub fn regenerate(repo: &Repo) -> Result<()> {
    let mut written = vec![];
    for (path, content, executable) in generated_files(&repo.root, &repo.config)? {
        if write_file(&repo.root, &path, &content, executable)? {
            written.push(path);
        }
    }
    if written.is_empty() {
        println!("curtain agents: everything is up to date");
    }
    for path in written {
        println!("wrote {path}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_rerun_changes_only_what_the_answer_changes() {
        use super::{changed, effective};
        let s = |x: &str| Some(x.to_string());
        // A fresh link takes the answer.
        assert_eq!(changed(false, None, s("main")), s("main"));
        assert_eq!(changed(false, None, None), None);
        // A re-run leaves an unchanged value alone, sets a new one, and removes one.
        assert_eq!(changed(true, Some("main"), s("main")), None);
        assert_eq!(changed(true, Some("main"), s("stable")), s("stable"));
        assert_eq!(changed(true, Some("main"), None), s(""));
        assert_eq!(changed(true, None, None), None);
        assert_eq!(effective(Some("main"), &None), s("main"));
        assert_eq!(effective(Some("main"), &s("")), None);
        assert_eq!(effective(None, &s("stable")), s("stable"));
    }

    #[test]
    fn github_urls_have_an_https_and_an_ssh_form() {
        for url in [
            "https://github.com/acme/widget",
            "https://github.com/acme/widget.git",
            "git@github.com:acme/widget.git",
        ] {
            assert_eq!(
                super::github_forms(url),
                Some((
                    "https://github.com/acme/widget".to_string(),
                    "git@github.com:acme/widget.git".to_string()
                ))
            );
        }
        assert_eq!(super::github_forms("/srv/git/widget.git"), None);
    }

    use super::*;

    fn answers() -> Answers {
        let mut a = Answers {
            tree: "public".into(),
            path: "public".into(),
            upstream: "https://github.com/acme/widget".into(),
            trunk: "main".into(),
            staging_prefix: "internal/".into(),
            unlisted: Some(Policy::Drop),
            require: Some(Require::None),
            tracker_refs: Some("forbid".into()),
            ..Default::default()
        };
        a.humans.insert(
            "ada".into(),
            Human {
                public: "Ada <ada@acme.example>".into(),
                ..Default::default()
            },
        );
        a.agents.insert(
            "claude".into(),
            AgentEntry {
                policy: Some(Policy::Drop),
                patterns: vec![],
            },
        );
        a
    }

    #[test]
    fn a_fresh_file_is_valid_and_ordered() {
        let mut doc: DocumentMut = HEADER.parse().unwrap();
        apply(&mut doc, &answers(), true);
        let text = doc.to_string();
        let c = Config::parse(&text).unwrap();
        assert_eq!(c.tree["public"].upstream, "https://github.com/acme/widget");
        assert_eq!(c.curtain.version.as_deref(), Some(config::VERSION));
        let order: Vec<usize> = [
            "[curtain]",
            "[tree.public]",
            "[contributors.ada]",
            "[contributors.claude]",
            "[attribution]",
            "[rules]",
            "[signing]",
        ]
        .iter()
        .map(|h| {
            text.find(h)
                .unwrap_or_else(|| panic!("{h} missing in\n{text}"))
        })
        .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{text}");
    }

    #[test]
    fn an_update_changes_only_what_was_answered() {
        let mut doc: DocumentMut = HEADER.parse().unwrap();
        apply(&mut doc, &answers(), true);
        let edited = doc
            .to_string()
            .replace("trunk = \"main\"", "trunk = \"main\" # the only branch")
            .replace(
                "[signing]",
                "[signing]\nfuture_key = 1 # unknown to this version",
            );
        let mut doc: DocumentMut = edited.parse().unwrap();
        let mut a = answers();
        a.unlisted = None;
        a.require = None;
        a.tracker_refs = None;
        apply(&mut doc, &a, false);
        assert_eq!(doc.to_string(), edited, "the same answers change nothing");

        a.trunk = "dev".into();
        a.agents.insert(
            "cursor".into(),
            AgentEntry {
                policy: Some(Policy::Keep),
                patterns: vec![],
            },
        );
        a.private_names = vec!["widget-internal".into()];
        apply(&mut doc, &a, false);
        let text = doc.to_string();
        assert!(text.contains("trunk = \"dev\" # the only branch"), "{text}");
        assert!(text.contains("future_key = 1 # unknown to this version"));
        assert!(text.contains("[contributors.cursor]"));
        assert!(text.contains("private_names = [\"widget-internal\"]"));
        Config::parse(&text).unwrap();
    }
}
