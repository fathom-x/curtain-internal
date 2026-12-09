//! `curtain doctor`: the settings Curtain cannot write as files. It reads them through the
//! GitHub CLI and prints the fix for each gap.
use crate::ci::{self, STATUS_CONTEXT, gh, gh_json};
use crate::config::{self, Repo, Require};
use crate::{generated, init, setup};
use anyhow::Result;
use serde_json::Value;

#[derive(Default)]
struct Findings {
    gaps: usize,
    unknown: usize,
}

impl Findings {
    fn ok(&mut self, what: &str) {
        println!("ok       {what}");
    }
    fn gap(&mut self, what: &str, fix: &str) {
        self.gaps += 1;
        println!("GAP      {what}\n         fix: {fix}");
    }
    fn unknown(&mut self, what: &str, why: &str) {
        self.unknown += 1;
        let why = why.lines().next().unwrap_or("");
        println!("unknown  {what} ({why})");
    }
}

pub fn run(repo: &Repo) -> Result<()> {
    let mut f = Findings::default();
    let c = &repo.config;

    // Files in this clone.
    match &c.curtain.version {
        Some(v) if c.curtain.sha256.is_empty() => f.gap(
            &format!("curtain {v} is pinned without checksums, so CI and agent sessions cannot install it"),
            "curtain pin",
        ),
        Some(v) => f.ok(&format!("curtain {v} is pinned with {} checksum(s)", c.curtain.sha256.len())),
        None => f.gap("no curtain release is pinned", "curtain pin"),
    }
    let stale: Vec<String> = init::generated_files(&repo.root, c)?
        .into_iter()
        .filter(|(p, text, _)| {
            std::fs::read_to_string(repo.root.join(p)).ok().as_deref() != Some(text.as_str())
        })
        .map(|(p, _, _)| p)
        .collect();
    if stale.is_empty() {
        f.ok("the generated files match curtain.toml");
    } else {
        f.gap(
            &format!("out of date: {}", stale.join(", ")),
            "curtain agents",
        );
    }
    let _ = generated::INSTALL_PATH;
    for tree in c.tree.values() {
        let dir = repo.tree_path(tree);
        if dir.join(".git").exists()
            && setup::hooks_installed(&dir)
            && setup::current_identity(repo, &dir).is_some()
        {
            f.ok(&format!("{}/ has its hooks and an identity", tree.path));
        } else {
            f.gap(
                &format!("{}/ is not set up in this clone", tree.path),
                "CURTAIN_IDENTITY=<name> curtain setup",
            );
        }
    }
    for (name, h) in c.humans() {
        for k in &h.signing_keys {
            if let Ok(crate::signing::KeySpec::Pgp(fpr)) = crate::signing::KeySpec::parse(k)
                && !repo
                    .root
                    .join(crate::signing::KeySpec::key_file(&fpr))
                    .is_file()
            {
                f.gap(
                    &format!("{name}'s PGP key {fpr} has no public key file"),
                    &format!(
                        "gpg --armor --export {fpr} > {}",
                        crate::signing::KeySpec::key_file(&fpr)
                    ),
                );
            }
        }
    }

    // The private repository on GitHub.
    let slug = match ci::private_slug(repo) {
        Ok(s) => s,
        Err(e) => {
            f.unknown("the private repository's GitHub settings", &e.to_string());
            return finish(f);
        }
    };
    if let Ok(info) = gh_json(&["api", &format!("repos/{slug}")])
        && info["private"] == false
    {
        println!(
            "note     {slug} is a public repository: its staging branches, pull requests and \
             curtain.toml are visible to everyone before review. The gate runs nothing from a \
             pull request and reads no secret, so a fork's pull request cannot reach the keys."
        );
        if c.rules.hide_private_repo {
            println!(
                "         its name is still refused in the public tree; to allow it, set \
                 hide_private_repo = false under [rules]"
            );
        }
        let mut envs = vec![&c.keys.staging_environment, &c.keys.publish_environment];
        envs.dedup();
        for env in envs {
            let policy = gh_json(&["api", &format!("repos/{slug}/environments/{env}")]);
            match policy {
                Ok(e) if e["deployment_branch_policy"].is_null() => f.gap(
                    &format!(
                        "the {env} environment lets any branch use its secrets, in a public repository"
                    ),
                    "limit its deployment branches to the default branch",
                ),
                Ok(_) => f.ok(&format!("the {env} environment is limited to chosen branches")),
                Err(_) => {}
            }
        }
    }
    let rulesets: Vec<Value> = match gh_json(&["api", &format!("repos/{slug}/rulesets")]) {
        Ok(Value::Array(list)) => list
            .iter()
            .filter_map(|r| r["id"].as_u64())
            .filter_map(|id| gh_json(&["api", &format!("repos/{slug}/rulesets/{id}")]).ok())
            .filter(|r| r["enforcement"] == "active" && r["target"] == "branch")
            .collect(),
        Ok(_) => vec![],
        Err(e) => {
            f.unknown(&format!("branch rulesets of {slug}"), &e.to_string());
            vec![]
        }
    };
    for tree in c.tree.values() {
        let branch = format!("{}{}", tree.prefix(), tree.trunk);
        let covering: Vec<&Value> = rulesets
            .iter()
            .filter(|r| {
                r.pointer("/conditions/ref_name/include")
                    .and_then(Value::as_array)
                    .is_some_and(|inc| {
                        inc.iter().filter_map(Value::as_str).any(|p| {
                            let p = p.trim_start_matches("refs/heads/");
                            globset::Glob::new(p)
                                .is_ok_and(|g| g.compile_matcher().is_match(&branch))
                        })
                    })
            })
            .collect();
        let has_rule = |kind: &str| {
            covering.iter().any(|r| {
                r["rules"]
                    .as_array()
                    .is_some_and(|rules| rules.iter().any(|x| x["type"] == kind))
            })
        };
        let requires_gate = covering.iter().any(|r| {
            r["rules"].as_array().is_some_and(|rules| {
                rules.iter().any(|x| {
                    x["type"] == "required_status_checks"
                        && x.pointer("/parameters/required_status_checks")
                            .and_then(Value::as_array)
                            .is_some_and(|l| l.iter().any(|s| s["context"] == STATUS_CONTEXT))
                })
            })
        });
        let settings = format!("https://github.com/{slug}/settings/rules");
        let targets = tree.ruleset_targets();
        let fix = format!(
            "{settings}: a branch ruleset targeting {} with \"Restrict updates\", \"Block force \
             pushes\" and \"Restrict deletions\", whose only bypass is \"Deploy keys\" (the land \
             and sync workflows push with one). It also keeps the merge button disabled",
            targets.join(", ")
        );
        // Every protected pattern should be a target of some ruleset that restricts updates.
        let restricting: Vec<String> = rulesets
            .iter()
            .filter(|r| {
                r["rules"]
                    .as_array()
                    .is_some_and(|x| x.iter().any(|y| y["type"] == "update"))
            })
            .filter_map(|r| {
                r.pointer("/conditions/ref_name/include")
                    .and_then(Value::as_array)
            })
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let missing: Vec<&String> = targets
            .iter()
            .filter(|t| !restricting.contains(t))
            .collect();
        if !missing.is_empty() && !restricting.is_empty() {
            f.gap(
                &format!(
                    "no ruleset restricting updates targets {}",
                    missing
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                &format!("{settings}: add them to the staging ruleset's targets"),
            );
        }
        // A topic branch must stay pushable.
        let topic = format!("{}{}", tree.prefix(), config::TOPIC_PROBE);
        let locked: Vec<&String> = restricting
            .iter()
            .filter(|p| {
                globset::Glob::new(p.trim_start_matches("refs/heads/"))
                    .is_ok_and(|g| g.compile_matcher().is_match(&topic))
            })
            .collect();
        if locked.is_empty() {
            f.ok(&format!(
                "topic branches under {} stay pushable",
                tree.prefix()
            ));
        } else {
            f.gap(
                &format!(
                    "the ruleset target {} also locks topic branches, so nobody can push work",
                    locked
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                &format!(
                    "{settings}: target the mainlines only ({}); `protected` under [tree] in \
                     curtain.toml lists them",
                    targets.join(", ")
                ),
            );
        }
        if has_rule("update") && has_rule("non_fast_forward") {
            f.ok(&format!(
                "{branch} is closed to direct updates and force pushes"
            ));
        } else {
            f.gap(
                &format!("anyone with write access can push to {branch}, around review"),
                &fix,
            );
        }
        let bypass: Vec<&Value> = covering
            .iter()
            .filter(|r| {
                r["rules"]
                    .as_array()
                    .is_some_and(|x| x.iter().any(|y| y["type"] == "update"))
            })
            .filter_map(|r| r["bypass_actors"].as_array())
            .flatten()
            .collect();
        if has_rule("update") {
            if bypass.iter().any(|a| a["actor_type"] == "DeployKey") {
                f.ok(&format!(
                    "deploy keys can move {branch} (the land and sync workflows)"
                ));
            } else {
                f.gap(
                    &format!("nothing can land on {branch}: its ruleset has no deploy-key bypass"),
                    &fix,
                );
            }
            let others: Vec<String> = bypass
                .iter()
                .filter(|a| a["actor_type"] != "DeployKey")
                .map(|a| a["actor_type"].as_str().unwrap_or("?").to_string())
                .collect();
            if !others.is_empty() {
                f.gap(
                    &format!("{branch} can also be moved by: {}", others.join(", ")),
                    "remove them from the ruleset's bypass list. To land by hand, add Repository \
                     admin to the bypass, push, then remove it again",
                );
            }
        }
        if requires_gate {
            f.ok(&format!("{branch} requires the {STATUS_CONTEXT} status"));
        } else {
            f.gap(
                &format!("{branch} does not require the {STATUS_CONTEXT} status"),
                &format!("{settings}: add \"Require status checks to pass\" with {STATUS_CONTEXT}"),
            );
        }
    }
    match gh(&[
        "api",
        &format!("repos/{slug}/actions/variables/CURTAIN_PUBLISH"),
        "--jq",
        ".value",
    ]) {
        Ok(v) if v == "true" => f.ok("publishing is on (CURTAIN_PUBLISH)"),
        _ => f.gap(
            "publishing is off: nothing that lands is pushed to the public repository",
            &format!("gh variable set CURTAIN_PUBLISH --body true --repo {slug}"),
        ),
    }
    let token = generated::TOKEN_SECRET;
    let releases = c.curtain.releases_repo();
    let releases_public = gh(&["api", &format!("repos/{releases}"), "--jq", ".private"])
        .is_ok_and(|v| v.trim() == "false");
    match gh(&[
        "api",
        &format!("repos/{slug}/actions/secrets/{token}"),
        "--jq",
        ".name",
    ]) {
        Ok(_) => f.ok(&format!(
            "{token} is stored for the workflows' install steps"
        )),
        Err(_) if releases_public => f.ok(&format!(
            "curtain releases come from {releases}, which is public: the workflows need no {token}"
        )),
        Err(e) if e.to_string().contains("404") => f.gap(
            &format!(
                "no {token} secret, and the workflows cannot download curtain from {releases} \
                 while it is private"
            ),
            &format!(
                "set [curtain] releases in {} to a public repository that publishes the same \
                 releases, or store a fine-grained token with read-only Contents on {releases} \
                 only: gh secret set {token} --repo {slug}",
                config::FILE
            ),
        ),
        Err(e) => f.unknown(&format!("the {token} secret"), &e.to_string()),
    }
    let (senv, ssecret) = (&c.keys.staging_environment, &c.keys.staging_secret);
    match gh(&["api", &format!("repos/{slug}/environments/{senv}/secrets/{ssecret}"), "--jq", ".name"]) {
        Ok(_) => f.ok(&format!("the staging key is stored as {ssecret} in the {senv} environment")),
        Err(e) if e.to_string().contains("404") => f.gap(
            &format!("the {senv} environment has no {ssecret} secret, so nothing can land"),
            &format!(
                "curtain admin makes it; or, with a key of your own: add its public half to \
                 {slug} as a deploy key with write access, \
                 gh secret set {ssecret} --env {senv} --repo {slug} < <private key file>, and \
                 limit the environment's deployment branches to the default branch \
                 (an existing secret under another name: curtain config set keys.staging_secret <NAME>)"
            ),
        ),
        Err(e) => f.unknown("the staging key secret", &e.to_string()),
    }
    match gh_json(&["api", &format!("repos/{slug}/keys")]) {
        Ok(Value::Array(keys)) if keys.iter().any(|k| k["read_only"] == false) => {
            f.ok(&format!("{slug} has a deploy key with write access"))
        }
        Ok(_) => f.gap(
            &format!("{slug} has no deploy key with write access for the land and sync workflows"),
            &format!("https://github.com/{slug}/settings/keys"),
        ),
        Err(e) => f.unknown(&format!("deploy keys of {slug}"), &e.to_string()),
    }
    let (penv, psecret) = (&c.keys.publish_environment, &c.keys.publish_secret);
    match gh(&["api", &format!("repos/{slug}/environments/{penv}/secrets/{psecret}"), "--jq", ".name"]) {
        Ok(_) => f.ok(&format!("the publish key is stored as {psecret} in the {penv} environment")),
        Err(e) if e.to_string().contains("404") => f.gap(
            &format!("the {penv} environment has no {psecret} secret"),
            &format!(
                "curtain admin makes it; or, with a second key of your own, separate from the \
                 staging one: add its public half to the public repository as a deploy key with \
                 write access, gh secret set {psecret} --env {penv} --repo {slug} < <private key \
                 file>, and limit the environment's deployment branches to the default branch \
                 (an existing secret under another name: curtain config set keys.publish_secret <NAME>)"
            ),
        ),
        Err(e) => f.unknown("the publish key secret", &e.to_string()),
    }

    // The public repositories.
    for tree in c.tree.values() {
        let Some(public) = ci::slug_of(&tree.upstream) else {
            f.unknown(
                &format!("{} is not on GitHub", tree.upstream),
                "v1 supports GitHub only",
            );
            continue;
        };
        match gh_json(&["api", &format!("repos/{public}/keys")]) {
            Ok(Value::Array(keys)) if keys.iter().any(|k| k["read_only"] == false) => {
                f.ok(&format!("{public} has a deploy key with write access"))
            }
            Ok(_) => f.gap(
                &format!("{public} has no deploy key with write access"),
                &format!("https://github.com/{public}/settings/keys"),
            ),
            Err(e) => f.unknown(&format!("deploy keys of {public}"), &e.to_string()),
        }
        if c.signing.require == Require::None && !c.any_keys() {
            continue;
        }
        // A signature GitHub does not show as Verified usually means the key is not
        // registered on the committer's account as a signing key.
        let listed: Vec<&str> = c
            .humans()
            .filter_map(|(_, h)| h.public.as_deref())
            .collect();
        let path = format!("repos/{public}/commits?sha={}&per_page=30", tree.trunk);
        match gh_json(&["api", &path]) {
            Ok(Value::Array(commits)) => {
                let unverified: Vec<String> = commits
                    .iter()
                    .filter(|x| {
                        let who = format!(
                            "{} <{}>",
                            x.pointer("/commit/committer/name")
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                            x.pointer("/commit/committer/email")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                        );
                        listed.contains(&who.as_str())
                            && x.pointer("/commit/verification/reason")
                                .and_then(Value::as_str)
                                != Some("unsigned")
                            && x.pointer("/commit/verification/verified")
                                != Some(&Value::Bool(true))
                    })
                    .filter_map(|x| x["sha"].as_str().map(|s| s[..10.min(s.len())].to_string()))
                    .collect();
                if unverified.is_empty() {
                    f.ok(&format!(
                        "signed commits on {public} {} show as Verified",
                        tree.trunk
                    ));
                } else {
                    f.gap(
                        &format!("GitHub does not show these signed commits as Verified: {}", unverified.join(", ")),
                        "register the key as a signing key on the committer's GitHub account (Settings, SSH and GPG keys)",
                    );
                }
            }
            Ok(_) => {}
            Err(e) => f.unknown(&format!("commits of {public}"), &e.to_string()),
        }
    }
    finish(f)
}

fn finish(f: Findings) -> Result<()> {
    println!(
        "\ncurtain doctor: {} gap(s), {} not checked ({})",
        f.gaps,
        f.unknown,
        config::FILE
    );
    if f.gaps > 0 {
        println!("`curtain admin` writes the GitHub settings above (it shows its plan first)");
        anyhow::bail!("{} setting(s) need attention", f.gaps);
    }
    Ok(())
}
