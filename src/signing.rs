//! Commit signatures: the keys `curtain.toml` lists, and verifying a commit against them.
//!
//! Only public keys are handled. Verification runs `git` with a throwaway GnuPG home that
//! holds the listed PGP keys and nothing else, and an allowed-signers file generated from the
//! listed SSH keys, so a key in the caller's own keyring never counts.
use crate::config::{self, Config, Kind};
use crate::git;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeySpec {
    /// A primary key fingerprint, upper-case hex. The public key is `.curtain/keys/<fpr>.asc`.
    Pgp(String),
    /// "<type> <base64>", without a comment.
    Ssh(String),
}

impl KeySpec {
    pub fn parse(s: &str) -> Result<KeySpec> {
        let s = s.trim();
        if let Some(fpr) = s.strip_prefix("pgp:") {
            let fpr: String = fpr.chars().filter(|c| !c.is_whitespace()).collect();
            let fpr = fpr.to_ascii_uppercase();
            if !(fpr.len() == 40 || fpr.len() == 64) || !fpr.chars().all(|c| c.is_ascii_hexdigit())
            {
                bail!("signing key {s:?}: a PGP key is \"pgp:<full fingerprint>\" (40 hex digits)");
            }
            return Ok(KeySpec::Pgp(fpr));
        }
        let mut parts = s.split_whitespace();
        let (kind, blob) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let ssh = kind.starts_with("ssh-") || kind.starts_with("ecdsa-") || kind.starts_with("sk-");
        if !ssh || blob.len() < 16 || !blob.starts_with("AAAA") {
            bail!(
                "signing key {s:?}: write \"pgp:<fingerprint>\" or an SSH public key \
                 (\"ssh-ed25519 AAAA...\")"
            );
        }
        Ok(KeySpec::Ssh(format!("{kind} {blob}")))
    }

    pub fn key_file(fpr: &str) -> String {
        format!("{}/{fpr}.asc", config::KEYS_DIR)
    }
}

type Owners = BTreeSet<(String, KeySpec)>;

#[derive(Debug, Clone)]
pub struct Key {
    pub owner: String,
    pub human: bool,
    pub spec: KeySpec,
}

/// The key list as of one moment: the working tree, or a commit of the private repository.
#[derive(Debug, Clone, Default)]
pub struct KeySet {
    pub keys: Vec<Key>,
    /// Armored public keys by fingerprint, for the PGP entries whose file exists.
    pub pgp: BTreeMap<String, Vec<u8>>,
    /// Every file under `.curtain/keys/`, with its git blob id or contents hash.
    files: BTreeSet<(String, String)>,
}

impl KeySet {
    fn from_config(config: &Config) -> Result<KeySet> {
        let mut set = KeySet::default();
        for (name, c) in &config.contributors {
            for k in &c.signing_keys {
                set.keys.push(Key {
                    owner: name.clone(),
                    human: c.kind == Kind::Human,
                    spec: KeySpec::parse(k)?,
                });
            }
        }
        Ok(set)
    }

    pub fn from_worktree(root: &Path, config: &Config) -> Result<KeySet> {
        let mut set = KeySet::from_config(config)?;
        let dir = root.join(config::KEYS_DIR);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let bytes = std::fs::read(e.path())?;
                set.files
                    .insert((name.clone(), format!("{:x}", fnv(&bytes))));
                if let Some(fpr) = name.strip_suffix(".asc") {
                    set.pgp.insert(fpr.to_ascii_uppercase(), bytes);
                }
            }
        }
        Ok(set)
    }

    /// The key list a commit of the private repository carries. Empty when that commit has no
    /// `curtain.toml`.
    pub fn from_rev(root: &Path, rev: &str) -> Result<KeySet> {
        let Some(text) = git::try_git(root, ["show", &format!("{rev}:{}", config::FILE)]) else {
            return Ok(KeySet::default());
        };
        // An old revision's file is read for its keys only; it need not pass today's checks.
        let config: Config = toml::from_str(&text)
            .map_err(|e| anyhow!("{} at {}: {e}", config::FILE, git::short(rev)))?;
        let mut set = KeySet::from_config(&config)?;
        let listing = git::try_git(root, ["ls-tree", rev, &format!("{}/", config::KEYS_DIR)])
            .unwrap_or_default();
        for line in listing.lines() {
            // <mode> blob <id>\t<path>
            let Some((meta, path)) = line.split_once('\t') else {
                continue;
            };
            let id = meta.split_whitespace().nth(2).unwrap_or("").to_string();
            let name = path.rsplit('/').next().unwrap_or(path).to_string();
            if let Some(fpr) = name.strip_suffix(".asc") {
                let out = git::command(root)
                    .args(["cat-file", "blob", &id])
                    .output()?;
                set.pgp.insert(fpr.to_ascii_uppercase(), out.stdout);
            }
            set.files.insert((name, id));
        }
        Ok(set)
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.files.is_empty()
    }

    /// What must not change without a signature: who holds which key, and the key files.
    /// Compared between two commits, so the file ids must come from the same source.
    fn identity(&self) -> (Owners, &BTreeSet<(String, String)>) {
        (
            self.keys
                .iter()
                .map(|k| (k.owner.clone(), k.spec.clone()))
                .collect(),
            &self.files,
        )
    }

    fn ssh_owner(&self, principal: &str) -> Option<&Key> {
        self.keys
            .iter()
            .find(|k| matches!(k.spec, KeySpec::Ssh(_)) && k.owner == principal)
    }

    fn pgp_owner(&self, fpr: &str) -> Option<&Key> {
        self.keys
            .iter()
            .find(|k| matches!(&k.spec, KeySpec::Pgp(f) if f.eq_ignore_ascii_case(fpr)))
    }

    /// git's allowed-signers file. The principal is the contributor's name in `curtain.toml`.
    pub fn allowed_signers(&self) -> String {
        let mut out = String::new();
        for k in &self.keys {
            if let KeySpec::Ssh(key) = &k.spec {
                out.push_str(&format!("{} namespaces=\"git\" {key}\n", k.owner));
            }
        }
        out
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ *b as u64).wrapping_mul(0x100000001b3)
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Sig {
    /// The commit carries no signature.
    Unsigned,
    /// A valid signature by a listed key.
    Good { owner: String, human: bool },
    /// A signature that is invalid, or made by a key that is not listed.
    Unlisted(String),
}

impl Sig {
    pub fn by_human(&self) -> bool {
        matches!(self, Sig::Good { human: true, .. })
    }
}

pub struct Verifier {
    keys: KeySet,
    dir: tempfile::TempDir,
}

impl Verifier {
    pub fn new(keys: KeySet) -> Result<Verifier> {
        let dir = tempfile::Builder::new().prefix("curtain-").tempdir()?;
        std::fs::write(dir.path().join("allowed_signers"), keys.allowed_signers())?;
        let home = dir.path().join("gnupg");
        std::fs::create_dir(&home)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
        }
        for k in &keys.keys {
            let KeySpec::Pgp(fpr) = &k.spec else { continue };
            // A listed fingerprint whose key file is missing verifies nothing; `check` says so
            // when a signature by it turns up.
            let Some(armored) = keys.pgp.get(fpr) else {
                continue;
            };
            let file = dir.path().join(format!("{fpr}.asc"));
            std::fs::write(&file, armored)?;
            let out = Command::new("gpg")
                .arg("--homedir")
                .arg(&home)
                .args(["--batch", "--quiet", "--no-autostart", "--import"])
                .arg(&file)
                .stdin(Stdio::null())
                .output()
                .context("could not run gpg to load the listed PGP keys")?;
            if !out.status.success() {
                bail!(
                    "{} is not a PGP public key gpg can import: {}",
                    KeySpec::key_file(fpr),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
        }
        Ok(Verifier { keys, dir })
    }

    pub fn for_worktree(root: &Path, config: &Config) -> Result<Verifier> {
        Verifier::new(KeySet::from_worktree(root, config)?)
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("gnupg")
    }

    /// Verifies the signature of commit `sha` in the repository at `dir`.
    pub fn verify(&self, dir: &Path, sha: &str) -> Result<Sig> {
        let raw = git::git(dir, ["cat-file", "commit", sha])?;
        let header = raw.split("\n\n").next().unwrap_or("");
        let Some(sig_line) = header.lines().find(|l| l.starts_with("gpgsig")) else {
            return Ok(Sig::Unsigned);
        };
        let ssh = sig_line.contains("BEGIN SSH SIGNATURE");
        let out = git::command(dir)
            .env("GNUPGHOME", self.home())
            .arg("-c")
            .arg(format!(
                "gpg.ssh.allowedSignersFile={}",
                self.dir.path().join("allowed_signers").display()
            ))
            .args(["-c", "gpg.program=gpg", "-c", "log.showSignature=false"])
            .args(["log", "-1", "--format=%G?%x00%GP%x00%GS", sha])
            .stdin(Stdio::null())
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut f = text.trim_end().split('\0');
        let (status, primary, signer) = (
            f.next().unwrap_or(""),
            f.next().unwrap_or(""),
            f.next().unwrap_or(""),
        );
        let found = if ssh {
            // "G" with a principal means the key is in the allowed-signers file. A good
            // signature by any other key comes back as "U" with no principal.
            if status == "G" {
                self.keys.ssh_owner(signer)
            } else {
                None
            }
        } else if status == "G" || status == "U" {
            // The throwaway keyring assigns no trust, so a good PGP signature reads "U".
            self.keys.pgp_owner(primary)
        } else {
            None
        };
        Ok(match found {
            Some(k) => Sig::Good {
                owner: k.owner.clone(),
                human: k.human,
            },
            None => Sig::Unlisted(match status {
                "B" => "the signature is bad".into(),
                "X" | "Y" => "the signature or its key has expired".into(),
                "R" => "the signing key is revoked".into(),
                _ => format!(
                    "signed with {} key that is not listed in {}",
                    if ssh { "an SSH" } else { "a PGP" },
                    config::FILE
                ),
            }),
        })
    }
}

/// Checks that each commit of the private repository that changes the key list is signed by a
/// key that was listed before it. Returns one line per violation.
///
/// The first set of keys is trusted: a commit whose parent lists none needs no signature.
pub fn key_change_errors(root: &Path, base: Option<&str>, head: &str) -> Result<Vec<String>> {
    let range = match base {
        Some(b) => format!("{b}..{head}"),
        None => head.to_string(),
    };
    let keys_dir = format!("{}/", config::KEYS_DIR);
    let listed = git::git(
        root,
        [
            "rev-list",
            "--reverse",
            &range,
            "--",
            config::FILE,
            &keys_dir,
        ],
    )?;
    let mut errors = vec![];
    for sha in listed.lines().filter(|l| !l.is_empty()) {
        let after = KeySet::from_rev(root, sha)?;
        let parent = git::rev(root, &format!("{sha}^"));
        let before = match &parent {
            Some(p) => KeySet::from_rev(root, p)?,
            None => KeySet::default(),
        };
        if before.identity() == after.identity() || before.is_empty() {
            continue;
        }
        let verdict = Verifier::new(before)?.verify(root, sha)?;
        if !verdict.by_human() {
            let why = match verdict {
                Sig::Unsigned => "is not signed".to_string(),
                Sig::Good { owner, .. } => format!("is signed by {owner}, an agent"),
                Sig::Unlisted(why) => format!("is {why}"),
            };
            errors.push(format!(
                "{} changes the signing keys and {why}: a change to the key list must be \
                 signed by a person whose key was listed before it",
                git::short(sha)
            ));
        }
    }
    Ok(errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_specs() {
        assert_eq!(
            KeySpec::parse("pgp:0123 4567 89ab cdef 0123 4567 89AB CDEF 0123 4567").unwrap(),
            KeySpec::Pgp("0123456789ABCDEF0123456789ABCDEF01234567".into())
        );
        assert!(KeySpec::parse("pgp:ABCDEF12").is_err());
        assert_eq!(
            KeySpec::parse("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMq ada@laptop").unwrap(),
            KeySpec::Ssh("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMq".into())
        );
        assert!(KeySpec::parse("-----BEGIN PGP PUBLIC KEY BLOCK-----").is_err());
    }
}
