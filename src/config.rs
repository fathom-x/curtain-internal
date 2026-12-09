//! `curtain.toml`: the one source of settings, kept in the private repository.
use crate::git;
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const FILE: &str = "curtain.toml";

/// The comment at the top of curtain.toml. Commands rewrite it, so an older header is replaced.
pub const HEADER_COMMENT: &str = "\
# Curtain: what is private, what is public, and who may appear in public history.
# Generated and maintained by curtain: do not edit it by hand. Change it with a command, which
# checks the result and regenerates what comes from it (the agent files, the workflows):
#   curtain init                  the setup wizard: trees, contributors, rules, signing
#   curtain update [--from REPO]  the curtain release this project runs, and where it comes from
#   curtain config set KEY VALUE  any one setting, e.g. `curtain config set rules.dates_match false`
# This file lives in the private repository and is never published.
";

/// `text` with curtain's header comment on top, in place of any earlier curtain header.
pub fn with_header(text: &str) -> String {
    let body = if text.starts_with("# Curtain:") {
        let mut rest = text;
        while rest.starts_with('#') {
            rest = rest.split_once('\n').map_or("", |(_, r)| r);
        }
        rest
    } else {
        text
    };
    format!("{HEADER_COMMENT}{body}")
}
pub const KEYS_DIR: &str = ".curtain/keys";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SOURCE_REPO: &str = "https://github.com/fathom-x/curtain";
pub const GITHUB_COMMITTER: &str = "GitHub <noreply@github.com>";
/// A topic branch name no mainline pattern should match.
pub const TOPIC_PROBE: &str = "fix-a-typo";

/// The staging prefix when `staging_prefix` is absent. The staging branches are this
/// repository's own and private, so they say so; the public tree's folder keeps its name.
pub const DEFAULT_STAGING_PREFIX: &str = "internal/";

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub curtain: Tool,
    #[serde(default)]
    pub tree: BTreeMap<String, Tree>,
    #[serde(default)]
    pub contributors: BTreeMap<String, Contributor>,
    #[serde(default)]
    pub attribution: Attribution,
    #[serde(default)]
    pub rules: Rules,
    #[serde(default)]
    pub signing: Signing,
    #[serde(default, rename = "agents")]
    pub agents_table: AgentFiles,
    #[serde(default)]
    pub land: Land,
    #[serde(default)]
    pub sync: SyncSettings,
    #[serde(default)]
    pub keys: Keys,
}

/// What lets the land workflow move a staging mainline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Approval {
    /// The pull request needs an approving review (GitHub's review decision APPROVED).
    #[default]
    Review,
    /// The maintainer who dispatches the land workflow is the approval: the dispatching
    /// account needs the admin or maintain role. A review requesting changes still blocks.
    Dispatch,
}

impl Approval {
    pub fn as_str(self) -> &'static str {
        match self {
            Approval::Review => "review",
            Approval::Dispatch => "dispatch",
        }
    }
}

impl std::str::FromStr for Approval {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "review" => Ok(Approval::Review),
            "dispatch" => Ok(Approval::Dispatch),
            other => bail!("approval is review or dispatch, not {other:?}"),
        }
    }
}

/// `[land]`: how a pull request into a staging mainline is approved.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Land {
    #[serde(default)]
    pub approval: Approval,
}

/// The sync workflow's schedule when `[sync] schedule` is unset: every ten minutes.
pub const DEFAULT_SYNC_SCHEDULE: &str = "7-59/10 * * * *";
/// The `[sync] schedule` value for no schedule: sync runs after a land, or by hand.
pub const MANUAL_SYNC: &str = "manual";

/// `[keys]`: where the land and sync workflows find their deploy keys: the environment of
/// this repository each private key is a secret of, and the secret's name. The defaults are
/// what `curtain admin` makes; a repository that has its keys already names them here.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Keys {
    #[serde(default = "default_staging_environment")]
    pub staging_environment: String,
    #[serde(default = "default_staging_secret")]
    pub staging_secret: String,
    #[serde(default = "default_publish_environment")]
    pub publish_environment: String,
    #[serde(default = "default_publish_secret")]
    pub publish_secret: String,
}

pub const DEFAULT_STAGING_ENVIRONMENT: &str = "curtain-staging";
pub const DEFAULT_STAGING_SECRET: &str = "CURTAIN_STAGING_KEY";
pub const DEFAULT_PUBLISH_ENVIRONMENT: &str = "curtain-publish";
pub const DEFAULT_PUBLISH_SECRET: &str = "CURTAIN_PUBLISH_KEY";

fn default_staging_environment() -> String {
    DEFAULT_STAGING_ENVIRONMENT.into()
}
fn default_staging_secret() -> String {
    DEFAULT_STAGING_SECRET.into()
}
fn default_publish_environment() -> String {
    DEFAULT_PUBLISH_ENVIRONMENT.into()
}
fn default_publish_secret() -> String {
    DEFAULT_PUBLISH_SECRET.into()
}

impl Default for Keys {
    fn default() -> Keys {
        Keys {
            staging_environment: default_staging_environment(),
            staging_secret: default_staging_secret(),
            publish_environment: default_publish_environment(),
            publish_secret: default_publish_secret(),
        }
    }
}

/// An environment name curtain can write into a workflow: letters, digits, `-`, `_` and `.`.
pub fn check_environment(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("{name:?} is not an environment name (letters, digits, -, _ and .)");
    }
    Ok(())
}

/// A GitHub Actions secret name: letters, digits and `_`, not starting with a digit or GITHUB_.
pub fn check_secret(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with(|c: char| c.is_ascii_digit())
        || name.to_ascii_uppercase().starts_with("GITHUB_")
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        bail!(
            "{name:?} is not a secret name (letters, digits and _, not starting with a digit or GITHUB_)"
        );
    }
    Ok(())
}

impl Keys {
    pub fn validate(&self) -> Result<()> {
        check_environment(&self.staging_environment)?;
        check_environment(&self.publish_environment)?;
        check_secret(&self.staging_secret)?;
        check_secret(&self.publish_secret)?;
        if self.staging_environment == self.publish_environment
            && self.staging_secret == self.publish_secret
        {
            bail!("the staging and publish keys must be two different secrets");
        }
        Ok(())
    }
}

/// `[sync]`: when the sync workflow runs besides after a land and by hand.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SyncSettings {
    pub schedule: Option<String>,
}

impl SyncSettings {
    /// The cron expression the sync workflow runs on, or None for manual only.
    pub fn cron(&self) -> Option<&str> {
        match self.schedule.as_deref().map(str::trim) {
            None => Some(DEFAULT_SYNC_SCHEDULE),
            Some(MANUAL_SYNC) => None,
            Some(c) => Some(c),
        }
    }
}

/// A five-field cron expression, as GitHub's `schedule` trigger takes it, or `manual`.
pub fn check_schedule(s: &str) -> Result<()> {
    let s = s.trim();
    if s == MANUAL_SYNC {
        return Ok(());
    }
    let fields: Vec<&str> = s.split_whitespace().collect();
    let ok = fields.len() == 5
        && fields.iter().all(|f| {
            f.chars()
                .all(|c| c.is_ascii_alphanumeric() || "*/,-".contains(c))
        });
    if !ok {
        bail!(
            "a sync schedule is a five-field cron expression, such as \"7-59/10 * * * *\", or {MANUAL_SYNC:?}, not {s:?}"
        );
    }
    Ok(())
}

/// `[agents] files`: which agents get a tool-specific instruction file beside AGENTS.md.
/// Absent means every listed agent curtain has a file format for.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentFiles {
    pub files: Option<Vec<String>>,
}

/// The Curtain release this project runs, so every clone, CI job and agent session agree.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Tool {
    pub version: Option<String>,
    /// The GitHub repository (`owner/name`) whose releases carry the binaries. Absent means
    /// curtain's own repository; a public mirror of it needs no login to download from.
    pub releases: Option<String>,
    /// SHA-256 of the release binary, by target triple.
    #[serde(default)]
    pub sha256: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Tree {
    pub path: String,
    pub staging_prefix: Option<String>,
    pub upstream: String,
    pub upstream_push: Option<String>,
    #[serde(default = "default_trunk")]
    pub trunk: String,
    pub release_lines: Option<String>,
    pub release_pointer: Option<String>,
    /// The staging mainlines a branch ruleset protects, as globs under the staging prefix.
    /// Every other branch under the prefix is a topic branch, which contributors push and
    /// may rewrite. Empty means the trunk alone.
    #[serde(default)]
    pub protected: Vec<String>,
}

fn default_trunk() -> String {
    "main".into()
}

impl Tree {
    pub fn prefix(&self) -> String {
        self.staging_prefix
            .clone()
            .unwrap_or_else(|| DEFAULT_STAGING_PREFIX.to_string())
    }

    fn release_re(&self) -> Option<Regex> {
        self.release_lines
            .as_ref()
            .and_then(|r| Regex::new(&format!("^(?:{r})$")).ok())
    }

    pub fn is_release_line(&self, branch: &str) -> bool {
        self.release_re().is_some_and(|r| r.is_match(branch))
    }

    /// The branches that only ever fast-forward: the trunk and the release lines.
    pub fn is_mainline(&self, branch: &str) -> bool {
        branch == self.trunk || self.is_release_line(branch)
    }

    /// A public branch whose commits are published already.
    pub fn is_published_branch(&self, branch: &str) -> bool {
        self.is_mainline(branch) || self.release_pointer.as_deref() == Some(branch)
    }

    /// The globs, under the staging prefix, that the branch ruleset should target.
    pub fn protected_globs(&self) -> Vec<String> {
        if self.protected.is_empty() {
            vec![self.trunk.clone()]
        } else {
            self.protected.clone()
        }
    }

    /// The ruleset's target patterns, as GitHub writes them (`refs/heads/...`).
    pub fn ruleset_targets(&self) -> Vec<String> {
        let prefix = self.prefix();
        self.protected_globs()
            .iter()
            .map(|g| format!("refs/heads/{prefix}{g}"))
            .collect()
    }

    pub fn push_url(&self) -> String {
        std::env::var("CURTAIN_UPSTREAM_PUSH_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| self.upstream_push.clone())
            .unwrap_or_else(|| self.upstream.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Human,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    #[default]
    Drop,
    /// Also read as "neutral", its earlier name.
    #[serde(alias = "neutral")]
    Replace,
    Keep,
}

impl Policy {
    pub fn as_str(self) -> &'static str {
        match self {
            Policy::Drop => "drop",
            Policy::Replace => "replace",
            Policy::Keep => "keep",
        }
    }
}

impl std::str::FromStr for Policy {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "drop" => Ok(Policy::Drop),
            "replace" | "neutral" => Ok(Policy::Replace),
            "keep" => Ok(Policy::Keep),
            _ => bail!("attribution policy must be drop, replace or keep, not {s:?}"),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Contributor {
    pub kind: Kind,
    /// "Name <email>": the identity this contributor's public commits carry.
    pub public: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub patterns: Vec<String>,
    pub attribution: Option<Policy>,
    #[serde(default)]
    pub signing_keys: Vec<String>,
    #[serde(default)]
    pub public_committer: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Attribution {
    #[serde(default)]
    pub default: Policy,
    #[serde(default)]
    pub unlisted_agents: Policy,
    #[serde(alias = "neutral_trailer")]
    pub replacement_trailer: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TrackerRefs {
    #[default]
    Forbid,
    Allow,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Rules {
    #[serde(default = "yes")]
    pub committer_matches_author: bool,
    #[serde(default = "yes")]
    pub dates_match: bool,
    #[serde(default)]
    pub tracker_refs: TrackerRefs,
    #[serde(default)]
    pub private_names: Vec<String>,
    /// Whether the private repository's own name is a private name. Turn it off when the
    /// repository behind the curtain is itself public and may be named in the public tree.
    #[serde(default = "yes")]
    pub hide_private_repo: bool,
    #[serde(default)]
    pub forbid_patterns: Vec<String>,
    #[serde(default = "default_forbid_paths")]
    pub forbid_paths: Vec<String>,
    #[serde(default)]
    pub warn_paths: Vec<String>,
    /// Files whose added lines are not searched (generated files, or where `#123` is a colour).
    #[serde(default)]
    pub content_skip_paths: Vec<String>,
}

fn yes() -> bool {
    true
}

pub fn default_forbid_paths() -> Vec<String> {
    [
        "AGENTS.md",
        "CLAUDE.md",
        "GEMINI.md",
        ".claude/**",
        ".cursor/**",
        ".github/copilot-instructions.md",
        "curtain.toml",
        ".curtain/**",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            committer_matches_author: true,
            dates_match: true,
            tracker_refs: TrackerRefs::Forbid,
            private_names: vec![],
            hide_private_repo: true,
            forbid_patterns: vec![],
            forbid_paths: default_forbid_paths(),
            warn_paths: vec![],
            content_skip_paths: vec![],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Require {
    #[default]
    None,
    Releases,
    Landed,
    All,
}

impl Require {
    pub fn as_str(self) -> &'static str {
        match self {
            Require::None => "none",
            Require::Releases => "releases",
            Require::Landed => "landed",
            Require::All => "all",
        }
    }
}

impl std::str::FromStr for Require {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "none" => Ok(Require::None),
            "releases" => Ok(Require::Releases),
            "landed" => Ok(Require::Landed),
            "all" => Ok(Require::All),
            _ => bail!("signing requirement must be none, releases, landed or all, not {s:?}"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Signing {
    #[serde(default)]
    pub require: Require,
}

/// Splits "Name <email>" into its two halves.
pub fn split_identity(s: &str) -> Option<(&str, &str)> {
    let s = s.trim();
    let open = s.rfind('<')?;
    let email = s[open + 1..].strip_suffix('>')?;
    let name = s[..open].trim();
    if name.is_empty() || email.is_empty() || !email.contains('@') || email.contains(' ') {
        return None;
    }
    Some((name, email))
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Config {
    pub fn parse(text: &str) -> Result<Config> {
        let config: Config = toml::from_str(text).map_err(|e| anyhow!("{FILE}: {e}"))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(s) = &self.sync.schedule {
            check_schedule(s).map_err(|e| anyhow!("{FILE}: [sync] schedule: {e}"))?;
        }
        self.keys
            .validate()
            .map_err(|e| anyhow!("{FILE}: [keys]: {e:#}"))?;
        if self.version != 1 {
            bail!(
                "{FILE}: version = {} is not supported by this curtain (it reads version 1)",
                self.version
            );
        }
        for (name, tree) in &self.tree {
            if !valid_name(name) {
                bail!("{FILE}: tree name {name:?} may only use letters, digits, - and _");
            }
            if tree.path.is_empty() || tree.path.starts_with('/') || tree.path.contains("..") {
                bail!("{FILE}: [tree.{name}] path must be a relative path inside the repository");
            }
            if !tree.prefix().ends_with('/') {
                bail!("{FILE}: [tree.{name}] staging_prefix must end with a slash");
            }
            if let Some(r) = &tree.release_lines {
                Regex::new(&format!("^(?:{r})$"))
                    .with_context(|| format!("{FILE}: [tree.{name}] release_lines"))?;
            }
            if !tree.protected.is_empty() {
                let mut trunk_covered = false;
                for g in &tree.protected {
                    let m = globset::Glob::new(g)
                        .with_context(|| format!("{FILE}: [tree.{name}] protected {g:?}"))?
                        .compile_matcher();
                    trunk_covered |= m.is_match(&tree.trunk);
                    if m.is_match(TOPIC_PROBE) {
                        bail!(
                            "{FILE}: [tree.{name}] protected {g:?} covers topic branches too: \
                             nobody could push a topic branch. Name the mainlines only, such as \
                             \"{}\" and \"[0-9]*.x\"",
                            tree.trunk
                        );
                    }
                }
                if !trunk_covered {
                    bail!(
                        "{FILE}: [tree.{name}] protected must cover the trunk, {:?}",
                        tree.trunk
                    );
                }
            }
        }
        let known = crate::presets::names();
        let mut any_replace = self.attribution.unlisted_agents == Policy::Replace;
        for (name, c) in &self.contributors {
            let at = format!("{FILE}: [contributors.{name}]");
            if !valid_name(name) {
                bail!("{at} the name may only use letters, digits, - and _");
            }
            for k in &c.signing_keys {
                crate::signing::KeySpec::parse(k).with_context(|| at.clone())?;
            }
            match c.kind {
                Kind::Human => {
                    let public = c
                        .public
                        .as_deref()
                        .ok_or_else(|| anyhow!("{at} a human needs public = \"Name <email>\""))?;
                    if split_identity(public).is_none() {
                        bail!("{at} public must look like \"Name <email>\", not {public:?}");
                    }
                    if c.attribution.is_some() || !c.patterns.is_empty() || c.public_committer {
                        bail!("{at} attribution, patterns and public_committer belong to agents");
                    }
                }
                Kind::Agent => {
                    if !known.contains(&name.as_str()) && c.patterns.is_empty() {
                        bail!(
                            "{at} is not an agent curtain knows ({}), so it needs patterns",
                            known.join(", ")
                        );
                    }
                    for p in &c.patterns {
                        Regex::new(p).with_context(|| format!("{at} pattern {p:?}"))?;
                    }
                    let policy = c.attribution.unwrap_or(self.attribution.default);
                    any_replace |= policy == Policy::Replace;
                    if c.public_committer {
                        if policy != Policy::Keep {
                            bail!("{at} public_committer needs attribution = \"keep\"");
                        }
                        if c.signing_keys.is_empty() {
                            bail!("{at} public_committer needs a signing key");
                        }
                        if c.public.as_deref().and_then(split_identity).is_none() {
                            bail!("{at} public_committer needs public = \"Name <email>\"");
                        }
                    }
                }
            }
        }
        if any_replace {
            let t = self
                .attribution
                .replacement_trailer
                .as_deref()
                .unwrap_or("");
            if !t.to_ascii_lowercase().starts_with("co-authored-by: ")
                || split_identity(&t["co-authored-by: ".len().min(t.len())..]).is_none()
            {
                bail!(
                    "{FILE}: the replace policy needs [attribution] replacement_trailer = \
                     \"Co-authored-by: Name <address the project owns>\""
                );
            }
        }
        for p in &self.rules.forbid_patterns {
            Regex::new(p).with_context(|| format!("{FILE}: [rules] forbid_patterns {p:?}"))?;
        }
        for g in self
            .rules
            .forbid_paths
            .iter()
            .chain(&self.rules.warn_paths)
            .chain(&self.rules.content_skip_paths)
        {
            globset::Glob::new(g).with_context(|| format!("{FILE}: [rules] path pattern {g:?}"))?;
        }
        Ok(())
    }

    pub fn humans(&self) -> impl Iterator<Item = (&String, &Contributor)> {
        self.contributors
            .iter()
            .filter(|(_, c)| c.kind == Kind::Human)
    }

    pub fn agents(&self) -> impl Iterator<Item = (&String, &Contributor)> {
        self.contributors
            .iter()
            .filter(|(_, c)| c.kind == Kind::Agent)
    }

    pub fn policy_of(&self, c: &Contributor) -> Policy {
        c.attribution.unwrap_or(self.attribution.default)
    }

    pub fn any_keys(&self) -> bool {
        self.contributors
            .values()
            .any(|c| !c.signing_keys.is_empty())
    }

    pub fn tree(&self, name: Option<&str>) -> Result<(&String, &Tree)> {
        match name {
            Some(n) => self
                .tree
                .get_key_value(n)
                .ok_or_else(|| anyhow!("{FILE} has no [tree.{n}]")),
            None => {
                let mut it = self.tree.iter();
                match (it.next(), it.next()) {
                    (Some(one), None) => Ok(one),
                    (None, _) => bail!("{FILE} has no [tree.<name>] entry; run `curtain init`"),
                    _ => bail!("{FILE} has several trees; name one with --tree"),
                }
            }
        }
    }
}

/// A linked private repository: its root and its parsed config.
#[derive(Debug, Clone)]
pub struct Repo {
    pub root: PathBuf,
    pub config: Config,
}

/// The private repository's root, from anywhere inside it or inside a public tree.
pub fn find_root(start: &Path) -> Result<PathBuf> {
    let mut dir = start.to_path_buf();
    loop {
        let top = git::try_git(&dir, ["rev-parse", "--show-toplevel"])
            .ok_or_else(|| anyhow!("{} is not inside a git repository", start.display()))?;
        let top = PathBuf::from(top);
        if top.join(FILE).is_file() {
            return Ok(top);
        }
        match git::try_git(&top, ["rev-parse", "--show-superproject-working-tree"]) {
            Some(up) if Path::new(&up) != top => dir = PathBuf::from(up),
            // A tree that is mounted but not recorded as a submodule yet (mid-`init`): the
            // repository around it counts when its config names this directory as a tree.
            _ if top
                .parent()
                .and_then(|p| find_root(p).ok())
                .is_some_and(|root| {
                    Repo::load_at(&root).is_ok_and(|r| r.tree_containing(&top).is_some())
                }) =>
            {
                return find_root(top.parent().expect("checked"));
            }
            _ => bail!(
                "no {FILE} in {}: run `curtain init` in the private repository",
                top.display()
            ),
        }
    }
}

impl Repo {
    pub fn load_at(root: &Path) -> Result<Repo> {
        let text = std::fs::read_to_string(root.join(FILE))
            .with_context(|| format!("could not read {}", root.join(FILE).display()))?;
        Ok(Repo {
            root: root.to_path_buf(),
            config: Config::parse(&text)?,
        })
    }

    /// Loads the config and refuses to run under any curtain but the pinned release.
    pub fn open() -> Result<Repo> {
        let cwd = std::env::current_dir()?;
        let repo = Repo::load_at(&find_root(&cwd)?)?;
        repo.check_pin()?;
        Ok(repo)
    }

    pub fn check_pin(&self) -> Result<()> {
        if let Some(want) = &self.config.curtain.version
            && want != VERSION
        {
            bail!(
                "this project pins curtain {want} in {FILE}, and this is curtain {VERSION}.\n\
                 Install the pinned release: {}",
                install_hint(want)
            );
        }
        Ok(())
    }

    pub fn tree_path(&self, tree: &Tree) -> PathBuf {
        self.root.join(&tree.path)
    }

    /// The tree whose checkout contains `dir`, if any.
    pub fn tree_containing(&self, dir: &Path) -> Option<(&String, &Tree)> {
        let dir = dir.canonicalize().ok()?;
        self.config.tree.iter().find(|(_, t)| {
            self.tree_path(t)
                .canonicalize()
                .is_ok_and(|p| dir.starts_with(p))
        })
    }

    /// `--tree NAME`, else the tree the current directory is in, else the only tree.
    pub fn pick_tree(&self, name: Option<&str>) -> Result<(&String, &Tree)> {
        if name.is_none()
            && let Ok(cwd) = std::env::current_dir()
            && let Some(found) = self.tree_containing(&cwd)
        {
            return Ok(found);
        }
        self.config.tree(name)
    }
}

/// The repository (`owner/name` on GitHub) releases come from when `[curtain] releases` is unset.
pub fn default_releases() -> &'static str {
    SOURCE_REPO.trim_start_matches("https://github.com/")
}

impl Tool {
    /// The repository (`owner/name` on GitHub) whose releases carry the binaries.
    pub fn releases_repo(&self) -> &str {
        self.releases
            .as_deref()
            .map(|r| {
                r.trim()
                    .trim_start_matches("https://github.com/")
                    .trim_end_matches('/')
            })
            .filter(|r| !r.is_empty())
            .unwrap_or(default_releases())
    }
}

pub fn install_hint(version: &str) -> String {
    format!(
        "sh .curtain/install.sh   (or: cargo install --git {SOURCE_REPO} --tag v{version} --locked)"
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_sync_schedule_is_cron_or_manual() {
        use super::{SyncSettings, check_schedule};
        for ok in ["7-59/10 * * * *", "17 * * * *", "0 6 * * MON-FRI", "manual"] {
            assert!(check_schedule(ok).is_ok(), "{ok}");
        }
        for bad in ["hourly", "* * * *", "0 6 * * * *", "0 6 * * 1;rm"] {
            assert!(check_schedule(bad).is_err(), "{bad}");
        }
        let at = |s: Option<&str>| SyncSettings {
            schedule: s.map(String::from),
        };
        assert_eq!(at(None).cron(), Some("7-59/10 * * * *"));
        assert_eq!(at(Some("manual")).cron(), None);
        assert_eq!(at(Some("17 * * * *")).cron(), Some("17 * * * *"));
    }

    use super::*;

    const BASE: &str = r#"
version = 1
[tree.public]
path = "public"
upstream = "https://github.com/acme/widget"
release_lines = '[0-9]+\.[0-9]+\.x'
[contributors.ada]
kind = "human"
public = "Ada Lovelace <ada@acme.example>"
"#;

    #[test]
    fn parses_and_applies_defaults() {
        let c = Config::parse(BASE).unwrap();
        let t = &c.tree["public"];
        assert_eq!(t.prefix(), "internal/");
        assert_eq!(t.trunk, "main");
        assert!(t.is_mainline("main") && t.is_mainline("1.2.x") && !t.is_mainline("1.2.xy"));
        assert_eq!(c.signing.require, Require::None);
        assert!(c.rules.forbid_paths.contains(&"AGENTS.md".to_string()));
    }

    #[test]
    fn an_explicit_staging_prefix_still_wins() {
        let old = BASE.replace(
            "path = \"public\"",
            "path = \"public\"\nstaging_prefix = \"public/\"",
        );
        let t = &Config::parse(&old).unwrap().tree["public"];
        assert_eq!(t.prefix(), "public/");
        assert_eq!(t.ruleset_targets(), ["refs/heads/public/main"]);
    }

    #[test]
    fn the_ruleset_protects_the_mainlines_and_leaves_topic_branches_open() {
        let c = Config::parse(BASE).unwrap();
        assert_eq!(
            c.tree["public"].ruleset_targets(),
            ["refs/heads/internal/main"]
        );
        let listed = BASE.replace(
            "release_lines =",
            "protected = [\"main\", \"[0-9]*.x\"]\nrelease_lines =",
        );
        assert_eq!(
            Config::parse(&listed).unwrap().tree["public"].ruleset_targets(),
            ["refs/heads/internal/main", "refs/heads/internal/[0-9]*.x"]
        );
        let everything = BASE.replace("release_lines =", "protected = [\"*\"]\nrelease_lines =");
        let e = Config::parse(&everything).unwrap_err().to_string();
        assert!(e.contains("covers topic branches"), "{e}");
        let no_trunk = BASE.replace(
            "release_lines =",
            "protected = [\"[0-9]*.x\"]\nrelease_lines =",
        );
        let e = Config::parse(&no_trunk).unwrap_err().to_string();
        assert!(e.contains("must cover the trunk"), "{e}");
    }

    #[test]
    fn unknown_agent_needs_patterns() {
        let bad = format!("{BASE}[contributors.housebot]\nkind = \"agent\"\n");
        assert!(
            Config::parse(&bad)
                .unwrap_err()
                .to_string()
                .contains("needs patterns")
        );
        let good = format!("{bad}patterns = ['housebot@acme']\n");
        Config::parse(&good).unwrap();
    }

    #[test]
    fn replace_needs_a_trailer() {
        let bad =
            format!("{BASE}[contributors.claude]\nkind = \"agent\"\nattribution = \"replace\"\n");
        assert!(Config::parse(&bad).is_err());
        let good = format!(
            "{bad}[attribution]\nreplacement_trailer = \"Co-authored-by: AI <ai@acme.example>\"\n"
        );
        Config::parse(&good).unwrap();
        // The earlier names still read.
        let old = format!(
            "{BASE}[contributors.claude]\nkind = \"agent\"\nattribution = \"neutral\"\n\
             [attribution]\nneutral_trailer = \"Co-authored-by: AI <ai@acme.example>\"\n"
        );
        let c = Config::parse(&old).unwrap();
        assert!(c.attribution.replacement_trailer.is_some());
    }

    #[test]
    fn public_committer_only_under_keep_with_a_key() {
        let agent = "[contributors.claude]\nkind = \"agent\"\npublic_committer = true\n\
                     public = \"Claude <claude@acme.example>\"\n\
                     signing_keys = [\"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl\"]\n";
        assert!(Config::parse(&format!("{BASE}{agent}")).is_err());
        Config::parse(&format!("{BASE}{agent}attribution = \"keep\"\n")).unwrap();
    }

    #[test]
    fn identities() {
        assert_eq!(split_identity("A B <a@b.c>"), Some(("A B", "a@b.c")));
        assert_eq!(split_identity("a@b.c"), None);
        assert_eq!(split_identity("<a@b.c>"), None);
    }
}
