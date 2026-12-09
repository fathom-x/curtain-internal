//! End-to-end tests: the real binary against real git repositories on disk.
//!
//! Each test builds a small world: a bare "public" repository with one commit, a bare
//! "private" repository, and a clone of the private one that `curtain init` links.
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_curtain");
const ADA: &str = "Ada Lovelace <ada@acme.example>";
const TRAILERS: &str = "Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>\nClaude-Session: https://claude.ai/code/session_01AbCdEfGh";

struct World {
    tmp: tempfile::TempDir,
}

struct Out {
    ok: bool,
    text: String,
}

impl World {
    fn new() -> World {
        let w = World {
            tmp: tempfile::Builder::new().prefix("ct").tempdir().unwrap(),
        };
        w.sh(
            ".",
            r#"
            git config --global user.name "Ada Lovelace"
            git config --global user.email ada@acme.example
            git config --global init.defaultBranch main
            git config --global protocol.file.allow always
            git config --global advice.detachedHead false
            git init -q --bare widget.git
            git init -q --bare widget-internal.git
            git clone -q widget.git seed
            cd seed && echo hello > README.md && git add . && git commit -qm "Initial commit" && git push -q origin main
            cd .. && git clone -q widget-internal.git priv
            cd priv && echo notes > NOTES.md && git add . && git commit -qm "Notes" && git push -q origin main
            "#,
        )
        .assert_ok();
        w
    }

    /// The usual link: one person, Claude under `drop`.
    fn linked(extra: &str) -> World {
        let w = World::new();
        w.sh(
            "priv",
            &format!(
                r#"curtain init --public "$ROOT/widget.git" --trunk main --human "{ADA}" --agent claude=drop --yes {extra} &&
                   git add -A && git commit -qm "Link the public tree" && git push -q origin main &&
                   git -C public push -q origin internal/main"#
            ),
        )
        .assert_ok();
        w
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root().join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    fn sh(&self, dir: &str, script: &str) -> Out {
        let bin_dir = Path::new(BIN).parent().unwrap();
        let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap());
        let out = Command::new("sh")
            .arg("-c")
            // `resign` amends the last commit without moving its committer date.
            .arg(format!(
                "set -e\nresign() {{ GIT_COMMITTER_DATE=\"$(git log -1 --format=%aI)\" git commit -q --amend --no-edit \"$@\"; }}\n{script}"
            ))
            .current_dir(self.path(dir))
            .env("PATH", path)
            .env("ROOT", self.root())
            .env("HOME", self.root())
            .env("GIT_CONFIG_GLOBAL", self.path("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GNUPGHOME", self.path("gnupg"))
            .env_remove("CURTAIN_IDENTITY")
            .env_remove("GITHUB_OUTPUT")
            .env_remove("GITHUB_REPOSITORY")
            .output()
            .unwrap();
        Out {
            ok: out.status.success(),
            text: format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        }
    }

    /// Commits a file in the public tree on a fresh topic branch.
    fn topic(&self, name: &str, file: &str, content: &str, message: &str) -> Out {
        std::fs::write(self.path("msg"), message).unwrap();
        self.sh(
            "priv/public",
            &format!(
                r#"curtain start {name} && mkdir -p "$(dirname {file})" && printf '%s\n' '{content}' > {file} &&
                   git add -A && git commit -q -F "$ROOT/msg""#
            ),
        )
    }
}

impl Out {
    fn assert_ok(self) -> Out {
        assert!(self.ok, "expected success:\n{}", self.text);
        self
    }
    fn assert_fails(self, needle: &str) -> Out {
        assert!(!self.ok, "expected failure:\n{}", self.text);
        assert!(
            self.text.contains(needle),
            "expected {needle:?} in:\n{}",
            self.text
        );
        self
    }
    fn has(self, needle: &str) -> Out {
        assert!(
            self.text.contains(needle),
            "expected {needle:?} in:\n{}",
            self.text
        );
        self
    }
}

#[test]
fn init_links_a_private_repository_and_is_safe_to_rerun() {
    let w = World::new();
    w.sh(
        "priv",
        &format!(
            r#"curtain init --public "$ROOT/widget.git" --trunk main --human "{ADA}" --agent claude=drop --yes"#
        ),
    )
    .assert_ok()
    .has("+[tree.public]")
    .has("Nothing is committed and nothing is pushed.");
    for f in [
        "curtain.toml",
        "AGENTS.md",
        "CLAUDE.md",
        ".claude/settings.json",
        ".curtain/install.sh",
        ".github/workflows/curtain-gate.yml",
        ".github/workflows/curtain-land.yml",
        ".github/workflows/curtain-sync.yml",
        ".github/workflows/curtain-pr-check.yml",
        "public/README.md",
    ] {
        assert!(w.path("priv").join(f).exists(), "{f} was not written");
    }
    assert!(
        w.read("priv/.gitmodules")
            .contains("url = ../widget-internal")
    );
    assert!(w.read("priv/AGENTS.md").contains("CURTAIN_IDENTITY=ada"));
    // The tree is on the staging trunk, at the public trunk's head, with a fetch-only upstream.
    w.sh(
        "priv/public",
        r#"test "$(git symbolic-ref --short HEAD)" = internal/main
           test "$(git rev-parse HEAD)" = "$(git rev-parse upstream/main)"
           git remote get-url --push upstream | grep -q '^disabled://'
           test "$(git config user.email)" = ada@acme.example"#,
    )
    .assert_ok();
    // Nothing was committed or pushed.
    w.sh("priv", r#"test "$(git rev-list --count HEAD)" = 1 && test -z "$(git ls-remote origin 'refs/heads/internal/*')""#)
        .assert_ok();
    // A second run changes nothing; a third adds an agent and keeps a comment written by hand.
    let before = w.read("priv/curtain.toml");
    w.sh("priv", "curtain init --yes")
        .assert_ok()
        .has("curtain.toml: no change");
    assert_eq!(w.read("priv/curtain.toml"), before);
    std::fs::write(
        w.path("priv/curtain.toml"),
        before.replace("trunk = \"main\"", "trunk = \"main\" # ours"),
    )
    .unwrap();
    w.sh("priv", "curtain init --yes --agent cursor=keep")
        .assert_ok();
    let after = w.read("priv/curtain.toml");
    assert!(after.contains("trunk = \"main\" # ours") && after.contains("[contributors.cursor]"));
    assert!(w.path("priv/.cursor/rules/curtain.mdc").exists());
    assert!(w.read("priv/AGENTS.md").contains("cursor: kept as written"));
}

#[test]
fn init_sets_how_changes_land_and_when_sync_runs() {
    let w = World::new();
    w.sh(
        "priv",
        &format!(r#"curtain init --public "$ROOT/widget.git" --trunk main --human "{ADA}" --yes"#),
    )
    .assert_ok();
    // The defaults: an approving review, and a sync every ten minutes.
    let toml = w.read("priv/curtain.toml");
    assert!(toml.contains("approval = \"review\""), "{toml}");
    assert!(toml.contains("schedule = \"7-59/10 * * * *\""), "{toml}");
    assert!(
        w.read("priv/.github/workflows/curtain-sync.yml")
            .contains("cron: \"7-59/10 * * * *\"")
    );
    assert!(
        w.read("priv/.github/workflows/curtain-land.yml")
            .contains("approved by a review")
    );
    // A re-run changes them with flags, and the workflows follow.
    w.sh(
        "priv",
        "curtain init --yes --land-approval dispatch --sync-schedule manual",
    )
    .assert_ok();
    let toml = w.read("priv/curtain.toml");
    assert!(
        toml.contains("approval = \"dispatch\"") && toml.contains("schedule = \"manual\""),
        "{toml}"
    );
    let sync = w.read("priv/.github/workflows/curtain-sync.yml");
    assert!(
        !sync.contains("schedule:") && sync.contains("workflow_dispatch:"),
        "{sync}"
    );
    assert!(
        w.read("priv/.github/workflows/curtain-land.yml")
            .contains("admin or maintain")
    );
    // An expression that is not cron is refused before anything is written.
    w.sh("priv", "curtain init --yes --sync-schedule hourly")
        .assert_fails("five-field cron");
}

#[test]
fn init_protects_the_mainlines_and_names_them_for_the_ruleset() {
    let w = World::new();
    w.sh(
        "priv",
        &format!(
            r#"curtain init --public "$ROOT/widget.git" --trunk main --human "{ADA}" --release-lines '[0-9]+\.[0-9]+\.x' --yes"#
        ),
    )
    .assert_ok()
    .has("refs/heads/internal/main, refs/heads/internal/[0-9]*.x")
    .has("Leave the rest of internal/* out of it");
    assert!(
        w.read("priv/curtain.toml")
            .contains(r#"protected = ["main", "[0-9]*.x"]"#)
    );
    // Release lines default to semantic versions.
    let w = World::new();
    w.sh(
        "priv",
        &format!(r#"curtain init --public "$ROOT/widget.git" --human "{ADA}" --yes"#),
    )
    .assert_ok();
    let toml = w.read("priv/curtain.toml");
    assert!(
        toml.contains(r"release_lines = '[0-9]+\.[0-9]+\.x'")
            && toml.contains(r#"protected = ["dev", "[0-9]*.x"]"#),
        "{toml}"
    );
    // Without release lines the trunk alone is protected, and nothing extra is written.
    let w = World::new();
    w.sh(
        "priv",
        &format!(r#"curtain init --public "$ROOT/widget.git" --trunk main --release-lines '' --human "{ADA}" --yes"#),
    )
    .assert_ok()
    .has("targeting the staging mainlines (refs/heads/internal/main) that");
    assert!(!w.read("priv/curtain.toml").contains("protected"));
    // A pattern that would lock topic branches is refused.
    let w = World::new();
    w.sh(
        "priv",
        &format!(
            r#"curtain init --public "$ROOT/widget.git" --trunk main --human "{ADA}" --protected '*' --yes"#
        ),
    )
    .assert_fails("covers topic branches");
}

#[test]
fn init_lists_every_known_agent_with_all() {
    let w = World::new();
    w.sh(
        "priv",
        &format!(
            r#"curtain init --public "$ROOT/widget.git" --trunk main --human "{ADA}" --agent all=drop --yes"#
        ),
    )
    .assert_ok();
    let toml = w.read("priv/curtain.toml");
    for agent in ["claude", "copilot", "codex", "cursor", "gemini", "devin"] {
        assert!(
            toml.contains(&format!("[contributors.{agent}]")),
            "{agent}: {toml}"
        );
    }
    assert!(!toml.contains("[contributors.all]"), "{toml}");
}

#[test]
fn init_without_a_terminal_names_the_missing_flag() {
    let w = World::new();
    w.sh("priv", "curtain init </dev/null")
        .assert_fails("--public <url>");
    // The proposed person is whoever git commits as here; with nobody, the flag is named.
    w.sh(
        "priv",
        "curtain init --public \"$ROOT/widget.git\" --yes --dry-run",
    )
    .assert_ok()
    .has("+public = \"Ada Lovelace <ada@acme.example>\"");
    w.sh(
        "priv",
        "GIT_CONFIG_GLOBAL=/dev/null curtain init --public \"$ROOT/widget.git\" --yes",
    )
    .assert_fails("--human");
    w.sh(
        "priv",
        r#"curtain init --public "$ROOT/widget.git" --trunk main --human "Ada" --yes"#,
    )
    .assert_fails("Name <email>");
    w.sh(
        "priv",
        r#"curtain init --public "$ROOT/widget.git" --trunk main --human "A <a@b.c>" --agent housebot --yes"#,
    )
    .assert_fails("needs patterns");
    w.sh("priv", r#"curtain init --public "$ROOT/widget.git" --trunk main --human "A <a@b.c>" --agent claude=replace --yes"#)
        .assert_fails("--replacement-trailer");
    assert!(
        !w.path("priv/curtain.toml").exists(),
        "a refused init writes nothing"
    );
}

#[test]
fn init_from_public_creates_a_private_repository_around_it() {
    let w = World::new();
    w.sh(
        ".",
        &format!(r#"curtain init --from-public "$ROOT/widget.git" fresh --human "{ADA}" --yes"#),
    )
    .assert_ok()
    .has("Create the private repository on GitHub");
    assert!(w.read("fresh/.gitmodules").contains("url = ../fresh"));
    assert!(w.path("fresh/public/README.md").exists());
    assert!(w.path("fresh/AGENTS.md").exists());
}

#[test]
fn init_inside_a_public_clone_creates_the_private_repository_beside_it() {
    let w = World::new();
    w.sh(".", r#"git clone -q "$ROOT/widget.git" pub"#)
        .assert_ok();
    w.sh(
        "pub",
        &format!(r#"curtain init --private-url "$ROOT/widget-internal.git" --human "{ADA}" --yes"#),
    )
    .assert_ok();
    assert!(!w.path("pub/curtain.toml").exists());
    assert!(
        w.read("widget-internal/.gitmodules")
            .contains("url = ../widget-internal")
    );
    assert!(w.path("widget-internal/public/README.md").exists());
    w.sh(
        "widget-internal",
        r#"test "$(git remote get-url origin)" = "$ROOT/widget-internal.git" && test "$(git symbolic-ref --short HEAD)" = main"#,
    )
    .assert_ok();
    // Inside the public clone is refused.
    w.sh(
        "pub",
        &format!(r#"curtain init --from-public "$ROOT/widget.git" inner --human "{ADA}" --yes"#),
    )
    .assert_fails("beside the");
}

#[test]
fn the_commit_hook_applies_the_attribution_policy() {
    let w = World::linked("");
    w.topic(
        "fix-parser",
        "src/a.txt",
        "one",
        &format!("Fix the parser\n\nBody.\n\n{TRAILERS}\n"),
    )
    .assert_ok()
    .has("rewrote AI attribution");
    w.sh(
        "priv/public",
        r#"test "$(git log -1 --format=%B)" = "Fix the parser

Body.""#,
    )
    .assert_ok();
    w.sh("priv/public", "curtain check")
        .assert_ok()
        .has("1 unpublished commit(s)")
        .has("0 error(s)");
    // `git am` runs the same policy through applypatch-msg.
    w.sh(
        "priv/public",
        &format!(
            r#"git checkout -q internal/main && curtain start second && echo two > b.txt && git add b.txt &&
               git -c core.hooksPath=/dev/null commit -q -m "Second" -m "{TRAILERS}" &&
               git format-patch -q -1 -o "$ROOT/patches" && git reset -q --hard HEAD^ &&
               git am -q "$ROOT"/patches/*.patch && ! git log -1 --format=%B | grep -qi claude"#
        ),
    )
    .assert_ok();
}

#[test]
fn replace_and_keep_policies() {
    let w = World::linked("");
    w.sh(
        "priv",
        r#"curtain init --yes --agent claude=replace --agent codex=keep --replacement-trailer "Co-authored-by: AI <ai@acme.example>""#,
    )
    .assert_ok();
    let msg = "Fix\n\nCo-Authored-By: Claude <noreply@anthropic.com>\nCo-authored-by: Codex <codex@openai.com>\nCo-authored-by: Copilot <c@github.com>\n";
    w.topic("fix", "a.txt", "one", msg).assert_ok();
    w.sh(
        "priv/public",
        r#"test "$(git log -1 --format=%B)" = "Fix

Co-authored-by: Codex <codex@openai.com>
Co-authored-by: AI <ai@acme.example>""#,
    )
    .assert_ok();
    w.sh("priv/public", "curtain check").assert_ok();
}

#[test]
fn the_hooks_fail_closed() {
    let w = World::linked("");
    // A different curtain than the pinned one refuses to run.
    let pinned = w.read("priv/curtain.toml");
    std::fs::write(
        w.path("priv/curtain.toml"),
        pinned.replace(
            &format!("version = \"{}\"", env!("CARGO_PKG_VERSION")),
            "version = \"99.0.0\"",
        ),
    )
    .unwrap();
    w.sh(
        "priv/public",
        "echo x > x.txt && git add x.txt && git commit -qm X",
    )
    .assert_fails("this project pins curtain 99.0.0");
    std::fs::write(w.path("priv/curtain.toml"), pinned).unwrap();
    // No curtain at all: the shim refuses.
    w.sh("priv/public", "PATH=/usr/bin:/bin git commit -qm X")
        .assert_fails("not installed");
    w.sh("priv/public", "git commit -qm X").assert_ok();
}

#[test]
fn pushes_go_to_staging_branches_only() {
    let w = World::linked("");
    w.topic("fix", "a.txt", "one", "Fix").assert_ok();
    w.sh("priv/public", "git push upstream HEAD:refs/heads/main")
        .assert_fails("disabled");
    w.sh(
        "priv/public",
        "git push \"$ROOT/widget.git\" HEAD:refs/heads/main",
    )
    .assert_fails("refused. Push to origin");
    w.sh("priv/public", "git push origin HEAD:refs/heads/stray")
        .assert_fails("not a staging branch");
    w.sh("priv/public", "git push -q origin internal/fix")
        .assert_ok();
    w.sh(
        "priv",
        "git ls-remote origin refs/heads/internal/fix | grep -q internal/fix",
    )
    .assert_ok();
    w.sh(
        "seed",
        "git fetch -q origin && test -z \"$(git ls-remote origin refs/heads/internal/fix)\"",
    )
    .assert_ok();
}

#[test]
fn check_finds_what_must_not_be_published() {
    let w = World::linked("--alias ada=ada@home.example --private-name skunkworks");
    // Rule 5: private names, tracker numbers, private addresses in added lines.
    w.topic(
        "leaky",
        "notes.txt",
        "see widget-internal and #12, by ada@home.example; Skunkworks",
        "Add notes",
    )
    .assert_ok();
    w.sh("priv/public", "curtain check")
        .assert_fails("notes.txt:1: private name")
        .has("1 error(s)");
    w.sh("priv/public", "git push origin internal/leaky")
        .assert_fails("pre-push: refused");
    w.sh("priv/public", "curtain check --report").assert_ok();
    // Rule 4: the same in a message; a public tracker reference is fine.
    w.sh(
        "priv/public",
        r#"git checkout -q internal/main && curtain start msg && echo ok > ok.txt && git add ok.txt &&
           git commit -qm "Fix the thing (#407)" -m "As in acme/widget#3." && ! curtain check > "$ROOT/out" 2>&1; cat "$ROOT/out""#,
    )
    .assert_ok()
    .has("message line 1: tracker number")
    .has("1 error(s)");
    // Rule 6: agent files never go in the public tree; flagged paths warn.
    w.sh(
        "priv",
        r#"sed -i 's/^warn_paths = \[\]/warn_paths = ["docs\/**"]/' curtain.toml
           cd public && git checkout -q internal/main && curtain start paths && mkdir docs && echo plan > docs/plan.md &&
           echo rules > CLAUDE.md && git add -f . && git commit -qm "Add docs" && ! curtain check > "$ROOT/out" 2>&1; cat "$ROOT/out""#,
    )
    .assert_ok()
    .has("touches CLAUDE.md")
    .has("WARN")
    .has("adds docs/plan.md");
    // Rules 1 to 3: an agent author, a private address, a foreign committer, a moved date.
    w.sh(
        "priv/public",
        r#"git checkout -q internal/main && curtain start who
           echo 1 > 1 && git add 1 && git commit -qm One --author "Claude <noreply@anthropic.com>"
           echo 2 > 2 && git add 2 && git commit -qm Two --author "Ada Lovelace <ada@home.example>"
           echo 3 > 3 && git add 3 && GIT_COMMITTER_NAME=Bob GIT_COMMITTER_EMAIL=bob@x.example git commit -qm Three
           echo 4 > 4 && git add 4 && GIT_COMMITTER_DATE="2001-01-01T00:00:00Z" git commit -qm Four
           echo 5 > 5 && git add 5 && git commit -qm Five --author "Grace Hopper <grace@navy.example>"
           ! curtain check > "$ROOT/out" 2>&1; cat "$ROOT/out""#,
    )
    .assert_ok()
    .has("is the agent claude")
    .has("is ada's private address")
    .has("is neither the author nor GitHub")
    .has("committer date")
    .has("outside author \"Grace Hopper <grace@navy.example>\"")
    .has("5 unpublished commit(s)");
    w.sh("priv/public", "curtain check --identity-only")
        .assert_fails("error(s)");
}

#[test]
fn start_refuses_a_branch_named_after_its_writer() {
    let w = World::linked("");
    w.sh("priv/public", "curtain start claude/fix-parser")
        .assert_fails("names \"claude\"");
    w.sh("priv/public", "curtain start ada/fix-parser")
        .assert_fails("names \"ada\"");
    w.sh("priv/public", "curtain start main")
        .assert_fails("mainline");
    w.sh("priv", "curtain start fix-parser && test \"$(git -C public symbolic-ref --short HEAD)\" = internal/fix-parser")
        .assert_ok();
}

#[test]
fn an_earlier_public_prefix_is_kept_and_named_when_it_goes_missing() {
    let w = World::new();
    w.sh(
        "priv",
        &format!(
            r#"curtain init --public "$ROOT/widget.git" --trunk main --human "{ADA}" --agent claude=drop --staging-prefix public/ --yes &&
               grep -q 'staging_prefix = "public/"' curtain.toml &&
               git add -A && git commit -qm "Link the public tree" && git push -q origin main &&
               git -C public push -q origin public/main &&
               curtain start fix && test "$(git -C public symbolic-ref --short HEAD)" = public/fix"#
        ),
    )
    .assert_ok();
    // A curtain.toml that never named its prefix now means internal/.
    w.sh(
        "priv",
        r#"sed -i.bak '/^staging_prefix/d' curtain.toml && rm curtain.toml.bak && curtain setup"#,
    )
    .assert_ok()
    .has("has no internal/main but has public/main")
    .has("staging_prefix = \"public/\"");
}

#[test]
fn setup_needs_an_identity_and_installs_hooks_in_a_fresh_clone() {
    let w = World::linked("--human 'grace=Grace Hopper <grace@acme.example>'");
    w.sh(".", "git clone -q widget-internal.git second")
        .assert_ok();
    w.sh("second", "curtain setup")
        .assert_fails("set CURTAIN_IDENTITY to one of: ada, grace");
    // The hooks are in place even though no identity could be set.
    w.sh(
        "second/public",
        "test -x \"$(git rev-parse --git-path hooks)/commit-msg\"",
    )
    .assert_ok();
    w.sh("second", "CURTAIN_IDENTITY=nobody curtain setup")
        .assert_fails("is not a person listed");
    w.sh("second", "CURTAIN_IDENTITY=grace curtain setup")
        .assert_ok()
        .has("Grace Hopper <grace@acme.example>");
    w.sh(
        "second/public",
        r#"test "$(git config user.email)" = grace@acme.example
           test "$(git rev-parse HEAD)" = "$(git rev-parse upstream/main)"
           test -f AGENTS.md && test -z "$(git status --porcelain)"
           test "$(git config remote.origin.fetch)" = '+refs/heads/internal/*:refs/remotes/origin/internal/*'"#,
    )
    .assert_ok();
    w.sh("second", "curtain setup && curtain status --offline")
        .assert_ok()
        .has("identity  grace")
        .has("hooks     installed");
}

#[test]
fn sync_publishes_mirrors_and_moves_the_pointer() {
    let w = World::linked("");
    w.sh("priv", "curtain sync plan").assert_ok().has("same");
    // Alone and without a terminal, sync only shows the plan.
    w.sh("priv", "curtain sync </dev/null")
        .assert_ok()
        .has("same");
    // A reviewed change lands on the staging trunk (what the land workflow does).
    w.topic("feature", "f.txt", "feature", "Add the feature")
        .assert_ok();
    w.sh("priv/public", "git push -q origin internal/feature && git push -q --no-verify origin internal/feature:internal/main")
        .assert_ok();
    w.sh(
        "priv",
        "GITHUB_OUTPUT=\"$ROOT/gh-out\" curtain sync plan && cat \"$ROOT/gh-out\"",
    )
    .assert_ok()
    .has("publish")
    .has("publish=true");
    w.sh("priv", "curtain sync publish")
        .assert_ok()
        .has("published: main");
    w.sh("seed", "git pull -q origin main && test -f f.txt && git log -1 --format=%s | grep -q 'Add the feature'").assert_ok();
    // An outside contribution merged publicly comes back, and the pointer follows.
    w.sh(
        "seed",
        r#"echo outside > o.txt && git add o.txt && git -c user.name=Grace -c user.email=grace@navy.example commit -qm "Outside fix" && git push -q origin main"#,
    )
    .assert_ok();
    w.sh("priv", "curtain sync mirror --pointer")
        .assert_ok()
        .has("mirrored: internal/main")
        .has("pointer: public");
    w.sh(
        "priv",
        r#"test "$(git ls-remote origin refs/heads/internal/main | cut -f1)" = "$(git -C "$ROOT/seed" rev-parse HEAD)"
           test "$(git ls-tree HEAD public | awk '{print $3}')" = "$(git -C "$ROOT/seed" rev-parse HEAD)"
           git log -1 --format=%s | grep -q 'pointer to'
           test "$(git rev-parse HEAD)" = "$(git ls-remote origin refs/heads/main | cut -f1)""#,
    )
    .assert_ok();
    w.sh("priv", "curtain sync plan").assert_ok().has("same");
    // A commit that went around review is caught again before the push.
    w.sh(
        "priv/public",
        r#"git checkout -q --detach origin/internal/main && echo "see #99" > leak.txt && git add leak.txt && git commit -qm Leak &&
           git push -q --no-verify origin HEAD:internal/main"#,
    )
    .assert_ok();
    w.sh("priv", "curtain sync publish")
        .assert_fails("is not published");
    w.sh(
        "seed",
        "git fetch -q origin && test \"$(git rev-parse origin/main)\" = \"$(git rev-parse HEAD)\"",
    )
    .assert_ok();
    // Diverged histories are an error, never a force push.
    w.sh(
        "seed",
        "echo d > d.txt && git add d.txt && git commit -qm Diverge && git push -q origin main",
    )
    .assert_ok();
    w.sh("priv", "curtain sync plan").assert_fails("diverged");
}

#[test]
fn a_hand_moved_pointer_must_name_a_landed_commit() {
    let w = World::linked("");
    w.topic("feature", "f.txt", "feature", "Add the feature")
        .assert_ok();
    w.sh("priv/public", "git push -q origin internal/feature")
        .assert_ok();
    w.sh(
        "priv",
        "git add public && git commit -qm 'Move the pointer' && curtain check --pointer HEAD^",
    )
    .assert_fails("not on a staging trunk");
    w.sh(
        "priv/public",
        "git push -q --no-verify origin internal/feature:internal/main && git fetch -q origin",
    )
    .assert_ok();
    w.sh("priv", "curtain check --pointer HEAD^")
        .assert_ok()
        .has("1 unpublished commit(s)");
}

fn gpg_available() -> bool {
    Command::new("gpg")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A world where Ada has a PGP key, listed in curtain.toml, and releases must be signed.
fn signed_world() -> Option<(World, String)> {
    signed_world_with("--trunk main", "main")
}

fn signed_world_with(branches: &str, trunk: &str) -> Option<(World, String)> {
    if !gpg_available() {
        eprintln!("skipping: gpg is not installed");
        return None;
    }
    let w = World::new();
    let fpr = w
        .sh(
            ".",
            &format!(
                r#"mkdir -m 700 gnupg
                   gpg --batch --quiet --passphrase '' --quick-generate-key "{ADA}" ed25519 sign never 2>/dev/null
                   gpg --batch --with-colons --list-keys ada@acme.example 2>/dev/null | awk -F: '/^fpr:/ {{print $10; exit}}'"#
            ),
        )
        .assert_ok()
        .text
        .trim()
        .to_string();
    assert_eq!(fpr.len(), 40, "{fpr}");
    w.sh(
        "priv",
        &format!(
            r#"curtain init --public "$ROOT/widget.git" {branches} --human "{ADA}" --agent claude=drop --signing-key ada=pgp:{fpr} --sign-releases yes --yes &&
               git add -A && git commit -qm "Link the public tree" && git push -q origin main &&
               git -C public push -q origin internal/{trunk}"#
        ),
    )
    .assert_ok();
    Some((w, fpr))
}

#[test]
fn verify_wants_a_listed_persons_signature_on_the_release_commit() {
    let Some((w, fpr)) = signed_world() else {
        return;
    };
    assert!(
        w.read("priv/curtain.toml")
            .contains("require = \"releases\"")
    );
    assert!(w.path(&format!("priv/.curtain/keys/{fpr}.asc")).exists());
    w.sh(
        "priv/public",
        &format!("test \"$(git config user.signingkey)\" = {fpr}"),
    )
    .assert_ok();
    // An unsigned commit is fine for a topic branch, and no release.
    w.topic("release", "v.txt", "1.0", "Release 1.0")
        .assert_ok();
    w.sh("priv/public", "curtain check").assert_ok();
    w.sh("priv", "curtain verify HEAD")
        .assert_fails("is not signed");
    w.sh("priv/public", "curtain check --require-head-signature")
        .assert_fails("must be signed by a listed person's key");
    // Signed by Ada: passes, and a tag resolves to its commit.
    w.sh(
        "priv/public",
        "resign -S && git tag v1.0 && curtain check --require-head-signature",
    )
    .assert_ok();
    w.sh("priv", "curtain verify v1.0")
        .assert_ok()
        .has("is signed by ada");
    // Signed by a key nobody listed: an error in check, and no release.
    w.sh(
        "priv/public",
        r#"gpg --batch --quiet --passphrase '' --quick-generate-key "Mallory <m@evil.example>" ed25519 sign never 2>/dev/null
           echo 2 > v.txt && git add v.txt && git commit -q -Sm@evil.example -m "Release 2.0"
           ! curtain check > "$ROOT/out" 2>&1; cat "$ROOT/out"; ! curtain verify HEAD"#,
    )
    .assert_ok()
    .has("key that is not listed");
}

#[test]
fn a_change_to_the_key_list_must_be_signed_by_a_listed_key() {
    let Some((w, _)) = signed_world() else { return };
    w.sh(
        "priv/public",
        "git commit -q --allow-empty -S -m 'Release' ",
    )
    .assert_ok();
    w.sh("priv", "curtain verify HEAD").assert_ok();
    // Mallory adds her own key in an unsigned commit: every release is refused from then on.
    w.sh(
        "priv",
        r#"gpg --batch --quiet --passphrase '' --quick-generate-key "Mallory <m@evil.example>" ed25519 sign never 2>/dev/null
           M=$(gpg --batch --with-colons --list-keys m@evil.example | awk -F: '/^fpr:/ {print $10; exit}')
           curtain init --yes --human "mallory=Mallory <m@evil.example>" --signing-key mallory=pgp:$M >/dev/null
           git add -A && git commit -qm "Add a key"
           ! curtain check --keys HEAD^ > "$ROOT/out" 2>&1; cat "$ROOT/out"; ! curtain verify HEAD 2>> "$ROOT/out2"; cat "$ROOT/out2""#,
    )
    .assert_ok()
    .has("changes the signing keys and is not signed")
    .has("cannot be trusted");
    // The same change signed by Ada, whose key was listed before it, is accepted.
    w.sh(
        "priv",
        "resign -Sada@acme.example && curtain check --keys HEAD^ && curtain verify HEAD",
    )
    .assert_ok()
    .has("0 error(s)");
    // Signed by the key it adds: not accepted.
    w.sh(
        "priv",
        "resign -Sm@evil.example && ! curtain check --keys HEAD^",
    )
    .assert_ok();
}

#[test]
fn an_agent_key_never_stands_for_a_person() {
    let Some((w, _)) = signed_world() else { return };
    w.sh(
        "priv",
        r#"gpg --batch --quiet --passphrase '' --quick-generate-key "Claude <claude@acme.example>" ed25519 sign never 2>/dev/null
           C=$(gpg --batch --with-colons --list-keys claude@acme.example | awk -F: '/^fpr:/ {print $10; exit}')
           curtain init --yes --signing-key claude=pgp:$C >/dev/null
           git add -A && git commit -q -Sada@acme.example -m "List the agent's key""#,
    )
    .assert_ok();
    // Under `drop`, the agent's signature would publish what the policy removes.
    w.topic("signed-by-agent", "a.txt", "a", "Add a")
        .assert_ok();
    w.sh(
        "priv/public",
        "resign -Sclaude@acme.example && ! curtain check > \"$ROOT/out\" 2>&1; cat \"$ROOT/out\"",
    )
    .assert_ok()
    .has("signed with the agent claude's key");
    w.sh("priv", "curtain verify HEAD")
        .assert_fails("signed by the agent claude");
    // Under `keep` it is provenance, and still no person's approval.
    w.sh(
        "priv",
        "curtain init --yes --agent claude=keep >/dev/null && curtain check --tree public",
    )
    .assert_ok();
    w.sh("priv/public", "curtain check --require-head-signature")
        .assert_fails("must be signed by a listed person's key");
}

#[test]
fn ssh_keys_work_like_pgp_keys() {
    if !Command::new("ssh-keygen").arg("-?").output().is_ok() {
        eprintln!("skipping: ssh-keygen is not installed");
        return;
    }
    let w = World::new();
    // The wizard proposes the key git already signs with, and signed releases with it.
    w.sh(
        "priv",
        &format!(
            r#"ssh-keygen -q -t ed25519 -N '' -C ada -f "$ROOT/id_ada" && ssh-keygen -q -t ed25519 -N '' -C mallory -f "$ROOT/id_mallory"
               git config --global gpg.format ssh && git config --global user.signingkey "$ROOT/id_ada.pub"
               curtain init --public "$ROOT/widget.git" --trunk main --human "{ADA}" --yes &&
               git add -A && git commit -qm "Link the public tree" && git push -q origin main &&
               git -C public push -q origin internal/main"#
        ),
    )
    .assert_ok();
    let config = w.read("priv/curtain.toml");
    assert!(
        config.contains("signing_keys = [\"ssh-ed25519 AAAA")
            && config.contains("require = \"releases\""),
        "{config}"
    );
    w.topic("release", "v.txt", "1.0", "Release 1.0")
        .assert_ok();
    w.sh("priv", "curtain verify HEAD")
        .assert_fails("is not signed");
    w.sh(
        "priv/public",
        "resign -S && curtain check --require-head-signature",
    )
    .assert_ok();
    w.sh("priv", "curtain verify HEAD")
        .assert_ok()
        .has("is signed by ada");
    w.sh(
        "priv/public",
        r#"git -c user.signingkey="$ROOT/id_mallory.pub" commit -q --allow-empty -S -m "Release 2.0"
           ! curtain check > "$ROOT/out" 2>&1; cat "$ROOT/out"; ! curtain verify HEAD"#,
    )
    .assert_ok()
    .has("signed with an SSH key that is not listed");
}

#[test]
fn the_installer_runs_only_the_pinned_release_with_the_recorded_checksum() {
    let w = World::linked("");
    let version = env!("CARGO_PKG_VERSION");
    // A release directory laid out like the GitHub release, served from disk.
    w.sh(
        ".",
        &format!(
            r#"mkdir -p rel/v{version} && cd rel/v{version}
               for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin aarch64-apple-darwin; do cp "{BIN}" curtain-$t; done
               (sha256sum curtain-* 2>/dev/null || shasum -a 256 curtain-*) > SHA256SUMS"#
        ),
    )
    .assert_ok();
    let clean =
        "env -i HOME=\"$ROOT/home\" PATH=/usr/bin:/bin CURTAIN_RELEASE_URL=\"file://$ROOT/rel\"";
    // Without a recorded checksum nothing is downloaded.
    w.sh("priv", &format!("{clean} sh .curtain/install.sh"))
        .assert_fails("records no SHA-256");
    w.sh(
        "priv",
        "CURTAIN_RELEASE_URL=\"file://$ROOT/rel\" curtain pin",
    )
    .assert_ok()
    .has("4 checksum(s)");
    assert!(w.read("priv/curtain.toml").contains("[curtain.sha256]"));
    w.sh("priv", &format!("{clean} sh .curtain/install.sh --version"))
        .assert_ok()
        .has(&format!("curtain {version}"));
    assert!(w.path("home/.local/bin/curtain").exists());
    // The hooks find it there even when it is not on PATH.
    w.sh(
        "priv/public",
        "echo x > x && git add x && HOME=\"$ROOT/home\" PATH=/usr/bin:/bin git commit -qm X",
    )
    .assert_ok();
    // A release that does not match the recorded checksum is never run.
    w.sh(
        "priv",
        &format!(r#"rm -rf "$ROOT/home" && for f in "$ROOT"/rel/v{version}/curtain-*; do echo tampered >> "$f"; done
                    ! {clean} sh .curtain/install.sh --version 2> "$ROOT/out"; cat "$ROOT/out"; test ! -e "$ROOT/home/.local/bin/curtain""#),
    )
    .assert_ok()
    .has("refused");
}

#[test]
fn the_installer_and_pin_download_from_the_configured_releases_repository() {
    let w = World::linked("");
    let version = env!("CARGO_PKG_VERSION");
    // A stand-in `gh` that logs its arguments and serves the release from disk.
    w.sh(
        ".",
        &format!(
            r#"mkdir -p rel bin
               for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin aarch64-apple-darwin; do cp "{BIN}" rel/curtain-$t; done
               (cd rel && (sha256sum curtain-* 2>/dev/null || shasum -a 256 curtain-*) > SHA256SUMS)
               cat > bin/gh <<EOF
#!/bin/sh
echo "\$*" >> "$ROOT/gh.log"
while [ \$# -gt 0 ]; do
  case "\$1" in --pattern) p=\$2; shift ;; --output) o=\$2; shift ;; esac
  shift
done
if [ "\$o" = - ]; then cat "$ROOT/rel/\$p"; else cp "$ROOT/rel/\$p" "\$o"; fi
EOF
               chmod +x bin/gh"#
        ),
    )
    .assert_ok();
    w.sh(
        "priv",
        r#"awk '{ print } $0 == "[curtain]" { print "releases = \"https://github.com/acme/curtain-mirror\"" }' curtain.toml > c && mv c curtain.toml
           grep -q '^releases = ' curtain.toml"#,
    )
    .assert_ok();
    w.sh("priv", "PATH=\"$ROOT/bin:$PATH\" curtain pin")
        .assert_ok()
        .has("4 checksum(s)");
    w.sh(
        "priv",
        "env -i HOME=\"$ROOT/home\" PATH=\"$ROOT/bin:/usr/bin:/bin\" sh .curtain/install.sh --version",
    )
    .assert_ok()
    .has(&format!("curtain {version}"));
    let log = w.read("gh.log");
    assert_eq!(
        log.matches("--repo acme/curtain-mirror").count(),
        2,
        "{log}"
    );
}

#[test]
fn update_records_the_releases_repository_pins_installs_and_regenerates() {
    let w = World::linked("");
    let version = env!("CARGO_PKG_VERSION");
    // A stand-in `gh` that answers the latest-release lookup and serves the release from disk.
    w.sh(
        ".",
        &format!(
            r#"mkdir -p rel bin
               for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin aarch64-apple-darwin; do cp "{BIN}" rel/curtain-$t; done
               (cd rel && (sha256sum curtain-* 2>/dev/null || shasum -a 256 curtain-*) > SHA256SUMS)
               cat > bin/gh <<EOF
#!/bin/sh
echo "\$*" >> "$ROOT/gh.log"
if [ "\$1" = api ]; then echo v{version}; exit 0; fi
while [ \$# -gt 0 ]; do
  case "\$1" in --pattern) p=\$2; shift ;; --output) o=\$2; shift ;; esac
  shift
done
if [ "\$o" = - ]; then cat "$ROOT/rel/\$p"; else cp "$ROOT/rel/\$p" "\$o"; fi
EOF
               chmod +x bin/gh"#
        ),
    )
    .assert_ok();
    // A bad repository name changes nothing.
    w.sh(
        "priv",
        "PATH=\"$ROOT/bin:$PATH\" curtain update --from acme",
    )
    .assert_fails("owner/name");
    // Stale generated files, as an older release wrote them.
    w.sh(
        "priv",
        "echo stale > .curtain/install.sh && echo stale > .github/workflows/curtain-gate.yml",
    )
    .assert_ok();
    w.sh(
        "priv",
        &format!(
            "HOME=\"$ROOT/home\" PATH=\"$ROOT/bin:/usr/bin:/bin\" \"{BIN}\" update --from https://github.com/acme/curtain-mirror"
        ),
    )
    .assert_ok()
    .has(&format!("pins {version} from acme/curtain-mirror, with 4 checksum(s)"));
    let conf = w.read("priv/curtain.toml");
    assert!(
        conf.contains("releases = \"acme/curtain-mirror\""),
        "{conf}"
    );
    assert!(conf.contains(&format!("version = \"{version}\"")), "{conf}");
    assert!(w.path("home/.local/bin/curtain").exists());
    assert!(w.read("priv/.curtain/install.sh").contains("releases"));
    assert!(
        w.read("priv/.github/workflows/curtain-gate.yml")
            .contains("name: Curtain gate")
    );
    let log = w.read("gh.log");
    assert!(
        log.contains("api repos/acme/curtain-mirror/releases/latest"),
        "{log}"
    );
    assert_eq!(log.matches("release download").count(), 2, "{log}");
    // A release whose checksums cannot be read leaves the config alone.
    w.sh(
        "priv",
        "cp curtain.toml before && ! CURTAIN_RELEASE_URL=\"file://$ROOT/none\" curtain update 9.9.9 2> \"$ROOT/out\"; cat \"$ROOT/out\"; cmp curtain.toml before",
    )
    .assert_ok()
    .has("is unchanged");
}

#[test]
fn config_set_changes_one_setting_checks_it_and_refreshes_the_header() {
    let w = World::linked("");
    // An older header is replaced by the current one on the next change.
    w.sh(
        "priv",
        r##"awk 'NR == 1 { print "# Curtain: an old header"; print "#   curtain agents   regenerate the agent files after an edit by hand" } { print }' curtain.toml > c && mv c curtain.toml"##,
    )
    .assert_ok();
    w.sh("priv", "curtain config set rules.dates_match false")
        .assert_ok()
        .has("set rules.dates_match");
    let conf = w.read("priv/curtain.toml");
    assert!(conf.starts_with("# Curtain:"), "{conf}");
    assert!(conf.contains("do not edit it by hand"), "{conf}");
    assert!(!conf.contains("after an edit by hand"), "{conf}");
    assert_eq!(conf.matches("# Curtain:").count(), 1, "{conf}");
    w.sh("priv", "curtain config get rules.dates_match")
        .assert_ok()
        .has("false");
    w.sh("priv", "curtain config set curtain.releases fathom-x/curtain-internal && curtain config get curtain.releases")
        .assert_ok()
        .has("fathom-x/curtain-internal");
    // Unknown keys, managed keys and values of the wrong type change nothing.
    w.sh(
        "priv",
        r#"cp curtain.toml before
           ! curtain config set rules.dates_matchx false 2>> "$ROOT/out"
           ! curtain config set curtain.version 9.9.9 2>> "$ROOT/out"
           ! curtain config set rules.dates_match maybe 2>> "$ROOT/out"
           cat "$ROOT/out"; cmp curtain.toml before"#,
    )
    .assert_ok()
    .has("not a curtain setting")
    .has("curtain update")
    .has("not changed");
    w.sh(
        "priv",
        "curtain config unset rules.dates_match && ! curtain config get rules.dates_match",
    )
    .assert_ok();
}

#[test]
fn tag_mirrors_the_public_trunk_and_tags_it_through_the_api() {
    let w = World::linked("");
    w.sh(
        ".",
        r#"mkdir -p bin && cat > bin/gh <<EOF
#!/bin/sh
echo "\$*" >> "$ROOT/gh.log"
EOF
           chmod +x bin/gh"#,
    )
    .assert_ok();
    // A change merged publicly first: the staging trunk is behind.
    w.sh(
        "seed",
        r#"echo fix > fix.txt && git add fix.txt && git commit -qm "Public fix" && git push -q origin main"#,
    )
    .assert_ok();
    let env = "GITHUB_REPOSITORY=acme/widget-internal PATH=\"$ROOT/bin:$PATH\"";
    w.sh("priv", &format!("{env} curtain tag nope"))
        .assert_fails("not a version");
    w.sh("priv", &format!("{env} curtain tag 1.0.0 --dry-run"))
        .assert_ok()
        .has("would fast-forward internal/main")
        .has("would tag v1.0.0");
    w.sh(
        "priv",
        r#"test "$(git ls-remote origin refs/heads/internal/main | cut -f1)" != "$(git -C "$ROOT/seed" rev-parse HEAD)" && test ! -e "$ROOT/gh.log""#,
    )
    .assert_ok();
    w.sh("priv", &format!("{env} curtain tag 1.0.0"))
        .assert_ok()
        .has("mirrored: internal/main")
        .has("tagged v1.0.0");
    w.sh(
        "priv",
        r#"head=$(git -C "$ROOT/seed" rev-parse HEAD)
           test "$(git ls-remote origin refs/heads/internal/main | cut -f1)" = "$head"
           grep -q "api repos/acme/widget-internal/git/refs -f ref=refs/tags/v1.0.0 -f sha=$head" "$ROOT/gh.log""#,
    )
    .assert_ok();
    // A tag that exists is never moved.
    w.sh(
        "seed",
        r#"git push -q "$ROOT/widget-internal.git" HEAD:refs/tags/v2.0.0"#,
    )
    .assert_ok();
    w.sh("priv", &format!("{env} curtain tag v2.0.0"))
        .assert_fails("already has v2.0.0");
}

#[test]
fn an_empty_public_repository_starts_with_an_empty_first_commit() {
    let w = World::new();
    w.sh(".", "git init -q --bare empty.git").assert_ok();
    w.sh(
        "priv",
        &format!(r#"curtain init --public "$ROOT/empty.git" --human "{ADA}" --yes"#),
    )
    .assert_ok()
    .has("starts with an empty first commit");
    w.sh(
        "priv",
        r#"test "$(git -C public symbolic-ref --short HEAD)" = internal/dev
           test "$(git -C public log --format='%an <%ae> %s')" = "Ada Lovelace <ada@acme.example> Initial commit"
           git add -A && git commit -qm Link && git push -q origin main && git -C public push -q origin internal/dev
           cd public && curtain start first && echo hi > README.md && git add . && git commit -qm "Add the README" &&
           curtain check && git push -q origin internal/first && git push -q --no-verify origin internal/first:internal/dev
           cd .. && curtain sync publish && test "$(git ls-remote "$ROOT/empty.git" refs/heads/dev | cut -f1)" = "$(git -C public rev-parse HEAD)""#,
    )
    .assert_ok()
    .has("published: dev");
}

#[test]
fn init_stages_on_a_dev_trunk_that_feeds_the_release_branch() {
    let w = World::new();
    w.sh(
        "priv",
        &format!(r#"curtain init --public "$ROOT/widget.git" --human "{ADA}" --yes"#),
    )
    .assert_ok()
    .has("the first sync creates dev")
    .has("protect main");
    let toml = w.read("priv/curtain.toml");
    assert!(toml.contains("trunk = \"dev\"") && toml.contains("release_pointer = \"main\""));
    // The new trunk starts at the public release branch.
    w.sh(
        "priv/public",
        r#"test "$(git symbolic-ref --short HEAD)" = internal/dev
           test "$(git rev-parse HEAD)" = "$(git rev-parse upstream/main)""#,
    )
    .assert_ok();
    // One branch cannot be both.
    let w = World::new();
    w.sh(
        "priv",
        &format!(
            r#"curtain init --public "$ROOT/widget.git" --human "{ADA}" --trunk main --release-pointer main --yes"#
        ),
    )
    .assert_fails("must differ");
}

#[test]
fn release_moves_main_to_a_signed_published_commit_of_dev() {
    let Some((w, _)) = signed_world_with("--trunk dev --release-pointer main", "dev") else {
        return;
    };
    // A signed change lands on internal/dev and is published to dev.
    w.topic("feature", "f.txt", "1", "Add a feature")
        .assert_ok();
    w.sh(
        "priv/public",
        r#"resign -S && git push -q --no-verify origin HEAD:internal/dev && git tag -s -m v1.0 v1.0
           cd .. && curtain sync publish"#,
    )
    .assert_ok()
    .has("published: dev");
    // Not yet published: refused. Unsigned: refused.
    w.sh(
        "priv/public",
        r#"echo 2 > f.txt && git commit -qam "Unpublished" && ! curtain release HEAD > "$ROOT/out" 2>&1; cat "$ROOT/out""#,
    )
    .assert_ok()
    .has("is not signed");
    w.sh(
        "priv/public",
        r#"resign -S && ! curtain release HEAD > "$ROOT/out" 2>&1; cat "$ROOT/out""#,
    )
    .assert_ok()
    .has("is not on the public dev");
    // The published, signed tag: main and the tag move.
    w.sh("priv", "curtain release v1.0 --dry-run")
        .assert_ok()
        .has("would move main");
    w.sh("priv", "curtain release v1.0")
        .assert_ok()
        .has("released: main");
    w.sh(
        "priv/public",
        r#"test "$(git ls-remote "$ROOT/widget.git" refs/heads/main | cut -f1)" = "$(git rev-parse v1.0^{commit})"
           git ls-remote "$ROOT/widget.git" refs/tags/v1.0 | grep -q v1.0"#,
    )
    .assert_ok();
    w.sh("priv", "curtain release v1.0")
        .assert_ok()
        .has("already");
}

/// A stand-in `gh` that answers as a fresh pair of repositories would and logs every call,
/// and a stand-in `ssh-keygen`.
const STUB_GH: &str = r#"#!/bin/sh
printf 'gh %s\n' "$*" >> "$ROOT/gh.log"
case "$*" in
  "api -X DELETE"*) ;;
  "api -X "*) cat >> "$ROOT/gh.log"; echo >> "$ROOT/gh.log"; echo '{}' ;;
  "secret set"*) printf 'secret: %s\n' "$(head -1)" >> "$ROOT/gh.log" ;;
  "variable set"*) ;;
  "api repos/acme/widget-internal") echo '{"default_branch":"main","private":true,"permissions":{"admin":true}}' ;;
  "api repos/acme/widget") echo '{"default_branch":"main","private":false}' ;;
  "api repos/acme/widget/branches/dev") echo '{"name":"dev"}' ;;
  *"/deployment-branch-policies") echo '{"branch_policies":[]}' ;;
  *"/rulesets?per_page=100"|*"/keys?per_page=100"|*"/rules/branches/"*) echo '[]' ;;
  *) echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
esac
"#;

const STUB_SSH_KEYGEN: &str = r#"#!/bin/sh
for a; do f="$a"; done
echo "-----BEGIN OPENSSH PRIVATE KEY----- stub" > "$f"
echo "ssh-ed25519 AAAAstub curtain" > "$f.pub"
"#;

#[test]
fn admin_writes_the_github_settings_after_showing_the_plan() {
    let w = World::new();
    w.sh(
        "priv",
        &format!(
            r##"curtain init --public "$ROOT/widget.git" --human "{ADA}" --release-lines '[0-9]+\.[0-9]+\.x' --yes >/dev/null &&
               sed -i 's|^upstream = .*|upstream = "https://github.com/acme/widget"|' curtain.toml"##
        ),
    )
    .assert_ok();
    std::fs::create_dir_all(w.path("stub")).unwrap();
    for (name, body) in [("gh", STUB_GH), ("ssh-keygen", STUB_SSH_KEYGEN)] {
        std::fs::write(w.path("stub").join(name), body).unwrap();
        w.sh(".", &format!("chmod +x stub/{name}")).assert_ok();
    }
    let env = r#"export PATH="$ROOT/stub:$PATH" GITHUB_REPOSITORY=acme/widget-internal"#;
    // The plan, and nothing written.
    w.sh("priv", &format!("{env}; curtain admin --dry-run"))
        .assert_ok()
        .has("## Will change\n\n### acme/widget-internal\n- protect internal/dev and internal/[0-9]*.x: no direct pushes, no force pushes, no deletion, the curtain-gate check must pass, only the deploy keys can bypass it (a new ruleset \"curtain staging (public)\")")
        .has("- protect main: no direct pushes, no force pushes, no deletion, only the deploy keys can bypass it (a new ruleset \"curtain release (public)\")")
        .has("make dev the default branch instead of main")
        .has("Nothing was changed: this is only the plan.");
    assert!(!w.read("gh.log").contains("-X POST"));
    // Without a terminal it wants --yes.
    w.sh("priv", &format!("{env}; curtain admin </dev/null"))
        .assert_fails("pass --yes");
    w.sh("priv", &format!("{env}; curtain admin --yes --publish"))
        .assert_ok()
        .has("done: acme/widget: make a deploy key that can push (\"curtain publish\")")
        .has(
            "rulesets on a private repository are enforced only on GitHub Pro, Team or Enterprise",
        );
    let log = w.read("gh.log");
    for want in [
        "gh api -X POST repos/acme/widget-internal/rulesets",
        r#""bypass_actors":[{"actor_id":null,"actor_type":"DeployKey","bypass_mode":"always"}]"#,
        r#""required_status_checks":[{"context":"curtain-gate"}]"#,
        r#""include":["~DEFAULT_BRANCH"]"#,
        r#""include":["refs/heads/dev","refs/heads/[0-9]*.x"]"#,
        r#""type":"pull_request""#,
        "gh api -X PUT repos/acme/widget-internal/environments/curtain-publish",
        r#"{"name":"main","type":"branch"}"#,
        "gh api -X PATCH repos/acme/widget",
        r#"{"default_branch":"dev"}"#,
        r#""key":"ssh-ed25519 AAAAstub curtain","read_only":false"#,
        "gh secret set CURTAIN_PUBLISH_KEY --env curtain-publish --repo acme/widget-internal",
        "secret: -----BEGIN OPENSSH PRIVATE KEY----- stub",
        "gh variable set CURTAIN_PUBLISH --body true --repo acme/widget-internal",
    ] {
        assert!(log.contains(want), "{want} not in:\n{log}");
    }
    // The private half of a key never reaches a command line.
    assert!(
        !log.lines()
            .any(|l| l.starts_with("gh ") && l.contains("PRIVATE KEY"))
    );
}

#[test]
fn existing_deploy_keys_are_named_in_init_and_kept_by_admin() {
    let w = World::new();
    w.sh(
        "priv",
        &format!(
            r##"curtain init --public "$ROOT/widget.git" --human "{ADA}" --yes \
                 --staging-environment public-staging --staging-secret PUBLIC_STAGING_KEY \
                 --publish-environment public-staging --publish-secret ROSE_PUBLISH_KEY >/dev/null &&
               sed -i 's|^upstream = .*|upstream = "https://github.com/acme/widget"|' curtain.toml"##
        ),
    )
    .assert_ok();
    let toml = w.read("priv/curtain.toml");
    for want in [
        "[keys]",
        "staging_environment = \"public-staging\"",
        "staging_secret = \"PUBLIC_STAGING_KEY\"",
        "publish_secret = \"ROSE_PUBLISH_KEY\"",
    ] {
        assert!(toml.contains(want), "{want} not in:\n{toml}");
    }
    // The workflows use those names, and none of the defaults.
    for wf in ["land", "sync", "release"] {
        let text = w.read(&format!("priv/.github/workflows/curtain-{wf}.yml"));
        assert!(text.contains("environment: public-staging"), "{wf}");
        assert!(
            !text.contains("curtain-staging") && !text.contains("curtain-publish"),
            "{wf}"
        );
        assert!(
            !text.contains("CURTAIN_STAGING_KEY") && !text.contains("CURTAIN_PUBLISH_KEY"),
            "{wf}"
        );
    }
    assert!(
        w.read("priv/.github/workflows/curtain-land.yml")
            .contains("secrets.PUBLIC_STAGING_KEY")
    );
    assert!(
        w.read("priv/.github/workflows/curtain-sync.yml")
            .contains("secrets.ROSE_PUBLISH_KEY")
    );
    // A name GitHub would refuse is refused here, and changes nothing.
    w.sh(
        "priv",
        "cp curtain.toml before && ! curtain config set keys.staging_secret GITHUB_KEY 2> \"$ROOT/out\"; cat \"$ROOT/out\"; cmp curtain.toml before",
    )
    .assert_ok()
    .has("not a secret name");
    // Keys and secrets that exist already, under titles curtain did not choose.
    let stub = STUB_GH.replace(
        "  *\"/rulesets?per_page=100\"",
        "  *\"/keys?per_page=100\") echo '[{\"id\":7,\"title\":\"made by hand\",\"read_only\":false}]' ;;\n  \
           \"api repos/acme/widget-internal/environments/public-staging/secrets/\"*) echo '{\"name\":\"x\"}' ;;\n  \
           *\"/rulesets?per_page=100\"",
    );
    std::fs::create_dir_all(w.path("stub")).unwrap();
    for (name, body) in [("gh", stub.as_str()), ("ssh-keygen", STUB_SSH_KEYGEN)] {
        std::fs::write(w.path("stub").join(name), body).unwrap();
        w.sh(".", &format!("chmod +x stub/{name}")).assert_ok();
    }
    let env = r#"export PATH="$ROOT/stub:$PATH" GITHUB_REPOSITORY=acme/widget-internal"#;
    let out = w
        .sh("priv", &format!("{env}; curtain admin --dry-run"))
        .assert_ok();
    let out = out
        .has("an existing deploy key that can push, kept as the secret PUBLIC_STAGING_KEY in the public-staging environment")
        .has("an existing deploy key that can push, kept as the secret ROSE_PUBLISH_KEY in the public-staging environment");
    assert!(!out.text.contains("make a deploy key"), "{}", out.text);
    // One environment holding both keys is created once.
    assert_eq!(
        out.text
            .matches("create the public-staging environment")
            .count(),
        1,
        "{}",
        out.text
    );
}

#[test]
fn the_release_branch_is_main_when_the_public_repository_defaults_to_dev() {
    let w = World::new();
    w.sh(
        ".",
        "git -C seed push -q origin main:dev && git -C widget.git symbolic-ref HEAD refs/heads/dev",
    )
    .assert_ok();
    w.sh(
        "priv",
        &format!(r#"curtain init --public "$ROOT/widget.git" --human "{ADA}" --yes"#),
    )
    .assert_ok();
    let toml = w.read("priv/curtain.toml");
    assert!(
        toml.contains("trunk = \"dev\"") && toml.contains("release_pointer = \"main\""),
        "{toml}"
    );
}
