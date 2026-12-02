//! Built-in knowledge of the common coding agents: how to recognise each one in a commit, and
//! which instruction file each one reads.

pub struct Preset {
    pub name: &'static str,
    /// Matches the agent in an author, a committer, or the value of an attribution trailer.
    pub identity: &'static [&'static str],
    /// Marks where an attribution line of this agent starts in a commit message. The text from
    /// the match to the next marker (or the end of the line) is the agent's.
    pub message: &'static [&'static str],
    /// Text removed wherever it appears in a message, such as a bare session link.
    pub strip: &'static [&'static str],
}

pub const PRESETS: &[Preset] = &[
    Preset {
        name: "claude",
        identity: &[r"(?i)\bclaude\b", r"(?i)anthropic"],
        message: &[
            r"(?i)claude-session:",
            r"(?i)(?:\x{1F916}[ \t]*)?generated with \[?claude",
        ],
        strip: &[r"(?i)\S*claude\.ai/code\S*"],
    },
    Preset {
        name: "copilot",
        identity: &[r"(?i)copilot"],
        message: &[],
        strip: &[],
    },
    Preset {
        name: "codex",
        identity: &[r"(?i)\bcodex\b", r"(?i)openai", r"(?i)chatgpt"],
        message: &[r"(?i)(?:\x{1F916}[ \t]*)?generated with \[?(?:openai )?codex"],
        strip: &[r"(?i)\S*chatgpt\.com/codex\S*"],
    },
    Preset {
        name: "cursor",
        identity: &[
            r"(?i)\bcursor ?agent\b",
            r"(?i)@cursor\.(?:com|sh)",
            r"(?i)\bcursor <",
        ],
        message: &[],
        strip: &[],
    },
    Preset {
        name: "gemini",
        identity: &[r"(?i)\bgemini\b", r"(?i)google-labs-jules"],
        message: &[r"(?i)(?:\x{1F916}[ \t]*)?generated with \[?gemini"],
        strip: &[],
    },
    Preset {
        name: "devin",
        identity: &[
            r"(?i)devin-ai-integration",
            r"(?i)@devin\.ai",
            r"(?i)\bdevin ai\b",
        ],
        message: &[],
        strip: &[],
    },
];

/// Identities that are a tool whatever its name: never a public author.
pub const GENERIC_IDENTITY: &[&str] = &[r"(?i)\bllm\b", r"(?i)\bai <", r"(?i)\bai agent\b"];

/// A trailer key that credits someone for a commit. A message is split at these, so an
/// agent's trailer is found even when a message was written on one line.
pub const CREDIT_TRAILER: &str =
    r"(?i)\b(?:co-authored-by|assisted-by|generated-by|signed-off-by):";

pub fn names() -> Vec<&'static str> {
    PRESETS.iter().map(|p| p.name).collect()
}

pub fn get(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.name == name)
}

/// Agents that leave a trace in this private repository: an instruction file of theirs.
pub fn detect_in_repo(root: &std::path::Path) -> Vec<&'static str> {
    let has = |p: &str| root.join(p).exists();
    let mut found = vec![];
    if has("CLAUDE.md") || has(".claude") {
        found.push("claude");
    }
    if has(".github/copilot-instructions.md") {
        found.push("copilot");
    }
    if has(".cursor") || has(".cursorrules") {
        found.push("cursor");
    }
    if has("GEMINI.md") || has(".gemini") {
        found.push("gemini");
    }
    if has(".codex") {
        found.push("codex");
    }
    found
}
