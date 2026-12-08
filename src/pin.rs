//! `curtain pin`: record the curtain release this project runs, with its checksums.
use crate::config::{self, Tool};
use anyhow::{Context, Result, anyhow};
use std::path::Path;
use std::process::Command;
use toml_edit::{DocumentMut, Item, Table};

/// "<sha256>  curtain-<target>" lines, as the release workflow publishes them.
pub fn parse_sums(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (sum, name) = (f.next()?, f.next()?);
            let target = name.trim_start_matches('*').strip_prefix("curtain-")?;
            (sum.len() == 64 && sum.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| (target.to_string(), sum.to_lowercase()))
        })
        .collect()
}

pub fn run(root: &Path, version: Option<&str>) -> Result<()> {
    let version = version.unwrap_or(config::VERSION).trim_start_matches('v');
    let path = root.join(config::FILE);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let mut doc: DocumentMut = text.parse().map_err(|e| anyhow!("{}: {e}", config::FILE))?;
    let releases = Tool {
        releases: doc
            .get("curtain")
            .and_then(|t| t.get("releases"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        ..Tool::default()
    }
    .releases_repo()
    .to_string();
    let custom = std::env::var("CURTAIN_RELEASE_URL")
        .ok()
        .filter(|s| !s.is_empty());
    let base = custom
        .clone()
        .unwrap_or_else(|| format!("https://github.com/{releases}/releases/download"));
    let url = format!("{base}/v{version}/SHA256SUMS");
    // A private repository serves release assets only to a GitHub login: try `gh`
    // (its own login, or GH_TOKEN) first, then the plain URL.
    let tag = format!("v{version}");
    let via_gh = || {
        Command::new("gh")
            .args(["release", "download", &tag, "--repo"])
            .arg(&releases)
            .args(["--pattern", "SHA256SUMS", "--output", "-"])
            .stderr(std::process::Stdio::null())
            .output()
    };
    let via_curl = || {
        Command::new("curl")
            .args(["-fsSL", "--retry", "2", &url])
            .output()
    };
    let read = |out: std::io::Result<std::process::Output>| match out {
        Ok(o) if o.status.success() => parse_sums(&String::from_utf8_lossy(&o.stdout)),
        _ => vec![],
    };
    let mut sums = if custom.is_none() {
        read(via_gh())
    } else {
        vec![]
    };
    if sums.is_empty() {
        sums = read(via_curl());
    }
    if !doc.as_table().contains_key("curtain") {
        doc.as_table_mut()
            .insert("curtain", Item::Table(Table::new()));
    }
    let tool = doc["curtain"]
        .as_table_mut()
        .ok_or_else(|| anyhow!("[curtain] is not a table"))?;
    tool.insert("version", toml_edit::value(version));
    let mut table = Table::new();
    for (target, sum) in &sums {
        table.insert(target, toml_edit::value(sum.as_str()));
    }
    tool.insert("sha256", Item::Table(table));
    std::fs::write(&path, doc.to_string())?;
    if sums.is_empty() {
        eprintln!(
            "curtain pin: pinned {version}, but could not read its checksums from {url}.\n\
             Until [curtain.sha256] is filled in, .curtain/install.sh refuses to download a \
             binary; CI and agent sessions need curtain {version} installed another way.{}",
            if custom.is_none() {
                "\nIf the release exists and its repository is private, log in with `gh auth \
                 login` (or set GH_TOKEN) and run `curtain pin` again."
            } else {
                ""
            }
        );
    } else {
        println!(
            "curtain pin: {version} with {} checksum(s) in {}",
            sums.len(),
            config::FILE
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn sums() {
        let a = "a".repeat(64);
        let text = format!(
            "{a}  curtain-x86_64-unknown-linux-musl\n{a} *curtain-aarch64-apple-darwin\nnot a line\n"
        );
        let got = super::parse_sums(&text);
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].0, "aarch64-apple-darwin");
    }
}
