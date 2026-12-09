//! `curtain admin`: write the GitHub settings that `curtain doctor` checks, through the
//! GitHub CLI. It shows the plan, asks once, and changes only what differs, so it can be run
//! again at any time. It needs admin rights on both repositories.
use crate::ci::{self, STATUS_CONTEXT, gh, gh_json};
use crate::config::{Repo, Tree};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::{BufRead, IsTerminal, Write};
use std::process::{Command, Stdio};

pub struct Options {
    pub yes: bool,
    pub dry_run: bool,
    pub publish: bool,
}

type Step = Box<dyn FnOnce() -> Result<()>>;

#[derive(Default)]
struct Plan {
    done: Vec<String>,
    changes: Vec<(String, Step)>,
    notes: Vec<String>,
}

impl Plan {
    fn ok(&mut self, what: &str) {
        self.done.push(what.to_string());
    }
    fn change(&mut self, what: String, step: Step) {
        self.changes.push((what, step));
    }
    fn note(&mut self, what: String) {
        self.notes.push(what);
    }
    /// The plan as Markdown: what changes, what is already right, and notes, each grouped
    /// by repository.
    fn print(&self) {
        let changes: Vec<&str> = self.changes.iter().map(|(w, _)| w.as_str()).collect();
        let done: Vec<&str> = self.done.iter().map(String::as_str).collect();
        let notes: Vec<&str> = self.notes.iter().map(String::as_str).collect();
        for (title, items) in [
            ("Will change", changes),
            ("Already set", done),
            ("Notes", notes),
        ] {
            if items.is_empty() {
                continue;
            }
            println!("\n## {title}");
            let mut current: Option<&str> = None;
            for item in items {
                let (repo, what) = match item.split_once(": ") {
                    Some((r, w)) if r.contains('/') && !r.contains(' ') => (Some(r), w),
                    _ => (None, item),
                };
                if repo != current {
                    if let Some(r) = repo {
                        println!("\n### {r}");
                    } else {
                        println!();
                    }
                    current = repo;
                }
                println!("- {what}");
            }
        }
        println!();
    }
}

/// A ruleset in a sentence: the branches it covers, then what it does.
fn describe_ruleset(r: &Value) -> String {
    let branches: Vec<String> = r
        .pointer("/conditions/ref_name/include")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|b| match b {
            "~DEFAULT_BRANCH" => "the default branch".to_string(),
            b => b.strip_prefix("refs/heads/").unwrap_or(b).to_string(),
        })
        .collect();
    let mut does: Vec<String> = vec![];
    let kinds: Vec<&str> = r["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["type"].as_str())
        .collect();
    if kinds.contains(&"update") {
        does.push("no direct pushes".into());
    }
    if kinds.contains(&"non_fast_forward") {
        does.push("no force pushes".into());
    }
    if kinds.contains(&"deletion") {
        does.push("no deletion".into());
    }
    if kinds.contains(&"pull_request") {
        does.push("every change needs a pull request with one approval".into());
    }
    if kinds.contains(&"required_status_checks") {
        does.push(format!("the {STATUS_CONTEXT} check must pass"));
    }
    let deploy_keys = r["bypass_actors"]
        .as_array()
        .is_some_and(|a| a.iter().any(|b| b["actor_type"] == "DeployKey"));
    if deploy_keys {
        does.push("only the deploy keys can bypass it".into());
    }
    format!("protect {}: {}", branches.join(" and "), does.join(", "))
}

/// `gh api` with a JSON body.
fn gh_send(method: &str, path: &str, body: &Value) -> Result<Value> {
    let mut child = Command::new("gh")
        .args(["api", "-X", method, path, "--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not run the GitHub CLI (gh)")?;
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(body.to_string().as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "gh api -X {method} {path} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(serde_json::from_str(text.trim()).unwrap_or(Value::Null))
}

/// `gh` with a value on standard input (a secret never goes on a command line).
fn gh_stdin(args: &[&str], input: &str) -> Result<()> {
    let mut child = Command::new("gh")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not run the GitHub CLI (gh)")?;
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(input.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "gh {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn not_found(e: &anyhow::Error) -> bool {
    let s = e.to_string();
    s.contains("404") || s.contains("Not Found")
}

/// A branch ruleset as `curtain admin` writes it.
fn ruleset(name: &str, include: Vec<String>, rules: Vec<Value>, deploy_keys: bool) -> Value {
    let bypass: Vec<Value> = if deploy_keys {
        vec![json!({"actor_id": null, "actor_type": "DeployKey", "bypass_mode": "always"})]
    } else {
        vec![]
    };
    json!({
        "name": name,
        "target": "branch",
        "enforcement": "active",
        "conditions": {"ref_name": {"include": include, "exclude": []}},
        "rules": rules,
        "bypass_actors": bypass,
    })
}

fn rule(kind: &str) -> Value {
    json!({ "type": kind })
}

fn gate_rule() -> Value {
    json!({
        "type": "required_status_checks",
        "parameters": {
            "strict_required_status_checks_policy": false,
            "required_status_checks": [{ "context": STATUS_CONTEXT }],
        }
    })
}

fn pull_request_rule() -> Value {
    json!({
        "type": "pull_request",
        "parameters": {
            "required_approving_review_count": 1,
            "dismiss_stale_reviews_on_push": true,
            "require_code_owner_review": false,
            "require_last_push_approval": false,
            "required_review_thread_resolution": false,
        }
    })
}

/// What decides whether a ruleset already says what we want: its targets, its rules and
/// their required checks, its bypass list and its enforcement.
fn shape(r: &Value) -> String {
    let mut include: Vec<String> = r
        .pointer("/conditions/ref_name/include")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    include.sort();
    let mut rules: Vec<String> = r["rules"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| {
                    let checks: Vec<&str> = x
                        .pointer("/parameters/required_status_checks")
                        .and_then(Value::as_array)
                        .map(|l| l.iter().filter_map(|c| c["context"].as_str()).collect())
                        .unwrap_or_default();
                    format!("{}{:?}", x["type"].as_str().unwrap_or("?"), checks)
                })
                .collect()
        })
        .unwrap_or_default();
    rules.sort();
    let mut bypass: Vec<String> = r["bypass_actors"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|b| format!("{}/{}", b["actor_type"], b["bypass_mode"]))
                .collect()
        })
        .unwrap_or_default();
    bypass.sort();
    format!(
        "{include:?} {rules:?} {bypass:?} {}",
        r["enforcement"].as_str().unwrap_or("?")
    )
}

fn plan_ruleset(plan: &mut Plan, slug: &str, want: Value) -> Result<()> {
    let name = want["name"].as_str().unwrap_or_default().to_string();
    let list = gh_json(&["api", &format!("repos/{slug}/rulesets?per_page=100")])
        .with_context(|| format!("could not read the rulesets of {slug}"))?;
    let existing = list
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["name"] == name.as_str())
        .and_then(|r| r["id"].as_u64());
    let what = describe_ruleset(&want);
    match existing {
        Some(id) => {
            let have = gh_json(&["api", &format!("repos/{slug}/rulesets/{id}")])?;
            if shape(&have) == shape(&want) {
                plan.ok(&format!("{slug}: {what} (ruleset \"{name}\")"));
            } else {
                let path = format!("repos/{slug}/rulesets/{id}");
                plan.change(
                    format!("{slug}: {what} (updates the ruleset \"{name}\")"),
                    Box::new(move || gh_send("PUT", &path, &want).map(drop)),
                );
            }
        }
        None => {
            let path = format!("repos/{slug}/rulesets");
            plan.change(
                format!("{slug}: {what} (a new ruleset \"{name}\")"),
                Box::new(move || gh_send("POST", &path, &want).map(drop)),
            );
        }
    }
    Ok(())
}

/// An environment whose secrets only the default branch can use.
fn plan_environment(plan: &mut Plan, slug: &str, env: &str, default_branch: &str) -> Result<()> {
    let base = format!("repos/{slug}/environments/{env}");
    let current = match gh_json(&["api", &base]) {
        Ok(v) => Some(v),
        Err(e) if not_found(&e) => None,
        Err(e) => return Err(e),
    };
    let custom = current
        .as_ref()
        .and_then(|v| v.pointer("/deployment_branch_policy/custom_branch_policies"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let policies: Vec<String> = if custom {
        gh_json(&["api", &format!("{base}/deployment-branch-policies")])?["branch_policies"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| p["name"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        vec![]
    };
    if custom && policies == [default_branch] {
        plan.ok(&format!(
            "{slug}: only {default_branch} can use the secrets of the {env} environment"
        ));
        return Ok(());
    }
    let what = format!(
        "{slug}: {} the {env} environment, so only {default_branch} can use its secrets",
        if current.is_some() { "limit" } else { "create" }
    );
    let default_branch = default_branch.to_string();
    plan.change(
        what,
        Box::new(move || {
            gh_send(
                "PUT",
                &base,
                &json!({"deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true}}),
            )?;
            let existing = gh_json(&["api", &format!("{base}/deployment-branch-policies")])?;
            for p in existing["branch_policies"].as_array().into_iter().flatten() {
                if p["name"] != default_branch.as_str()
                    && let Some(id) = p["id"].as_u64()
                {
                    gh(&[
                        "api",
                        "-X",
                        "DELETE",
                        &format!("{base}/deployment-branch-policies/{id}"),
                    ])?;
                }
            }
            if !existing["branch_policies"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| p["name"] == default_branch.as_str())
            {
                gh_send(
                    "POST",
                    &format!("{base}/deployment-branch-policies"),
                    &json!({"name": default_branch, "type": "branch"}),
                )?;
            }
            Ok(())
        }),
    );
    Ok(())
}

/// A deploy key with write access on `key_repo`, its private half stored as `secret` in the
/// private repository's `env`. A new key pair is made only when either half is missing.
fn plan_deploy_key(
    plan: &mut Plan,
    key_repo: &str,
    title: &str,
    private_repo: &str,
    env: &str,
    secret: &str,
) -> Result<()> {
    let keys = gh_json(&["api", &format!("repos/{key_repo}/keys?per_page=100")])
        .with_context(|| format!("could not read the deploy keys of {key_repo}"))?;
    let old: Vec<u64> = keys
        .as_array()
        .into_iter()
        .flatten()
        .filter(|k| k["title"] == title)
        .filter_map(|k| k["id"].as_u64())
        .collect();
    let has_key = keys
        .as_array()
        .into_iter()
        .flatten()
        .any(|k| k["title"] == title && k["read_only"] == false);
    let has_secret = match gh(&[
        "api",
        &format!("repos/{private_repo}/environments/{env}/secrets/{secret}"),
    ]) {
        Ok(_) => true,
        Err(e) if not_found(&e) => false,
        Err(e) => return Err(e),
    };
    if has_key && has_secret {
        plan.ok(&format!(
            "{key_repo}: a deploy key that can push (\"{title}\"), kept as the secret {secret} \
             in the {env} environment"
        ));
        return Ok(());
    }
    // A key made before curtain, under another title: the secret is taken as its private half
    // (GitHub never shows a secret, so the pair cannot be compared) and nothing is replaced.
    let has_other_key = keys
        .as_array()
        .into_iter()
        .flatten()
        .any(|k| k["read_only"] == false);
    if has_secret && has_other_key && old.is_empty() {
        plan.ok(&format!(
            "{key_repo}: an existing deploy key that can push, kept as the secret {secret} in \
             the {env} environment ([keys] in {}; curtain did not make it)",
            crate::config::FILE
        ));
        return Ok(());
    }
    let (key_repo, title, private_repo, env, secret) = (
        key_repo.to_string(),
        title.to_string(),
        private_repo.to_string(),
        env.to_string(),
        secret.to_string(),
    );
    plan.change(
        format!(
            "{key_repo}: make a deploy key that can push (\"{title}\") and keep it as the \
             secret {secret} in {private_repo}'s {env} environment{}",
            if old.is_empty() {
                ""
            } else {
                " (replacing the old one)"
            }
        ),
        Box::new(move || {
            let (private, public) = keypair(&title)?;
            for id in old {
                gh(&[
                    "api",
                    "-X",
                    "DELETE",
                    &format!("repos/{key_repo}/keys/{id}"),
                ])?;
            }
            gh_send(
                "POST",
                &format!("repos/{key_repo}/keys"),
                &json!({"title": title, "key": public.trim(), "read_only": false}),
            )?;
            gh_stdin(
                &[
                    "secret",
                    "set",
                    &secret,
                    "--env",
                    &env,
                    "--repo",
                    &private_repo,
                ],
                &private,
            )
        }),
    );
    Ok(())
}

/// A fresh ed25519 key pair: (private, public). The files live only in a temporary directory.
fn keypair(comment: &str) -> Result<(String, String)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("key");
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(&path)
        .output()
        .context("could not run ssh-keygen")?;
    if !out.status.success() {
        bail!(
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let private = std::fs::read_to_string(&path)?;
    let public = std::fs::read_to_string(path.with_extension("pub"))?;
    Ok((private, public))
}

fn public_slug(tree: &Tree) -> Result<String> {
    ci::slug_of(&tree.upstream).ok_or_else(|| {
        anyhow!(
            "{} is not a GitHub repository, so curtain cannot set it up",
            tree.upstream
        )
    })
}

fn confirm(n: usize) -> Result<bool> {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        bail!("{n} change(s) to make: pass --yes to make them without a terminal");
    }
    eprint!("Make these {n} change(s)? (yes/no) [no]: ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "yes" | "y"))
}

/// The rules GitHub applies to a branch: empty when it does not enforce the repository's
/// rulesets (a private repository on GitHub Free).
fn enforced(slug: &str, branch: &str) -> Option<bool> {
    gh_json(&["api", &format!("repos/{slug}/rules/branches/{branch}")])
        .ok()
        .map(|v| {
            v.as_array()
                .is_some_and(|a| a.iter().any(|r| r["type"] == "update"))
        })
}

pub fn run(repo: &Repo, opts: Options) -> Result<()> {
    let c = &repo.config;
    let private = ci::private_slug(repo)?;
    let info = gh_json(&["api", &format!("repos/{private}")])
        .with_context(|| format!("could not read {private}"))?;
    let default_branch = info["default_branch"]
        .as_str()
        .unwrap_or("main")
        .to_string();
    if info.pointer("/permissions/admin") == Some(&Value::Bool(false)) {
        bail!("changing the settings of {private} needs admin rights on it");
    }
    let mut plan = Plan::default();

    // The private repository: the staging mainlines and the default branch.
    for (name, tree) in &c.tree {
        plan_ruleset(
            &mut plan,
            &private,
            ruleset(
                &format!("curtain staging ({name})"),
                tree.ruleset_targets(),
                vec![
                    rule("deletion"),
                    rule("non_fast_forward"),
                    rule("update"),
                    gate_rule(),
                ],
                true,
            ),
        )?;
    }
    plan_ruleset(
        &mut plan,
        &private,
        ruleset(
            "curtain default branch",
            vec!["~DEFAULT_BRANCH".into()],
            vec![rule("deletion"), rule("non_fast_forward")],
            false,
        ),
    )?;
    let keys = &c.keys;
    plan_environment(
        &mut plan,
        &private,
        &keys.staging_environment,
        &default_branch,
    )?;
    if keys.publish_environment != keys.staging_environment {
        plan_environment(
            &mut plan,
            &private,
            &keys.publish_environment,
            &default_branch,
        )?;
    }
    plan_deploy_key(
        &mut plan,
        &private,
        "curtain staging",
        &private,
        &keys.staging_environment,
        &keys.staging_secret,
    )?;

    // Each public repository: what sync publishes, the release branch, the default branch.
    for (name, tree) in &c.tree {
        let public = public_slug(tree)?;
        let published: Vec<String> = tree
            .protected_globs()
            .iter()
            .map(|g| format!("refs/heads/{g}"))
            .collect();
        // Outside contributors' pull requests are merged here by a maintainer, and sync
        // fast-forwards these branches with the publish key.
        plan_ruleset(
            &mut plan,
            &public,
            ruleset(
                &format!("curtain published ({name})"),
                published,
                vec![
                    rule("deletion"),
                    rule("non_fast_forward"),
                    pull_request_rule(),
                ],
                true,
            ),
        )?;
        if let Some(release) = &tree.release_pointer {
            plan_ruleset(
                &mut plan,
                &public,
                ruleset(
                    &format!("curtain release ({name})"),
                    vec![format!("refs/heads/{release}")],
                    vec![rule("deletion"), rule("non_fast_forward"), rule("update")],
                    true,
                ),
            )?;
            let pinfo = gh_json(&["api", &format!("repos/{public}")])?;
            let current = pinfo["default_branch"].as_str().unwrap_or_default();
            if current == tree.trunk {
                plan.ok(&format!("{public}: {} is the default branch", tree.trunk));
            } else if gh(&["api", &format!("repos/{public}/branches/{}", tree.trunk)]).is_ok() {
                let (path, trunk) = (format!("repos/{public}"), tree.trunk.clone());
                plan.change(
                    format!(
                        "{public}: make {} the default branch instead of {current}, so pull \
                         requests target it",
                        tree.trunk
                    ),
                    Box::new(move || {
                        gh_send("PATCH", &path, &json!({"default_branch": trunk})).map(drop)
                    }),
                );
            } else {
                plan.note(format!(
                    "{public} has no {} branch yet: the first sync creates it. Run `curtain \
                     admin` again afterwards to make it the default branch",
                    tree.trunk
                ));
            }
        }
        plan_deploy_key(
            &mut plan,
            &public,
            "curtain publish",
            &private,
            &keys.publish_environment,
            &keys.publish_secret,
        )?;
    }

    // The publish switch: only on request.
    let publishing = gh(&[
        "api",
        &format!("repos/{private}/actions/variables/CURTAIN_PUBLISH"),
        "--jq",
        ".value",
    ])
    .is_ok_and(|v| v == "true");
    if publishing {
        plan.ok("publishing to the public repository is on (CURTAIN_PUBLISH)");
    } else if opts.publish {
        let private = private.clone();
        plan.change(
            "turn publishing to the public repository on (CURTAIN_PUBLISH = true)".into(),
            Box::new(move || {
                gh(&[
                    "variable",
                    "set",
                    "CURTAIN_PUBLISH",
                    "--body",
                    "true",
                    "--repo",
                    &private,
                ])
                .map(drop)
            }),
        );
    } else {
        plan.note("publishing stays off until `curtain admin --publish`".into());
    }

    let n = plan.changes.len();
    plan.print();
    if n == 0 {
        println!("curtain admin: nothing to change");
    } else if opts.dry_run {
        println!(
            "Nothing was changed: this is only the plan. `curtain admin` makes these {n} change(s)."
        );
        return Ok(());
    } else if !opts.yes && !confirm(n)? {
        bail!("nothing was changed");
    } else {
        for (what, step) in plan.changes {
            step().with_context(|| format!("failed: {what}"))?;
            println!("done: {what}");
        }
    }

    // GitHub accepts a ruleset it will not enforce: read back what it applies.
    for tree in c.tree.values() {
        let branch = format!("{}{}", tree.prefix(), tree.trunk);
        if enforced(&private, &branch) == Some(false) {
            println!(
                "WARNING  GitHub applies no rule to {branch} in {private}: rulesets on a private \
                 repository are enforced only on GitHub Pro, Team or Enterprise. Upgrade the \
                 plan, or make the repository public (see the README)"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ruleset_as_github_returns_it_matches_what_admin_writes() {
        let want = ruleset(
            "curtain staging (public)",
            vec!["refs/heads/internal/dev".into()],
            vec![rule("update"), rule("deletion"), gate_rule()],
            true,
        );
        let have = json!({
            "id": 7, "name": "curtain staging (public)", "target": "branch",
            "source_type": "Repository", "enforcement": "active",
            "conditions": {"ref_name": {"exclude": [], "include": ["refs/heads/internal/dev"]}},
            "rules": [
                {"type": "deletion"},
                {"type": "required_status_checks", "parameters": {
                    "strict_required_status_checks_policy": false,
                    "required_status_checks": [{"context": "curtain-gate", "integration_id": 15368}]}},
                {"type": "update"}
            ],
            "bypass_actors": [{"actor_id": null, "actor_type": "DeployKey", "bypass_mode": "always"}]
        });
        assert_eq!(shape(&have), shape(&want));
        let mut admin = have.clone();
        admin["bypass_actors"]
            .as_array_mut()
            .unwrap()
            .push(json!({"actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always"}));
        assert_ne!(shape(&admin), shape(&want));
    }
}
