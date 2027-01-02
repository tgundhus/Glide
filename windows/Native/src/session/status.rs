//! Local diagnostics. Do not probe an account, sample the desktop or list any names.
use super::{Host, LocalModel, Reply, executor, voice};

pub(super) fn matches(command: &str) -> bool {
    matches!(
        command.trim_end_matches(['.', '?']),
        "glide status"
            | "show glide status"
            | "status for glide"
            | "vis glide-status"
            | "glide-status"
    )
}

impl Host {
    pub(super) fn status(&mut self) -> Reply {
        self.chat.clear();
        self.app_subject = Default::default();
        self.refresh_catalog();
        self.model.get(&self.dir, self.prefs.anonymous);
        let state = match &self.model {
            LocalModel::Ready(client) if client.multilingual() => "English + multilingual ready",
            LocalModel::Ready(_) => "English ready · add multilingual in Downloads",
            LocalModel::Starting(_) => "Starting…",
            _ => "Unavailable · check Downloads",
        };
        let actions = if executor::Executor::continuation(&mut self.helper).is_some() {
            "Ready"
        } else {
            "Will restart on next command"
        };
        let speech = voice::status(&self.dir);
        let apps = if self.pending.is_some() {
            "Indexing apps…".to_string()
        } else {
            format!("{} apps indexed", self.catalog.indexed_count())
        };
        let provider = match self.prefs.provider_name.as_str() {
            "" => "Off",
            configured => configured,
        };
        let privacy = if self.prefs.anonymous {
            " · Anonymous mode"
        } else {
            ""
        };
        Reply::Done(format!(
            "Glide {}{privacy}\nVeya {}  ·  {state}\nActions  ·  {actions}  ·  {apps}\nVoice  ·  {speech}\nProvider setting  ·  {provider}",
            env!("CARGO_PKG_VERSION"),
            include_str!("../../../VEYA_VERSION").trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn status_is_an_exact_local_command() {
        for command in ["glide status", "vis glide-status.", "status for glide?"] {
            assert!(super::matches(command));
        }
        for other in [
            "status",
            "glide status and quit",
            "show glide status to bob",
        ] {
            assert!(!super::matches(other));
        }
    }
}
