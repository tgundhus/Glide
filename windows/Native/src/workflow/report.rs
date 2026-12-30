use super::{CANCELLED, CHANGED, cancelled};
use std::sync::atomic::AtomicBool;

// Request-scoped only. Keep count summaries and verification warnings, never
// arbitrary intermediate results such as control names or note contents.
#[derive(Default)]
pub(super) struct Report(Vec<String>);

impl Report {
    pub(super) fn agenda(&mut self, day: &str, observed: Result<Vec<String>, String>) -> String {
        let summary = observed
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| v.join("\n"))
            .unwrap_or_else(|| match day {
                "tomorrow" => {
                    "Tomorrow is selected. I couldn’t verify the appointment count.".into()
                }
                _ => "Today is open. I couldn’t verify the number of appointments.".into(),
            });
        self.remember(summary)
    }

    pub(super) fn browser(&mut self) -> String {
        self.remember("Opened the browser. Page load unverified.".into())
    }

    fn remember(&mut self, summary: String) -> String {
        if !self.0.contains(&summary) {
            self.0.push(summary.clone());
        }
        summary
    }

    pub(super) fn finish(
        mut self,
        outcome: Result<String, String>,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        cancelled(stop)?;
        if self.0.is_empty() {
            return outcome;
        }
        match outcome {
            Ok(last) => {
                if !self.0.contains(&last) {
                    self.0.push(last);
                }
                Ok(self.0.join("\n"))
            }
            Err(error) if matches!(error.as_str(), CANCELLED | CHANGED) => Err(error),
            Err(error) => Err(format!("{error}\n{}", self.0.join("\n"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: &str = "I dag ser jeg 2 tidsblokker i én kalender.";

    #[test]
    fn opening_an_app_does_not_replace_the_calendar_results() {
        let mut report = Report::default();
        report.agenda("today", Ok(vec![TODAY.into()]));
        report.agenda("tomorrow", Err("private provider detail".into()));
        let result = report
            .finish(Ok("Notepad".into()), &AtomicBool::new(false))
            .unwrap();
        assert_eq!(
            result,
            format!(
                "{TODAY}\nTomorrow is selected. I couldn’t verify the appointment count.\nNotepad"
            )
        );
    }

    #[test]
    fn a_final_agenda_or_page_warning_is_not_repeated() {
        let mut report = Report::default();
        let warning = report.browser();
        report.browser();
        let last = report.agenda("today", Ok(vec![TODAY.into()]));
        let result = report.finish(Ok(last), &AtomicBool::new(false)).unwrap();
        assert_eq!(result, format!("{warning}\n{TODAY}"));
    }

    #[test]
    fn later_failure_preserves_warning_but_not_after_stop_or_focus_loss() {
        for (cancel, reason, expected) in [
            (
                false,
                "Couldn’t open the app.",
                "Couldn’t open the app.\nToday is open. I couldn’t verify the number of appointments.",
            ),
            (true, "Couldn’t open the app.", CANCELLED),
            (false, CANCELLED, CANCELLED),
            (false, CHANGED, CHANGED),
        ] {
            let mut report = Report::default();
            report.agenda("today", Ok(vec![]));
            let result = report.finish(Err(reason.into()), &AtomicBool::new(cancel));
            assert_eq!(result.err().as_deref(), Some(expected));
        }
    }
}
