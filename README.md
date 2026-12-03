# curtain-internal

This is the internal repository behind [Curtain](https://github.com/fathom-x/curtain). It is
public on purpose: it shows, in the open, how internal development works when a public
repository should receive only reviewed commits, and nothing of the agents, notes and
planning that produced them.

Everything here is what would normally be private. The public tree is the `public/`
submodule, and it is the only part that ever reaches the public repository.

## The layout

```
curtain-internal/              this repository: the internal side
  curtain.toml                 the one source of settings: trees, people, agents, rules
  AGENTS.md                    agent instructions, with a Curtain-managed block
  .curtain/                    the pinned installer and the public signing keys
  .github/workflows/
    curtain-gate.yml           the required status on pull requests into staging trunks
    curtain-land.yml           the maintainer's fast-forward
    curtain-sync.yml           publish, mirror, move the pointer
    curtain-pr-check.yml       the check for an outside contributor's pull request
  public/                      submodule: the public tree, fathom-x/curtain
```

Agent instructions, planning notes and the checks themselves live out here, outside the
submodule. Nothing has to be stripped at publish time, because nothing private was ever in
the public tree.

## How a change moves

1. **Prepare a clone once.** `CURTAIN_IDENTITY=<name> curtain setup` points the submodule's
   `origin` at this repository (restricted to the `public/*` branches), adds the public
   repository as `upstream` (fetch only), sets the maintainer's public identity in `public/`,
   and installs the hooks. There is no default identity: without one, setup fails rather
   than commit as whoever the machine happens to be.
2. **Cut a topic branch.** `curtain start <topic>` creates `public/<topic>` from the staging
   trunk. The name says what the change is, never who or what wrote it.
3. **Commit in `public/`.** The `commit-msg` hook applies the attribution policy as the
   commit is made: an agent's co-author trailer, session link or "generated with" footer is
   removed, including when it is written inline in a sentence. The commit is authored and
   committed by a maintainer's public identity, with the committer date equal to the author
   date.
4. **Push to staging.** `git push origin public/<topic>` goes to this repository, never to
   the public one. The `pre-push` hook refuses any other destination and checks what the
   push adds. `curtain check` shows beforehand what the gate will say.
5. **Review here.** A pull request from `public/<topic>` into the staging trunk shows the
   whole diff. The `curtain-gate` status runs the rules on every commit it adds and is
   required before landing.
6. **Land by dispatch.** A maintainer dispatches `Curtain land` with the pull request
   number. It checks that the pull request is open, approved, green and contains its base,
   then fast-forwards the trunk to the reviewed head. The dispatch is the maintainer's
   decision; an agent never lands.
7. **Publish the same commits.** `Curtain sync` checks once more and fast-forwards the
   public branch of the same name to exactly the commits that were reviewed. It also mirrors
   anything that landed publicly first (an outside contribution) back into staging, and
   moves this repository's submodule pointer.

Hashes never change between review and publication. What a reviewer approved is, byte for
byte, what the public repository receives.

## The branches

| Here | Public repository | Moved by |
|---|---|---|
| `public/<topic>` | nothing | the author; may be rewritten until it lands |
| staging trunk (`public/dev`) | `dev` | `Curtain land`, fast-forward only |
| nothing | `main` | `Curtain release`, dispatched by a maintainer: a fast-forward to a commit on `dev` that `curtain verify` passes |
| `public/N.N.x` | `N.N.x` | `Curtain land`, fast-forward only |
| `main` (this repository) | nothing | ordinary pull requests, plus the sync's pointer commits |

Changes reach the public `main` only through `dev`, as releases: `dev` is where staging
happens, and `main` is the release branch (`release_pointer` in `curtain.toml`). Only the
`Curtain release` workflow moves it: it checks that the commit is signed by a listed person,
already published on `dev`, and a fast-forward of `main`, then pushes it and its tag with the
publish key. `dev` is the public default branch, so outside pull requests target it.

Mainline branches are never rewritten, on either side. A change to the internal files only
(agent notes, workflows, `curtain.toml`) is an ordinary pull request into this repository's
`main`, and may carry whatever attribution the agent adds.

## What the rules check

`curtain check` runs seven rules on every commit that has not been published yet:

1. **Author**: a listed maintainer, or an outside contributor (a warning for the
   reviewer). Never an agent, never a maintainer's private address.
2. **Committer**: the author, or GitHub.
3. **Dates**: committer date equals author date.
4. **Message**: no attribution the policy forbids, no private names, no internal tracker
   numbers.
5. **Added lines**: no private names, tracker numbers or forbidden patterns.
6. **Paths**: agent files never enter the public tree; new files on watched paths are
   flagged for the reviewer.
7. **Signatures**: valid, by a listed key, by the committer, and present where required.

The same rules run at four layers. The hooks are early notice only; the last two are the
gate, and none of it depends on anyone's local setup:

1. the `commit-msg` hook, as the commit is made;
2. the `pre-push` hook, before anything leaves the machine;
3. the required `curtain-gate` status on the pull request;
4. `curtain sync`, again, before the push to the public repository.

The public repository runs none of this and holds no pattern list. Curtain checks names and
attribution; it is not a secret scanner, and review of the full diff remains the real
control. Curtain's job is to make sure that review always happens first.

## Recent improvements

These come from running the pattern on a real project and are built into the generated
workflows:

- **The merge button stays off.** Every way GitHub merges writes a commit nobody reviewed: a
  merge commit titled with an internal pull request number, or a squash or rebase that
  changes hashes, committer and dates and drops signatures. The staging mainlines sit behind a
  ruleset whose only bypass is deploy keys (repository admin is left off), which also keeps
  the merge button disabled. See "Branch rulesets" below.
- **Deploy keys, not tokens, move branches.** `Curtain land` and `Curtain sync` push the
  staging branches and the pointer with `CURTAIN_STAGING_KEY`, a deploy key held in a
  `curtain-staging` environment that only the default branch can use. Publishing uses a
  separate key, `CURTAIN_PUBLISH_KEY`, in its own environment, and stays off until the
  `CURTAIN_PUBLISH` variable is `true`. Each workflow removes its key when it finishes.
- **The maintainer's dispatch is the approval.** Maintainers are accountable for what lands
  publicly; landing is one deliberate act by one of them, recorded in the workflow run that
  names the pull request.
- **Attribution is stripped wherever it is written.** The hook removes a trailer on its own
  line and attribution written inline, and keeps the surrounding text. Presets cover Claude,
  Copilot, Codex, Cursor, Gemini and Devin, and stay active for agents nobody listed, so the
  first session with a new tool does not publish its trailer.
- **Releases are verified, not trusted.** `curtain verify <ref>` passes only when the commit
  being tagged or deployed is signed by a listed maintainer, and every change to the key list
  was signed by a key listed before it.
- **The internal repository may itself be public**, as this one is. The gate then runs on
  `pull_request_target`, so it also checks a pull request from a fork: it runs only the
  default branch's files, reads the pull request's commits as data, and names no secret and
  no environment. The deploy keys live in environments limited to the default branch, which
  `curtain doctor` verifies. Staging branches and pull requests are visible before review
  here, but the rules still decide what the public history looks like.

## Branch rulesets

GitHub branch rulesets (Settings, Rules, Rulesets) are what make the workflow binding rather
than a convention. `curtain apply` writes them, together with the environments and deploy keys
below: it shows a plan, asks once, and changes only what differs. `curtain doctor` checks them
read-only. Both need admin rights on the repositories.

**Staging mainlines.** One ruleset, enforcement Active, targeting only the branches that
publish: the staging trunk and the release lines (`public/dev` and `public/[0-9]*.x` here).
Topic branches stay outside it, so contributors can push and rewrite them.
The targets come from `protected` under `[tree]` in `curtain.toml`, which `curtain init`
asks for.

| Setting | Value | Why |
|---|---|---|
| Restrict updates | on | Nobody pushes to a mainline directly, around review |
| Block force pushes | on | Mainlines only fast-forward: published history is never rewritten |
| Restrict deletions | on | A mainline cannot be removed and recreated |
| Require status checks to pass | `curtain-gate` | A pull request shows the gate's verdict before anyone lands it |
| Bypass list | Deploy keys only | The land and sync workflows push with `CURTAIN_STAGING_KEY` |

Leave Repository admin off the bypass list. With updates restricted and no person able to
bypass, GitHub also disables the merge button on these pull requests, which is the point:
every way it merges writes a commit nobody reviewed. To land by hand in an emergency, add
Repository admin to the bypass, push the fast-forward, and remove it again.

**This repository's `main`.** It holds the internal files and the submodule pointer, and
takes ordinary pull requests. A second ruleset on the default branch blocks force pushes and
deletions. If you also require a pull request there, add Deploy keys to its bypass list,
because `Curtain sync` commits the pointer move to `main` with the staging key.

**The public repository.** One ruleset on the published branches (`dev` and the release
lines) blocks force pushes and deletions and requires a reviewed pull request, which an
outside contributor's change goes through; the publish key bypasses it. A second ruleset on
`main` also restricts updates, so only a release moves it.

**Which plans enforce them.** GitHub accepts a ruleset on a private repository on any plan and
shows it as active, but enforces it only on GitHub Pro, Team or Enterprise. `curtain apply`
reads back the rules GitHub applies and warns when there are none. This repository is
public, so its rulesets are enforced on any plan.

**The deploy keys.** `CURTAIN_STAGING_KEY` is a deploy key of this repository with write
access, stored as a secret of a `curtain-staging` environment. `CURTAIN_PUBLISH_KEY` is a
deploy key of the public repository with write access, stored in a `curtain-publish`
environment. Limit both environments to the default branch, so a workflow run from any other
branch, or from a fork, can never read them. Publishing stays off until the repository
variable `CURTAIN_PUBLISH` is `true`.

`curtain doctor` checks each of these: the ruleset covering the staging trunk, its rules and
bypass list, the required `curtain-gate` status, the two keys and their environments, and the
publish switch.
