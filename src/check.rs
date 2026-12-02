//! The hygiene rules, applied to every unpublished commit in a range of a public tree.
//!
//!   1. author: a listed person, or an outside contributor under their own name (a warning);
//!      never an AI or tool identity, never a listed person's private address
//!   2. committer: the author, or GitHub, or an agent that opted in as public committer
//!   3. dates: committer date equals author date
//!   4. message: no AI attribution a policy forbids, no private names, no tracker numbers
//!   5. added lines: no private names, tracker numbers or custom patterns
//!   6. paths: forbidden paths are errors, flagged new files are warnings
//!   7. signatures: valid, by a listed key, by the committer; present where required
//!
//! For an outside contributor's commit, rules 2 to 4 do not apply and content hits are
//! warnings. A commit already on a public mainline branch is skipped: it can only be fixed
//! forward.
use crate::attribution::Agents;
use crate::config::{GITHUB_COMMITTER, Policy, Repo, Require, TrackerRefs, Tree, split_identity};
use crate::git;
use crate::signing::{Sig, Verifier};
use anyhow::{Context, Result, anyhow};
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use std::path::PathBuf;

/// In place of `old`: no commit is excluded but the published ones.
pub const EMPTY_BASE: &str = "";

#[derive(Debug, Default, Clone, Copy)]
pub struct Options {
    /// Rules 1 to 3 and 7 only.
    pub identity_only: bool,
    /// The last commit of the range must carry a listed person's signature.
    pub require_head_signature: bool,
}

#[derive(Debug, Default)]
pub struct Report {
    pub commits: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn print(&self, label: &str) {
        for w in &self.warnings {
            println!("WARN  {w}");
        }
        for e in &self.errors {
            println!("ERROR {e}");
        }
        println!(
            "curtain check: {} unpublished commit(s) in {label}, {} error(s), {} warning(s)",
            self.commits,
            self.errors.len(),
            self.warnings.len()
        );
    }

    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

pub struct Checker<'a> {
    repo: &'a Repo,
    tree: &'a Tree,
    pub dir: PathBuf,
    agents: Agents,
    private_names: Vec<String>,
    aliases: Vec<(String, String)>,
    forbid: Vec<Regex>,
    tracker: Regex,
    forbid_paths: GlobSet,
    warn_paths: GlobSet,
    skip_paths: GlobSet,
    verifier: Option<Verifier>,
}

fn globs(list: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for g in list {
        b.add(Glob::new(g)?);
    }
    Ok(b.build()?)
}

/// The last path segment of a repository URL, without `.git`.
pub fn repo_name(url: &str) -> Option<String> {
    let name = url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit(['/', ':'])
        .next()?
        .to_string();
    if name.is_empty() { None } else { Some(name) }
}

/// A bare `#12` that names the private tracker. `owner/repo#12`, `&#12;` and `abc#12` are not.
pub fn has_tracker_ref(re: &Regex, line: &str) -> bool {
    re.find_iter(line).any(|m| {
        line[..m.start()]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || "_/.&-".contains(c)))
    })
}

/// True when `name` appears in `text` as a whole word: "app" is not found in "application".
pub fn contains_word(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

impl<'a> Checker<'a> {
    pub fn new(repo: &'a Repo, tree: &'a Tree) -> Result<Checker<'a>> {
        let config = &repo.config;
        let mut private_names: Vec<String> = config
            .rules
            .private_names
            .iter()
            .map(|n| n.to_lowercase())
            .filter(|n| !n.is_empty())
            .collect();
        // The private repository's own name is a private name, unless the rules say that
        // repository is not hidden.
        if config.rules.hide_private_repo
            && let Some(name) = git::try_git(&repo.root, ["remote", "get-url", "origin"])
                .as_deref()
                .and_then(repo_name)
                .map(|n| n.to_lowercase())
            && !private_names.contains(&name)
            && Some(name.as_str())
                != repo_name(&tree.upstream)
                    .map(|n| n.to_lowercase())
                    .as_deref()
        {
            private_names.push(name);
        }
        let mut aliases = vec![];
        for (name, c) in config.humans() {
            for a in &c.aliases {
                aliases.push((a.to_lowercase(), name.clone()));
            }
        }
        let mut forbid = vec![];
        for p in &config.rules.forbid_patterns {
            forbid.push(Regex::new(p)?);
        }
        let verifier = if config.any_keys() || config.signing.require != Require::None {
            Some(Verifier::for_worktree(&repo.root, config)?)
        } else {
            None
        };
        Ok(Checker {
            repo,
            tree,
            dir: repo.tree_path(tree),
            agents: Agents::from_config(config)?,
            private_names,
            aliases,
            forbid,
            tracker: Regex::new(r"#\d{1,5}\b").expect("built-in pattern"),
            forbid_paths: globs(&config.rules.forbid_paths)?,
            warn_paths: globs(&config.rules.warn_paths)?,
            skip_paths: globs(&config.rules.content_skip_paths)?,
            verifier,
        })
    }

    /// The public mainline branches as fetched into the `upstream` remote.
    pub fn published(&self) -> Vec<String> {
        git::try_git(
            &self.dir,
            [
                "for-each-ref",
                "--format=%(refname)",
                "refs/remotes/upstream/",
            ],
        )
        .unwrap_or_default()
        .lines()
        .filter(|r| {
            r.strip_prefix("refs/remotes/upstream/")
                .is_some_and(|b| self.tree.is_published_branch(b))
        })
        .map(str::to_string)
        .collect()
    }

    /// Why a line of text may not be published, if it may not.
    fn content_hit(&self, line: &str) -> Option<String> {
        let lower = line.to_lowercase();
        if let Some(n) = self.private_names.iter().find(|n| contains_word(&lower, n)) {
            return Some(format!("private name {n:?}"));
        }
        if let Some((a, _)) = self
            .aliases
            .iter()
            .find(|(a, _)| lower.contains(a.as_str()))
        {
            return Some(format!("private address {a:?}"));
        }
        if self.repo.config.rules.tracker_refs == TrackerRefs::Forbid
            && has_tracker_ref(&self.tracker, line)
        {
            return Some("tracker number".into());
        }
        self.forbid
            .iter()
            .find(|r| r.is_match(line))
            .map(|r| format!("pattern {:?}", r.as_str()))
    }

    /// (path, line number, text) for each line the commit adds.
    fn added_lines(&self, sha: &str) -> Result<Vec<(String, usize, String)>> {
        let out = git::git(
            &self.dir,
            [
                "show",
                "--format=",
                "-U0",
                "--no-ext-diff",
                "--no-color",
                "--no-renames",
                "-m",
                "--first-parent",
                sha,
            ],
        )?;
        let mut lines = vec![];
        let (mut path, mut n) = (None::<String>, 0usize);
        for line in out.split('\n') {
            if let Some(p) = line.strip_prefix("+++ ") {
                path = p.strip_prefix("b/").map(str::to_string);
            } else if line.starts_with("@@") {
                n = line
                    .split('+')
                    .nth(1)
                    .and_then(|s| s.split([',', ' ']).next())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            } else if let (Some(text), Some(p)) = (line.strip_prefix('+'), &path) {
                lines.push((p.clone(), n, text.to_string()));
                n += 1;
            }
        }
        Ok(lines)
    }

    fn paths(&self, sha: &str, filter: &str) -> Result<Vec<String>> {
        Ok(git::git(
            &self.dir,
            [
                "show",
                "--format=",
                "--name-only",
                "--no-renames",
                "-m",
                "--first-parent",
                &format!("--diff-filter={filter}"),
                sha,
            ],
        )?
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
    }

    /// Checks the commits reachable from `new` and not from `old` or a published branch.
    pub fn range(&self, old: &str, new: &str, opts: Options) -> Result<Report> {
        let config = &self.repo.config;
        let rules = &config.rules;
        let mut args = vec![
            "log".to_string(),
            "--reverse".into(),
            "--format=%H%x00%an <%ae>%x00%cn <%ce>%x00%aI%x00%cI".into(),
            new.to_string(),
        ];
        if old != EMPTY_BASE {
            args.push(format!("^{old}"));
        }
        args.extend(self.published().iter().map(|r| format!("^{r}")));
        let out = git::git(&self.dir, &args)
            .with_context(|| format!("could not list {old}..{new} in {}", self.tree.path))?;
        let head = git::rev(&self.dir, new).ok_or_else(|| anyhow!("no commit {new}"))?;
        let mut report = Report::default();
        for line in out.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\0').collect();
            let [sha, author, committer, adate, cdate] = f[..] else {
                continue;
            };
            report.commits += 1;
            let short = git::short(sha);
            let (errors, warnings) = (&mut report.errors, &mut report.warnings);
            let author_email = split_identity(author)
                .map(|x| x.1.to_lowercase())
                .unwrap_or_default();

            // Rule 1.
            let listed = config
                .humans()
                .find(|(_, c)| c.public.as_deref() == Some(author));
            let alias = self.aliases.iter().find(|(a, _)| *a == author_email);
            let mut ours = listed.is_some();
            if listed.is_none() {
                if let Some((_, owner)) = alias {
                    ours = true;
                    errors.push(format!(
                        "{short} author {author:?} is {owner}'s private address: commit as {}",
                        config.contributors[owner]
                            .public
                            .as_deref()
                            .unwrap_or(owner)
                    ));
                } else if let Some(agent) = self.agents.identity(author) {
                    errors.push(format!(
                        "{short} author {author:?} is the agent {}: an agent is never the \
                         author of a public commit",
                        agent.name
                    ));
                } else {
                    warnings.push(format!(
                        "{short} outside author {author:?}: accepted as authored; if this is \
                         a listed contributor's commit, its identity is wrong"
                    ));
                }
            }

            // Rule 2.
            let agent_committer = self.agents.identity(committer);
            let opted_in = agent_committer
                .is_some_and(|a| a.public_committer && a.public.as_deref() == Some(committer));
            if let Some(agent) = agent_committer.filter(|_| !opted_in) {
                errors.push(format!(
                    "{short} committer {committer:?} is the agent {}: an agent is not a public \
                     committer unless it sets public_committer under attribution = \"keep\"",
                    agent.name
                ));
            } else if ours
                && rules.committer_matches_author
                && committer != author
                && committer != GITHUB_COMMITTER
                && !opted_in
            {
                errors.push(format!(
                    "{short} committer {committer:?} is neither the author nor GitHub"
                ));
            }

            // Rule 3.
            if ours && rules.dates_match && adate != cdate {
                errors.push(format!(
                    "{short} committer date {cdate} != author date {adate} \
                     (git rebase --committer-date-is-author-date)"
                ));
            }

            // Rule 7.
            if let Some(verifier) = &self.verifier {
                let sig = verifier.verify(&self.dir, sha)?;
                match &sig {
                    Sig::Good {
                        owner,
                        human: false,
                    } => {
                        let policy = config.policy_of(&config.contributors[owner]);
                        if policy != Policy::Keep {
                            errors.push(format!(
                                "{short} is signed with the agent {owner}'s key, which publishes \
                                 the attribution its {} policy removes",
                                policy.as_str()
                            ));
                        }
                    }
                    Sig::Good { owner, human: true } => {
                        let public = config.contributors[owner].public.as_deref();
                        if public != Some(committer) {
                            errors.push(format!(
                                "{short} is signed by {owner} but committed by {committer:?}: \
                                 the signer must be the committer"
                            ));
                        }
                    }
                    Sig::Unlisted(why) if ours && committer != GITHUB_COMMITTER => {
                        errors.push(format!("{short} {why}"));
                    }
                    _ => {}
                }
                let required = (ours && config.signing.require == Require::All)
                    || (opts.require_head_signature && sha == head);
                if required && !sig.by_human() {
                    errors.push(format!(
                        "{short} must be signed by a listed person's key ([signing] require = \
                         \"{}\"){}",
                        config.signing.require.as_str(),
                        if sha == head && opts.require_head_signature {
                            ": sign the head commit of this branch"
                        } else {
                            ""
                        }
                    ));
                }
            }
            if opts.identity_only {
                continue;
            }

            // Rule 4.
            if ours {
                let message = git::git(&self.dir, ["log", "-1", "--format=%B", sha])?;
                for (n, agent, text) in self.agents.findings(&message) {
                    errors.push(format!(
                        "{short} message line {n}: AI attribution ({}, policy {}): {}",
                        agent.name,
                        agent.policy.as_str(),
                        clip(&text)
                    ));
                }
                for (n, text) in message.lines().enumerate() {
                    if let Some(why) = self.content_hit(text) {
                        errors.push(format!(
                            "{short} message line {}: {why}: {}",
                            n + 1,
                            clip(text.trim())
                        ));
                    }
                }
            }

            // Rule 5.
            for (path, n, text) in self.added_lines(sha)? {
                if self.skip_paths.is_match(&path) {
                    continue;
                }
                if let Some(why) = self.content_hit(&text) {
                    let finding = format!("{short} {path}:{n}: {why}: {}", clip(text.trim()));
                    if ours {
                        errors.push(finding)
                    } else {
                        warnings.push(finding)
                    }
                }
            }

            // Rule 6.
            for path in self.paths(sha, "AMT")? {
                if self.forbid_paths.is_match(&path) {
                    let finding =
                        format!("{short} touches {path}: this path never goes in a public tree");
                    if ours {
                        errors.push(finding)
                    } else {
                        warnings.push(finding)
                    }
                }
            }
            for path in self.paths(sha, "A")? {
                if self.warn_paths.is_match(&path) {
                    warnings.push(format!(
                        "{short} adds {path}: check it is meant to be public"
                    ));
                }
            }
        }
        Ok(report)
    }
}

fn clip(s: &str) -> String {
    s.chars().take(140).collect()
}

/// The commit a revision of the private repository records for the tree, if any.
pub fn pointer(repo: &Repo, tree: &Tree, rev: &str) -> Option<String> {
    let out = git::try_git(&repo.root, ["ls-tree", rev, &tree.path])?;
    let mut f = out.split_whitespace();
    let (_, kind, sha) = (f.next()?, f.next()?, f.next()?);
    (kind == "commit").then(|| sha.to_string())
}

/// True when `sha` is on a staging mainline branch as fetched into `origin`.
pub fn on_staging_mainline(tree: &Tree, dir: &std::path::Path, sha: &str) -> bool {
    let prefix = format!("refs/remotes/origin/{}", tree.prefix());
    git::try_git(dir, ["for-each-ref", "--format=%(refname)", &prefix])
        .unwrap_or_default()
        .lines()
        .any(|r| {
            r.strip_prefix(&prefix).is_some_and(|b| tree.is_mainline(b))
                && git::is_ancestor(dir, sha, r)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_refs() {
        let re = Regex::new(r"#\d{1,5}\b").unwrap();
        for hit in ["Fix #12", "(#407)", "see #1, then", "#99999"] {
            assert!(has_tracker_ref(&re, hit), "{hit}");
        }
        for miss in [
            "acme/widget#12",
            "&#8212;",
            "color: #1234567",
            "# 12",
            "abc#12",
            "#12ab",
        ] {
            assert!(!has_tracker_ref(&re, miss), "{miss}");
        }
    }

    #[test]
    fn private_names_match_whole_words() {
        assert!(contains_word(
            "see acme/app-internal for it",
            "app-internal"
        ));
        assert!(contains_word("the app.", "app"));
        assert!(!contains_word("the application", "app"));
    }

    #[test]
    fn repo_names() {
        assert_eq!(
            repo_name("https://github.com/acme/widget-internal.git").unwrap(),
            "widget-internal"
        );
        assert_eq!(
            repo_name("git@github.com:acme/widget.git").unwrap(),
            "widget"
        );
        assert_eq!(repo_name("/tmp/x/private/").unwrap(), "private");
    }
}
