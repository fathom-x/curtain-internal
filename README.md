# Curtain

Curtain keeps private development behind a curtain. You work in a private repository, with
your agents, their notes and their attribution, and a public repository receives only
reviewed commits that carry none of it.

Version 1 supports GitHub.

## The problem

Agents write useful code and leave traces in everything they touch: co-author trailers,
session links, "generated with" footers, instruction files, planning notes, internal
issue numbers and private project names. A public repository should get the reviewed
change and nothing else. Stripping all of that at publish time is fragile, and rewriting a
commit after review means publishing something nobody reviewed.

Curtain moves the boundary instead: what is private never enters the public tree, and what
enters it is checked before it is reviewed, again before it lands, and again before it is
published.

## The model

```
acme-internal/                 private repository
  curtain.toml                 the one source of settings
  AGENTS.md                    agent rules, with a Curtain-managed block
  .curtain/                    installer, public signing keys
  .github/workflows/           curtain-gate, -land, -sync, -release, -pr-check
  public/                      submodule: the public tree
```

- **Private files wrap the public tree.** Agent notes, planning docs and the checks live in
  the private repository, outside the submodule.
- **Public history is staged privately.** The submodule's `origin` is the private repository,
  restricted to the staging branches, `internal/*`; `upstream` is the public repository, fetch
  only. The folder is `public/` because it holds what is published; the branches are
  `internal/*` because they are this repository's own, holding it before review.
- **Changes reach `main` through `dev`.** By default the public trunk is `dev`: every
  reviewed change is staged on `internal/dev` and published to `dev`. The public `main` is the
  release branch, fed from `dev` and moved only by a maintainer to a commit that
  `curtain verify` passes. `init` starts `dev` from an existing `main`.
- **A commit written in `public/` is the public commit.** It is reviewed on a pull request in
  the private repository, landed by a fast-forward, and published unchanged: hashes never
  change between review and publication.

The public repository receives nothing from Curtain: no config, no workflow, no pattern list,
no agent file.

[curtain-internal](https://github.com/fathom-x/curtain-internal) is a live example of the
layout, kept public on purpose. Its README walks through how a change moves from a topic
branch to publication.

## Install

```sh
cargo install --git https://github.com/fathom-x/curtain --locked
```

Releases also carry prebuilt static binaries. A linked project pins one release in
`curtain.toml`; its CI and agent sessions fetch that release with `.curtain/install.sh`, which
checks the SHA-256 recorded in the config, and every command refuses to run under a different
version than the pinned one.

Or download a prebuilt binary. Each release carries static Linux (musl) and macOS binaries
for x86_64 and arm64, with a `SHA256SUMS` file. They are published on
[fathom-x/curtain-internal](https://github.com/fathom-x/curtain-internal/releases), which is
public, so no login is needed:

```sh
version=v0.1.6
target=aarch64-apple-darwin   # or x86_64-apple-darwin, x86_64-unknown-linux-musl, aarch64-unknown-linux-musl
base=https://github.com/fathom-x/curtain-internal/releases/download/$version
curl -fsSLO "$base/curtain-$target" -O "$base/SHA256SUMS"
grep " curtain-$target\$" SHA256SUMS | shasum -a 256 -c -
install -m 755 "curtain-$target" ~/.local/bin/curtain
```

Then run `curtain init` inside the repository to link, or `curtain setup` in a fresh clone of
one that is already linked.

To move a linked project to another release, run `curtain update` in it. It pins the
release with its checksums, installs it (with the same checksum check as
`.curtain/install.sh`) and regenerates the installer and the workflows with the new version;
review and commit what it changed. Any curtain can run it, so an older binary updates itself:

```sh
curtain update                                         # the latest release
curtain update 0.1.3 --from fathom-x/curtain-internal  # that release, from that repository from now on
```

`--from` records `[curtain] releases` in `curtain.toml`: the repository (`owner/name`) that
`curtain update`, `curtain pin` and `.curtain/install.sh` download from; unset, it is this
one. Point it at a public repository that carries the same releases and nothing needs a
login.

A private releases repository works too: both try `gh release download` first (its own login,
or `GH_TOKEN`), and the generated workflows pass the repository secret `CURTAIN_TOKEN` to
their install step as `GH_TOKEN`. Store there a fine-grained token with read-only Contents on
that repository only; a workflow's own `GITHUB_TOKEN` cannot read another private repository.
`curtain doctor` says whether the workflows can download.

A maintainer cuts a release by pushing a tag `v<version>` that matches `Cargo.toml`; the
`Release binaries` workflow builds and publishes it in the repository the tag is pushed to.
The public releases come from the same tag in `fathom-x/curtain-internal`, whose staging
trunk carries this tree, workflow included: run `curtain tag <version>` there. It
fast-forwards the staging trunk to the public one when that is ahead, checks the version in
`Cargo.toml`, and creates the tag through the GitHub API (the pre-push hook pushes staging
branches only). Write access is enough. Once a ruleset limits the staging trunk to the
deploy key, it asks for the sync workflow to mirror the trunk first. Dispatching that workflow by hand builds
the same files as workflow artifacts and publishes nothing.

## Link a repository

Inside an existing private repository:

```sh
curtain init --public https://github.com/acme/widget
```

Or, when only the public repository exists:

```sh
curtain init --from-public https://github.com/acme/widget widget-internal
```

Or from inside a clone of the public repository, naming the private one. The private
repository is created beside the clone (here `../widget-internal`), with `origin` set:

```sh
curtain init --private-url git@github.com:acme/widget-internal.git
```

In a terminal `init` is a wizard: direction, the public tree, the people, the agents and
their attribution policies, the rules, the agent files, then a review that shows
`curtain.toml` as a diff and the list of files before anything is written. Run again in a
linked repository, it walks through the same questions with each current value as the
proposed answer, so Enter keeps it and nothing has to be remembered as a flag. It lists
the people and asks each listed agent's policy before offering to add more; the answer to
private names is the whole list. Only what you answer differently changes; comments, key
order and unknown keys are kept. With `--yes`, or without a terminal, a re-run keeps every
current value and applies only the flags given.

For a GitHub repository, `init` asks whether to reach it over SSH or HTTPS and proposes the one
that works with this machine's keys and credentials; git is never left asking for a password.
Release lines default to semantic-version branches (`[0-9]+\.[0-9]+\.x`, as in `1.4.x`).

Every question has a flag, so scripts and agents use the same options:

```sh
curtain init --public https://github.com/acme/widget \
  --human "Ada Lovelace <ada@acme.example>" --alias ada=ada@home.example \
  --agent claude=drop --agent housebot=keep --agent-pattern 'housebot=housebot@acme\.example' \
  --trunk dev --release-pointer main \
  --release-lines '[0-9]+\.[0-9]+\.x' --protected dev --protected '[0-9]*.x' \
  --signing-key ada=pgp:0123456789ABCDEF0123456789ABCDEF01234567 --sign-releases yes \
  --private-name skunkworks --yes
```

Without a terminal, or with `--yes`, it takes the proposed answers and names the flag for any
required answer it lacks. `--dry-run` shows the review and stops.

`init` never commits and never pushes. It ends by printing what is left: push the staging
trunk, then run `curtain admin` to write the GitHub settings, and `curtain admin --publish`
to turn publishing on. `curtain doctor` checks those settings afterwards.

## Commands

```sh
CURTAIN_IDENTITY=ada curtain setup   # once per clone: remotes, identity, hooks
curtain start fix-parser             # creates internal/fix-parser from the staging trunk
curtain check                        # what the gate will say
```

| Command | What it does |
|---|---|
| `curtain init` | The setup wizard: create or update a link |
| `curtain setup` | Prepare a clone. Fails when no identity is set: there is no default |
| `curtain start <topic>` | Cut a work branch from the staging trunk |
| `curtain check [OLD NEW]` | Run the rules on a commit range. `--pointer BASE`, `--public-pr N`, `--keys BASE` |
| `curtain verify <ref>` | Is the commit being tagged or deployed signed by a listed person? |
| `curtain status` | Identity, hooks, and how staging and public compare |
| `curtain config get\|set\|unset KEY [VALUE]` | Read or change one setting of `curtain.toml`, then regenerate the generated files |
| `curtain tag <version> [--dry-run]` | Tag the public trunk in this repository for its release workflow, after mirroring it to the staging trunk |
| `curtain agents` | Regenerate `AGENTS.md` and the other generated files |
| `curtain doctor` | Verify the ruleset, required checks, the deploy keys and the publish switch |
| `curtain admin` | Write those settings on GitHub, after showing the plan. `--dry-run`, `--yes`, `--publish` |
| `curtain release <ref>` | Move the public release branch to a signed, published commit of the trunk |
| `curtain update [VERSION] [--from OWNER/NAME]` | Move to another release: pin it, install it, regenerate the generated files |
| `curtain pin [VERSION]` | Pin the Curtain release, with its checksums (no install) |
| `curtain sync` | Show what each staging branch and its public branch need, then ask: fast-forward a staging branch to what landed publicly, move the pointer, publish (proposed as no; the sync workflow publishes). Without a terminal it shows the plan and changes nothing |
| `curtain hook ...`, `curtain ci ...`, `curtain sync plan\|mirror\|publish` | Run by the hooks and the workflows |

The generated `Curtain land` workflow lands a pull request into a staging branch as a
fast-forward when a maintainer dispatches it; the merge button is never used, because every
way it merges writes a commit nobody reviewed. `Curtain sync` then publishes the same
commits and moves the submodule pointer. A maintainer releases by dispatching `Curtain
release` with a commit or tag of the public trunk: it runs `curtain verify`, checks that the
commit is published and a fast-forward of the release branch, and moves the release branch
(and pushes the tag) with the publish key.

Two of these are choices `init` asks about (`--land-approval`, `--sync-schedule`):

- **What approves a land** (`[land] approval`): `review`, the default, needs an approving
  review on the pull request. `dispatch` makes the maintainer who dispatches `Curtain land`
  the approval, for a project whose maintainers answer for what they land without a second
  reviewer: the dispatching account needs the admin or maintain role (write access, enough to
  dispatch a workflow, is not), and a review requesting changes still blocks.
- **When sync runs** (`[sync] schedule`): after every land, and also every ten minutes by
  default, so what lands publicly first is mirrored without anyone asking. Any five-field cron
  expression works, or `manual` for no schedule.
- **Deploy keys** (`[keys]`): `curtain admin` makes the two keys the land and sync workflows
  push with, or the repository has them already: name their environments and secrets
  (`--staging-environment`, `--staging-secret`, `--publish-environment`, `--publish-secret`),
  and the generated workflows use those names. `curtain admin` then keeps an existing secret
  whose repository has a deploy key with write access, instead of making a new key.

## Contributors and AI attribution

`curtain.toml` lists who may appear in public history:

```toml
[contributors.ada]
kind = "human"
public = "Ada Lovelace <ada@acme.example>"
aliases = ["ada@home.example"]        # other addresses of theirs, kept out of public commits and files
signing_keys = ["pgp:0123...4567", "ssh-ed25519 AAAA..."]

[contributors.claude]
kind = "agent"                        # a known name: patterns come from a built-in preset
attribution = "drop"                  # drop | replace | keep

[contributors.housebot]
kind = "agent"                        # an unknown name: patterns are required
patterns = ['housebot@acme\.example', '(?i)^Drafted-by: housebot']
attribution = "keep"
```

| Policy | Trailers, session links and footers in a public commit message |
|---|---|
| `drop` | Removed by the hook; an error in `check` if one survives |
| `replace` | Replaced by the one line in `[attribution] replacement_trailer` |
| `keep` | Left as written |

An agent is never the author of a public commit, and not its committer unless an agent under
`keep` sets `public_committer = true`. Presets ship for Claude, Copilot, Codex, Cursor, Gemini
and Devin, and they stay active for agents nobody listed (`[attribution] unlisted_agents`,
`drop` by default), so the first session with a new tool does not publish its trailer. An
author who matches nobody is treated as an outside contributor: accepted as authored, with a
warning for the reviewer.

Patterns use the syntax of Rust's `regex` crate, which has no lookahead or lookbehind.

The policy applies to commits in the public tree only. Commits and pull requests in the
private repository keep whatever attribution an agent adds.

## The rules

`curtain check` applies seven rules to every unpublished commit in a range:

1. **Author**: a listed person, or an outside contributor (a warning). Never an agent, never
   a listed person's private address.
2. **Committer**: the author, or GitHub.
3. **Dates**: the committer date equals the author date.
4. **Message**: no attribution a policy forbids, no private names, no private tracker numbers
   (`#12`; `owner/repo#12` is fine).
5. **Added lines**: no private names, tracker numbers or `forbid_patterns`.
6. **Paths**: `forbid_paths` (agent files by default) are errors; new files under
   `warn_paths` are flagged for the reviewer.
7. **Signatures**: valid, by a listed key, by the committer; present where required.

The private repository's own name is always a private name. A commit that is already on a
public mainline branch is skipped, because it can only be fixed forward.

Curtain checks names and attribution. It is not a secret scanner; run one alongside it. The
patterns are heuristics, and review of the full diff in the private pull request remains the
real control: Curtain's job is to make sure that review always happens first.

## `curtain.toml`

curtain maintains this file: do not edit it by hand. `curtain init` changes the answers of the
wizard, `curtain update` the release, and `curtain config set KEY VALUE` any one setting
below, as a dotted key (`curtain config set rules.dates_match false`,
`curtain config set tree.public.trunk main`). Each checks the whole file before writing it
and regenerates the files that come from it. `curtain config get KEY` prints a setting and
`curtain config unset KEY` restores its default.

| Key | Default | Meaning |
|---|---|---|
| `[curtain] version`, `sha256` | | The pinned release and its checksums per target (`curtain update`, `curtain pin`) |
| `[curtain] releases` | curtain's own repository | The GitHub repository (`owner/name`) whose releases `curtain pin` and the installer download |
| `[tree.<name>] path` | | Where the public tree is mounted (`public`) |
| `staging_prefix` | `internal/` | Prefix of the staging branches in the private repository (`init --staging-prefix`) |
| `upstream`, `upstream_push` | | The public repository, to fetch and to publish |
| `trunk` | `main` (the wizard proposes `dev`) | The public integration branch every change lands on; `<prefix><trunk>` is the staging trunk |
| `release_lines` | | A regex for release branches, which fast-forward like the trunk |
| `release_pointer` | | The public release branch (`main` beside a `dev` trunk): fed from the trunk, moved only by a maintainer to a signed release, never pushed by curtain |
| `protected` | the trunk | Globs under the staging prefix that the branch ruleset protects; the rest are topic branches |
| `[contributors.<name>]` | | `kind`, `public`, `aliases`, `patterns`, `attribution`, `signing_keys`, `public_committer` |
| `[attribution] default` | `drop` | The policy for a listed agent that names none |
| `unlisted_agents` | `drop` | The policy for agents nobody listed (presets stay active) |
| `replacement_trailer` | | The one line a `replace` agent's credit becomes |
| `[rules] committer_matches_author`, `dates_match` | `true` | Rules 2 and 3 |
| `tracker_refs` | `forbid` | `#12` in a message or added line; `allow` turns it off |
| `private_names` | | Names that never appear in the public tree |
| `hide_private_repo` | `true` | Treat the private repository's own name as a private name |
| `forbid_patterns` | | Further regexes refused in messages and added lines |
| `forbid_paths` | agent files, `curtain.toml`, `.curtain/**` | Paths that never enter the public tree |
| `warn_paths` | | New files here are flagged for the reviewer |
| `content_skip_paths` | | Files whose added lines are not searched |
| `[signing] require` | `none` | `none`, `releases`, `landed` or `all` |
| `[agents] files` | every listed agent | Which agents get a tool-specific instruction file |
| `[land] approval` | `review` | `review` (an approving review) or `dispatch` (the dispatching maintainer) |
| `[sync] schedule` | `7-59/10 * * * *` | The sync workflow's cron schedule, or `manual` |
| `[keys] staging_environment`, `staging_secret` | `curtain-staging`, `CURTAIN_STAGING_KEY` | Where the staging deploy key's private half is kept |
| `[keys] publish_environment`, `publish_secret` | `curtain-publish`, `CURTAIN_PUBLISH_KEY` | Where the publish deploy key's private half is kept (may share the staging environment) |

## Signing

`[signing] require` says which public commits must carry a listed person's signature:

| `require` | Must be signed |
|---|---|
| `none` | Nothing |
| `releases` | The commit being shipped: `curtain verify <ref>`, and the head of a pull request into a release line |
| `landed` | The head commit of every pull request into a staging mainline |
| `all` | Every commit |

Only public keys are stored: SSH keys inline, PGP keys as a fingerprint with the exported key
in `.curtain/keys/<fingerprint>.asc`. Verification uses those keys and nothing from your own
keyring.

`curtain verify <ref>` is the release check. Run it on the commit about to be tagged or
deployed: it passes when that commit is signed by a listed person, and when every change to
the key list was itself signed by a key that was listed before it. A tag is resolved to its
commit, so a signed tag on an unsigned commit fails. One signature vouches for everything
beneath it.

An agent may have a key, as provenance. Its signature never satisfies `require`, and under
`drop` or `replace` it is an error in the public tree, because a signature publishes the
attribution the policy removes.

Signing an existing commit with `git commit --amend -S` moves its committer date. Keep rule 3
with `GIT_COMMITTER_DATE="$(git log -1 --format=%aI)" git commit --amend --no-edit -S`, or
`git rebase --committer-date-is-author-date -S`.

## Repository settings

`curtain admin` writes these through the `gh` CLI, with admin rights on both repositories.
It reads what is there, shows a plan, asks once (`--yes` for scripts, `--dry-run` to stop
after the plan), and changes only what differs, so it is safe to run again.
`curtain doctor` checks the same settings read-only.

In the private repository:

- a branch ruleset on the staging mainlines only (by default the trunk, `internal/dev`, plus
  the release lines; `protected` under `[tree]` lists them) that restricts updates, blocks
  force pushes and deletions, and requires the `curtain-gate` status, with **Deploy keys** as
  the only bypass and Repository admin left off. Nobody can update those branches directly,
  which also keeps the merge button disabled. Every other staging branch is a topic branch
  and stays outside the ruleset, so contributors can push and rewrite it;
- a ruleset on the default branch that blocks force pushes and deletions;
- the environments `curtain-staging` and `curtain-publish`, which only the default branch
  can use;
- `CURTAIN_STAGING_KEY`: a deploy key with write access on the private repository, stored in
  `curtain-staging`. The land and sync workflows push the staging branches and the pointer
  with it;
- `CURTAIN_PUBLISH_KEY`: a separate deploy key with write access on the public repository,
  stored in `curtain-publish`, used only by sync and release;
  (these are the default names; `[keys]` names keys that exist already, which are kept);
- the repository variable `CURTAIN_PUBLISH` set to `true` (only with `--publish`). Publishing
  stays off until then.

In the public repository:

- a ruleset on the published branches (the trunk and the release lines) that blocks force
  pushes and deletions and requires a reviewed pull request, which an outside contributor's
  change goes through; the publish key bypasses it;
- a ruleset on the release branch that also restricts updates, so only `Curtain release`
  moves it;
- the trunk as the default branch, once the first sync has created it, so pull requests
  target it.

A key pair is made only when its deploy key or its secret is missing; the private half goes
to `gh secret set` on standard input and is never written outside a temporary directory.

GitHub accepts a ruleset on a private repository on any plan, and shows it as active, but
enforces it only on GitHub Pro, Team or Enterprise. `curtain admin` reads back the rules GitHub
actually applies to the staging trunk and warns when there are none: upgrade the plan, or
make the repository behind the curtain public (see below).

What stays by hand: admin rights on both repositories, an organization policy that forbids
deploy keys or limits Actions, and each person's signing key.

Sync runs after every land, when dispatched from Actions on the default branch, and on a
schedule. It mirrors what the public trunk has that staging lacks, publishes staging to the
public trunk, and commits on the default branch to move the submodule pointer.

To land by hand, add Repository admin to the ruleset's bypass, push, then remove it again.

## Renaming the staging branches

Earlier builds of curtain defaulted the staging prefix to the tree's path, so a tree at `public/`
staged on `public/*`. The default is now `internal/`. A `curtain.toml` that `init` wrote
names its prefix and keeps it. To move a project to `internal/*`:

1. Pause landing, and copy each staging branch on the private repository:
   `git push origin refs/remotes/origin/public/dev:refs/heads/internal/dev`, the same for
   every release line and open topic branch, from a clone of the public tree.
2. Run `curtain config set tree.<name>.staging_prefix internal/` (or `curtain config unset`
   it), which rewrites `AGENTS.md` and the workflows. Commit and push.
3. Run `curtain admin`: it moves the staging ruleset's targets to the new branches.
4. Retarget each open pull request to `internal/dev`, then delete the old `public/*`
   branches.
5. In every clone, run `curtain setup` again: it rewires `origin`'s fetch refspec and the
   hooks.

`curtain setup` names the old prefix when the private repository has the staging trunk under
another one, which is what a project whose `curtain.toml` never named a prefix sees after an
upgrade: set `staging_prefix` to the old prefix, or rename as above.

## When the repository behind the curtain is public too

Nothing requires the "private" repository to be private on GitHub. Kept public (as a
demonstration, or because only the process is internal and not the content), everything
works the same, with these differences:

- The staging branches, the pull requests and `curtain.toml` are visible before review.
  The rules still decide what the public repository's history looks like.
- The gate runs on `pull_request_target`, so it also runs for a pull request from a fork.
  That is safe: it checks out and runs only the default branch's files, reads the pull
  request's commits as data, names no secret and no environment, and its token can only
  read the repository and write a commit status. The deploy keys are secrets of
  environments limited to the default branch, which `curtain doctor` verifies.
- The repository's own name is refused in the public tree by default. Allow it with
  `hide_private_repo = false` under `[rules]`.

## Development

```sh
cargo test          # unit tests, and end-to-end tests against real git repositories
cargo clippy --all-targets
cargo fmt --check
```

The end-to-end tests need `git`, and use `gpg` and `ssh-keygen` for the signing tests (they
skip without them).
