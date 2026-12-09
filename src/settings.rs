//! `curtain config get|set|unset`: change one setting of curtain.toml through a command, so
//! nobody needs to edit the file by hand. Every change is checked by parsing the whole config
//! before it is written, and the generated files are regenerated from the result.
use crate::config::{self, Config, Repo};
use crate::init;
use anyhow::{Result, anyhow, bail};
use toml_edit::{DocumentMut, Item, Table, Value};

/// Every key a user may set, with `*` for a name chosen by the user (a tree, a contributor).
/// Keep in step with the structs in config.rs.
const KEYS: &[&str] = &[
    "curtain.releases",
    "tree.*.path",
    "tree.*.staging_prefix",
    "tree.*.upstream",
    "tree.*.upstream_push",
    "tree.*.trunk",
    "tree.*.release_lines",
    "tree.*.release_pointer",
    "tree.*.protected",
    "contributors.*.kind",
    "contributors.*.public",
    "contributors.*.aliases",
    "contributors.*.patterns",
    "contributors.*.attribution",
    "contributors.*.signing_keys",
    "contributors.*.public_committer",
    "attribution.default",
    "attribution.unlisted_agents",
    "attribution.replacement_trailer",
    "rules.committer_matches_author",
    "rules.dates_match",
    "rules.tracker_refs",
    "rules.private_names",
    "rules.hide_private_repo",
    "rules.forbid_patterns",
    "rules.forbid_paths",
    "rules.warn_paths",
    "rules.content_skip_paths",
    "signing.require",
    "agents.files",
    "land.approval",
    "sync.schedule",
    "keys.staging_environment",
    "keys.staging_secret",
    "keys.publish_environment",
    "keys.publish_secret",
];

/// The key's parts, once it is known to be settable.
fn parts(key: &str) -> Result<Vec<&str>> {
    let parts: Vec<&str> = key.split('.').collect();
    if matches!(key, "version" | "curtain.version") || key.starts_with("curtain.sha256") {
        bail!(
            "{key} is set by `curtain update [VERSION]` (or `curtain pin`), which records the checksums with it"
        );
    }
    let known = KEYS.iter().any(|k| {
        let k: Vec<&str> = k.split('.').collect();
        k.len() == parts.len()
            && k.iter()
                .zip(&parts)
                .all(|(k, p)| !p.is_empty() && (*k == "*" || k == p))
    });
    if !known {
        bail!(
            "{key} is not a curtain setting. The settings are:\n  {}",
            KEYS.join("\n  ")
        );
    }
    Ok(parts)
}

/// A value as TOML (`true`, `3`, `["a", "b"]`, `"x"`), or else the text itself as a string.
fn value(text: &str) -> Value {
    format!("v = {text}")
        .parse::<DocumentMut>()
        .ok()
        .and_then(|d| d.get("v").and_then(Item::as_value).cloned())
        .unwrap_or_else(|| Value::from(text))
}

fn load() -> Result<(Repo, DocumentMut)> {
    let repo = Repo::open()?;
    let path = repo.root.join(config::FILE);
    let doc = std::fs::read_to_string(&path)?
        .parse::<DocumentMut>()
        .map_err(|e| anyhow!("{}: {e}", config::FILE))?;
    Ok((repo, doc))
}

pub fn get(key: &str) -> Result<()> {
    let parts = parts(key)?;
    let (_, doc) = load()?;
    let mut item = doc.as_item();
    for p in &parts {
        item = item
            .get(p)
            .ok_or_else(|| anyhow!("{key} is not set in {} (its default applies)", config::FILE))?;
    }
    match item.as_value() {
        Some(Value::String(s)) => println!("{}", s.value()),
        Some(v) => println!("{}", v.to_string().trim()),
        None => println!("{}", item.to_string().trim()),
    }
    Ok(())
}

pub fn set(key: &str, text: Option<&str>) -> Result<()> {
    let parts = parts(key)?;
    let (repo, mut doc) = load()?;
    let (last, tables) = parts.split_last().expect("a key has parts");
    let mut t = doc.as_table_mut();
    for p in tables {
        if !t.contains_key(p) {
            if text.is_none() {
                println!("curtain config: {key} is not set");
                return Ok(());
            }
            t.insert(p, Item::Table(Table::new()));
        }
        t = t[*p]
            .as_table_mut()
            .ok_or_else(|| anyhow!("{p} in {key} is not a table in {}", config::FILE))?;
    }
    match text {
        Some(text) => {
            t.insert(last, Item::Value(value(text)));
        }
        None => {
            t.remove(last);
        }
    }
    let new = config::with_header(&doc.to_string());
    Config::parse(&new).map_err(|e| anyhow!("{key} not changed: {e:#}"))?;
    let path = repo.root.join(config::FILE);
    std::fs::write(&path, &new)?;
    match text {
        Some(_) => println!("curtain config: set {key}"),
        None => println!("curtain config: removed {key} (its default applies)"),
    }
    init::regenerate(&Repo::open()?)?;
    println!(
        "Review and commit {} and the regenerated files.",
        config::FILE
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys() {
        assert!(super::parts("rules.dates_match").is_ok());
        assert!(super::parts("tree.public.trunk").is_ok());
        assert!(super::parts("contributors.ada.public").is_ok());
        assert!(super::parts("rules.dates_matchx").is_err());
        assert!(super::parts("tree..trunk").is_err());
        assert!(super::parts("curtain.version").is_err());
        assert!(super::parts("curtain.sha256.x86_64-unknown-linux-musl").is_err());
    }

    #[test]
    fn values() {
        assert_eq!(super::value("false").as_bool(), Some(false));
        assert_eq!(
            super::value("[\"a\", \"b\"]").as_array().map(|a| a.len()),
            Some(2)
        );
        assert_eq!(
            super::value("fathom-x/curtain-internal").as_str(),
            Some("fathom-x/curtain-internal")
        );
        assert_eq!(super::value("\"quoted\"").as_str(), Some("quoted"));
    }

    /// Every key is a field of the config: setting each one parses back without losing it.
    #[test]
    fn every_key_names_a_field() {
        let src = include_str!("config.rs");
        for key in super::KEYS {
            let field = key.rsplit('.').next().unwrap();
            assert!(
                src.contains(&format!("pub {field}:")),
                "{key}: no field {field} in config.rs"
            );
        }
    }
}
