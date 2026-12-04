//! Recognising AI attribution, and applying each agent's policy to a commit message.
//!
//! The same scan serves the commit-msg hook, which rewrites a message, and `curtain check`,
//! which reports what a rewrite would have removed.
use crate::config::{Config, Kind, Policy};
use crate::presets::{self, CREDIT_TRAILER, GENERIC_IDENTITY};
use anyhow::Result;
use regex::Regex;

pub struct Agent {
    pub name: String,
    pub policy: Policy,
    pub public_committer: bool,
    /// "Name <email>" this agent commits under when it is a public committer.
    pub public: Option<String>,
    identity: Vec<Regex>,
    message: Vec<Regex>,
    strip: Vec<Regex>,
    /// The project's own patterns for this agent: tested against the author, the committer
    /// and each line of a message.
    user: Vec<Regex>,
}

pub struct Agents {
    pub agents: Vec<Agent>,
    pub replacement: Option<String>,
    credit: Regex,
}

/// The name of the catch-all entry for a tool that names no product.
pub const GENERIC_NAME: &str = "ai";

/// A stretch of a message line that is one agent's attribution.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub start: usize,
    pub end: usize,
    pub agent: usize,
}

fn compile(list: &[&str]) -> Vec<Regex> {
    list.iter()
        .map(|p| Regex::new(p).expect("built-in pattern"))
        .collect()
}

impl Agents {
    pub fn from_config(config: &Config) -> Result<Agents> {
        let mut agents = vec![];
        for (name, c) in config.agents() {
            let preset = presets::get(name);
            let mut user = vec![];
            for p in &c.patterns {
                user.push(Regex::new(p)?);
            }
            agents.push(Agent {
                name: name.clone(),
                policy: config.policy_of(c),
                public_committer: c.public_committer,
                public: c.public.clone(),
                identity: preset.map(|p| compile(p.identity)).unwrap_or_default(),
                message: preset.map(|p| compile(p.message)).unwrap_or_default(),
                strip: preset.map(|p| compile(p.strip)).unwrap_or_default(),
                user,
            });
        }
        // The presets stay active for agents nobody listed, so the first session with a new
        // tool does not publish its trailer.
        for p in presets::PRESETS {
            let listed = config
                .contributors
                .get(p.name)
                .is_some_and(|c| c.kind == Kind::Agent);
            if !listed {
                agents.push(Agent {
                    name: p.name.to_string(),
                    policy: config.attribution.unlisted_agents,
                    public_committer: false,
                    public: None,
                    identity: compile(p.identity),
                    message: compile(p.message),
                    strip: compile(p.strip),
                    user: vec![],
                });
            }
        }
        // A tool under no particular name ("AI <...>", "LLM") is an agent nobody listed.
        if !agents.iter().any(|a| a.name == GENERIC_NAME) {
            agents.push(Agent {
                name: GENERIC_NAME.to_string(),
                policy: config.attribution.unlisted_agents,
                public_committer: false,
                public: None,
                identity: compile(GENERIC_IDENTITY),
                message: vec![],
                strip: vec![],
                user: vec![],
            });
        }
        Ok(Agents {
            agents,
            replacement: config.attribution.replacement_trailer.clone(),
            credit: Regex::new(CREDIT_TRAILER).expect("built-in pattern"),
        })
    }

    /// The agent an author or committer string names, if any.
    pub fn identity(&self, who: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| {
            a.public.as_deref() == Some(who)
                || a.identity.iter().chain(&a.user).any(|r| r.is_match(who))
        })
    }

    fn is_replacement_line(&self, line: &str) -> bool {
        self.replacement
            .as_deref()
            .is_some_and(|n| line.trim().eq_ignore_ascii_case(n.trim()))
    }

    /// Every stretch of `line` that is some agent's attribution, in order, not overlapping.
    pub fn scan(&self, line: &str) -> Vec<Hit> {
        if self.is_replacement_line(line) {
            return vec![];
        }
        // Markers: where a credit trailer starts, and where an agent's own line starts.
        let mut marks: Vec<(usize, Option<usize>)> = self
            .credit
            .find_iter(line)
            .map(|m| (m.start(), None))
            .collect();
        for (i, a) in self.agents.iter().enumerate() {
            for r in &a.message {
                marks.extend(r.find_iter(line).map(|m| (m.start(), Some(i))));
            }
        }
        marks.sort();
        marks.dedup_by_key(|m| m.0);
        let mut hits: Vec<Hit> = vec![];
        let mut credit_spans: Vec<(usize, usize)> = vec![];
        for (n, (start, owner)) in marks.iter().enumerate() {
            let end = marks.get(n + 1).map(|m| m.0).unwrap_or(line.len());
            let seg = &line[*start..end];
            match owner {
                Some(agent) => hits.push(Hit {
                    start: *start,
                    end,
                    agent: *agent,
                }),
                None => {
                    credit_spans.push((*start, end));
                    let value = seg.split_once(':').map(|x| x.1).unwrap_or("");
                    let named = self.agents.iter().position(|a| {
                        a.identity.iter().any(|r| r.is_match(value))
                            || a.user.iter().any(|r| r.is_match(seg))
                    });
                    if let Some(agent) = named {
                        hits.push(Hit {
                            start: *start,
                            end,
                            agent,
                        });
                    }
                }
            }
        }
        let inside = |hits: &[Hit], at: usize| hits.iter().any(|h| h.start <= at && at < h.end);
        // A project's own pattern outside a credit trailer claims the whole line.
        for (i, a) in self.agents.iter().enumerate() {
            for r in &a.user {
                if let Some(m) = r.find(line)
                    && !credit_spans
                        .iter()
                        .any(|(s, e)| *s <= m.start() && m.start() < *e)
                    && !inside(&hits, m.start())
                {
                    return vec![Hit {
                        start: 0,
                        end: line.len(),
                        agent: i,
                    }];
                }
            }
        }
        for (i, a) in self.agents.iter().enumerate() {
            for r in &a.strip {
                for m in r.find_iter(line) {
                    if !inside(&hits, m.start()) {
                        hits.push(Hit {
                            start: m.start(),
                            end: m.end(),
                            agent: i,
                        });
                    }
                }
            }
        }
        hits.sort_by_key(|h| h.start);
        hits
    }

    /// Applies the policies to a whole commit message: drops what `drop` and `replace` agents
    /// wrote, adds the one replacement line when a `replace` agent was credited, and leaves `keep`
    /// agents and people alone.
    pub fn rewrite(&self, text: &str) -> String {
        let mut replacement_needed = false;
        let mut out: Vec<String> = vec![];
        for line in text.replace("\r\n", "\n").split('\n') {
            if line.starts_with('#') {
                out.push(line.to_string());
                continue;
            }
            if self.is_replacement_line(line) {
                replacement_needed = true;
                continue;
            }
            let mut kept = String::new();
            let mut at = 0;
            for h in self.scan(line) {
                let policy = self.agents[h.agent].policy;
                if policy == Policy::Keep || h.start < at {
                    continue;
                }
                replacement_needed |= policy == Policy::Replace;
                kept.push_str(&line[at..h.start]);
                at = h.end;
            }
            kept.push_str(&line[at..]);
            let kept = kept.trim_end();
            if !kept.trim().is_empty() || line.trim().is_empty() {
                out.push(kept.to_string());
            }
        }
        // Squeeze the blank lines a removal leaves behind.
        let mut squeezed: Vec<String> = vec![];
        for line in out {
            if line.is_empty() && squeezed.last().is_some_and(|l| l.is_empty()) {
                continue;
            }
            squeezed.push(line);
        }
        while squeezed.last().is_some_and(|l| l.is_empty()) {
            squeezed.pop();
        }
        if replacement_needed && let Some(replacement) = &self.replacement {
            let trailer = Regex::new(r"^[\w-]+: \S").expect("built-in pattern");
            let after_trailer =
                squeezed.len() > 1 && squeezed.last().is_some_and(|l| trailer.is_match(l));
            if !after_trailer {
                squeezed.push(String::new());
            }
            squeezed.push(replacement.clone());
        }
        let mut s = squeezed.join("\n");
        s.push('\n');
        s
    }

    /// Message lines that still carry attribution a policy forbids: (line number, agent, text).
    pub fn findings(&self, message: &str) -> Vec<(usize, &Agent, String)> {
        let mut found = vec![];
        for (n, line) in message.lines().enumerate() {
            if let Some(h) = self
                .scan(line)
                .into_iter()
                .find(|h| self.agents[h.agent].policy != Policy::Keep)
            {
                found.push((n + 1, &self.agents[h.agent], line.trim().to_string()));
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "https://claude.ai/code/session_01AbCdEfGh";

    fn agents(extra: &str) -> Agents {
        let text = format!(
            "version = 1\n[tree.public]\npath = \"public\"\nupstream = \"u\"\n\
             [contributors.ada]\nkind = \"human\"\npublic = \"Ada <ada@acme.example>\"\n{extra}"
        );
        Agents::from_config(&Config::parse(&text).unwrap()).unwrap()
    }

    fn drop(msg: &str) -> String {
        agents("").rewrite(msg)
    }

    #[test]
    fn co_author_trailer_with_a_model_name() {
        let got =
            drop("Fix the parser\n\nCo-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>\n");
        assert_eq!(got, "Fix the parser\n");
    }

    #[test]
    fn co_author_and_session_trailers() {
        let msg = format!(
            "Fix the parser\n\nBody line.\n\nCo-Authored-By: Claude <noreply@anthropic.com>\nClaude-Session: {S}\n"
        );
        assert_eq!(drop(&msg), "Fix the parser\n\nBody line.\n");
    }

    #[test]
    fn generated_with_footer_and_bare_link() {
        let msg = format!(
            "Fix the parser\n\n\u{1F916} Generated with [Claude Code](https://claude.com/claude-code)\n\n{S}\n"
        );
        assert_eq!(drop(&msg), "Fix the parser\n");
    }

    #[test]
    fn a_human_co_author_is_kept() {
        let msg = "Fix the parser\n\nCo-authored-by: Grace Hopper <grace@acme.example>\n\
                   Co-Authored-By: Claude <noreply@anthropic.com>\n";
        assert_eq!(
            drop(msg),
            "Fix the parser\n\nCo-authored-by: Grace Hopper <grace@acme.example>\n"
        );
    }

    #[test]
    fn a_message_given_on_one_line() {
        let msg = format!(
            "Fix the parser Co-authored-by: Grace Hopper <grace@acme.example> \
             Co-Authored-By: Claude <noreply@anthropic.com> Claude-Session: {S}\n"
        );
        assert_eq!(
            drop(&msg),
            "Fix the parser Co-authored-by: Grace Hopper <grace@acme.example>\n"
        );
    }

    #[test]
    fn a_link_inside_a_sentence_is_cut_out_alone() {
        let msg = format!("Fix the parser\n\nSee {S} for the reasoning.\n");
        assert_eq!(drop(&msg), "Fix the parser\n\nSee  for the reasoning.\n");
    }

    #[test]
    fn prose_that_names_an_agent_is_left_alone() {
        let msg = "Add the claude preset\n\nCopilot and Gemini get one too.\n";
        assert_eq!(drop(msg), msg);
        assert!(agents("").findings(msg).is_empty());
    }

    #[test]
    fn unlisted_agents_are_dropped_by_default() {
        let msg = "Fix\n\nCo-authored-by: Copilot <175728472+Copilot@users.noreply.github.com>\n";
        assert_eq!(drop(msg), "Fix\n");
    }

    #[test]
    fn replace_uses_the_one_line() {
        let a = agents(
            "[contributors.claude]\nkind = \"agent\"\nattribution = \"replace\"\n\
             [attribution]\nreplacement_trailer = \"Co-authored-by: AI <ai@acme.example>\"\n",
        );
        let msg =
            format!("Fix\n\nCo-Authored-By: Claude <noreply@anthropic.com>\nClaude-Session: {S}\n");
        let once = a.rewrite(&msg);
        assert_eq!(once, "Fix\n\nCo-authored-by: AI <ai@acme.example>\n");
        assert_eq!(a.rewrite(&once), once, "a second pass changes nothing");
        assert!(a.findings(&once).is_empty());
        let with_human = "Fix\n\nCo-authored-by: Grace <g@acme.example>\nCo-Authored-By: Claude <x@anthropic.com>\n";
        assert_eq!(
            a.rewrite(with_human),
            "Fix\n\nCo-authored-by: Grace <g@acme.example>\nCo-authored-by: AI <ai@acme.example>\n"
        );
    }

    #[test]
    fn keep_leaves_the_agent_and_still_drops_the_others() {
        let a = agents("[contributors.claude]\nkind = \"agent\"\nattribution = \"keep\"\n");
        let msg = "Fix\n\nCo-Authored-By: Claude <noreply@anthropic.com>\nCo-authored-by: Copilot <c@github.com>\n";
        assert_eq!(
            a.rewrite(msg),
            "Fix\n\nCo-Authored-By: Claude <noreply@anthropic.com>\n"
        );
    }

    #[test]
    fn a_projects_own_patterns() {
        let a = agents(
            "[contributors.housebot]\nkind = \"agent\"\n\
             patterns = ['housebot@acme\\.example', '(?i)^Drafted-by: housebot']\n",
        );
        let msg = "Fix\n\nDrafted-by: Housebot 3\nCo-authored-by: Housebot <housebot@acme.example>\n\
                   Co-authored-by: Grace <g@acme.example>\n";
        assert_eq!(
            a.rewrite(msg),
            "Fix\n\nCo-authored-by: Grace <g@acme.example>\n"
        );
        assert!(a.identity("Housebot <housebot@acme.example>").is_some());
        assert_eq!(a.findings(msg).len(), 2);
    }

    #[test]
    fn identities() {
        let a = agents("");
        assert_eq!(
            a.identity("Claude <noreply@anthropic.com>").unwrap().name,
            "claude"
        );
        assert_eq!(
            a.identity("copilot-swe-agent[bot] <1+Copilot@users.noreply.github.com>")
                .unwrap()
                .name,
            "copilot"
        );
        assert!(a.identity("Devin Booker <devin@acme.example>").is_none());
        assert!(a.identity("Ada <ada@acme.example>").is_none());
        assert_eq!(a.identity("AI <noreply@acme.example>").unwrap().name, "ai");
        assert_eq!(
            a.rewrite("Fix\n\nCo-authored-by: AI <noreply+norm@overpay.com>\n"),
            "Fix\n"
        );
    }

    #[test]
    fn comment_lines_and_crlf() {
        assert_eq!(drop("Fix\r\n\r\nBody\r\n"), "Fix\n\nBody\n");
        assert_eq!(
            drop("Fix\n# Co-authored-by: Claude <a@b>\n"),
            "Fix\n# Co-authored-by: Claude <a@b>\n"
        );
    }
}
