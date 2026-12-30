//! Only Claude questions can opt in to named connector lookups. Plans and
//! default questions always use the fully tool-disabled client.
const BUILT_INS: &str = concat!(
    "Agent,Task,Artifact,ArtifactComments,ArtifactData,AskUserQuestion,Bash,CronCreate,CronDelete,",
    "DesignSync,Edit,EnterPlanMode,EnterWorktree,ExitPlanMode,ExitWorktree,Glob,Grep,ListAgents,Monitor,NotebookEdit,",
    "PowerShell,PublishPlugin,PushNotification,Read,RemoteTrigger,ReportFindings,ScheduleWakeup,SendMessage,",
    "ShareOnboardingGuide,Skill,TaskStop,TodoWrite,WebFetch,WebSearch,Workflow,Write"
);

pub(super) struct Sources(Vec<String>);

impl Sources {
    pub(super) fn parse(names: &str) -> Option<Self> {
        if names.len() > 256 || names.chars().any(char::is_control) {
            return None;
        }
        let mut unique: Vec<String> = Vec::new();
        for name in names.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let bytes = name.as_bytes();
            if bytes.len() > 48
                || !bytes[0].is_ascii_alphanumeric()
                || !bytes
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || b" ._-".contains(c))
            {
                return None;
            }
            if unique.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                continue;
            }
            if unique.len() == 5 {
                return None;
            }
            unique.push(name.into());
        }
        Some(Self(unique))
    }

    pub(super) fn enabled(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn flags(&self) -> [String; 4] {
        let mut allowed = Vec::new();
        let mut denied = vec![BUILT_INS.to_owned()];
        for name in &self.0 {
            let server = name.replace(['.', ' '], "_");
            let extra = (!name.to_ascii_lowercase().starts_with("claude.ai "))
                .then(|| format!("claude_ai_{server}"));
            for server in [Some(server), extra].into_iter().flatten() {
                let prefix = format!("mcp__{server}__");
                for verb in [
                    "get*", "list*", "search*", "find*", "read*", "fetch*", "lookup*", "*_search",
                    "*-search",
                ] {
                    allowed.push(format!("{prefix}{verb}"));
                }
                for verb in ["Create", "Update", "Delete", "Remove", "Send", "Write"] {
                    let lower = verb.to_ascii_lowercase();
                    denied.push(format!("{prefix}*_{lower}*"));
                    denied.push(format!("{prefix}*-{lower}*"));
                    denied.push(format!("{prefix}*{verb}*"));
                }
            }
        }
        [
            "--allowedTools".into(),
            allowed.join(","),
            "--disallowedTools".into(),
            denied.join(","),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exactly_named_lookups_and_no_builtin_writes() {
        let sources = Sources::parse(" Atlassian, atlassian, claude.ai HubSpot, ").unwrap();
        assert_eq!(sources.0.len(), 2);
        let [_, allow, _, deny] = sources.flags();
        let allows = |expected| allow.split(',').any(|item| item == expected);
        assert!(allows("mcp__claude_ai_Atlassian__get*"));
        assert!(allows("mcp__Atlassian__search*"));
        assert!(allows("mcp__claude_ai_HubSpot__*_search"));
        assert!(!allow.contains("mcp__HubSpot__"));
        assert!(
            allow
                .split(',')
                .all(|entry| entry.starts_with("mcp__") && !entry.ends_with("__*"))
        );
        for tool in [
            "Bash",
            "PowerShell",
            "Agent",
            "Read",
            "Write",
            "WebSearch",
            "mcp__claude_ai_Atlassian__*_create*",
            "mcp__claude_ai_HubSpot__*-send*",
        ] {
            assert!(deny.split(',').any(|entry| entry == tool));
        }
        assert!(!Sources::parse("").unwrap().enabled());
        for invalid in [
            "one,two,three,four,five,six",
            "--tools",
            "bad*",
            "bad\nname",
            "bad;name",
            &"a".repeat(49),
        ] {
            assert!(Sources::parse(invalid).is_none());
        }
    }
}
