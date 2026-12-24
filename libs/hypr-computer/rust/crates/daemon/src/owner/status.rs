//! `hypr-computer status`: each connected agent, named as on its live view,
//! and whether it is working, stopped or taken over. It changes nothing.

use domain::control::Reply;
use domain::stop::Run;
use domain::takeover::Control;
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
                // Stopped wins over taken over: it is what keeps the agent
                // from going on once the user hands back.
                let state = if stop.run != Run::Running {
                    "stopped"
                } else if taken {
                    "taken over"
                } else {
                    "working"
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
