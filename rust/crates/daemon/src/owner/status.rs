//! `hypr-computer status`: each connected agent, named as on its live view,
//! and whether it is working, stopped or taken over. It changes nothing.

use domain::control::Reply;
use domain::stop::Run;
use domain::takeover::{Control, Request};
use domain::view::title;

use super::State;

impl State {
    pub(super) fn status(&self) -> Reply {
        let mut lines: Vec<String> = self
            .sessions
            .iter()
            .filter_map(|(id, live)| {
                let stop = self.stops.get(id)?;
                let taken = self
                    .takeovers
                    .get(id)
                    .is_some_and(|t| matches!(t.control, Control::Taking | Control::User));
                let waiting_reason = (self.takeovers.request(id) == Some(Request::Pending))
                    .then(|| {
                        live.takeover_request
                            .as_ref()
                            .map(|req| req.reason.as_str())
                    })
                    .flatten();
                // Stopped wins over taken over: it is what keeps the agent
                // from going on once the user hands back.
                let state = if stop.run != Run::Running {
                    "stopped".to_owned()
                } else if taken {
                    "taken over".to_owned()
                } else if let Some(reason) = waiting_reason {
                    format!("waiting for takeover ({reason})")
                } else {
                    "working".to_owned()
                };
                Some(format!(
                    "{}: {state}",
                    title(live.name.as_deref().unwrap_or(""), id)
                ))
            })
            .collect();
        if lines.is_empty() {
            lines.push("No agent is working.".to_owned());
        }
        if self.stops.stop_new() {
            lines.push(
                "Agents that start are stopped too, until `hypr-computer resume`.".to_owned(),
            );
        }
        Reply::Done(lines.join("\n"))
    }
}
