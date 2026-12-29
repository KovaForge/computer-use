//! hypr-computer's MCP tools.
//!
//! One file per tool in this directory, each declared below with `mod` and
//! listed once in `registry::TOOLS`. Nothing outside this crate can call a
//! tool directly: the only way in is [`Registry::call`], the one guard every
//! tool call passes through. `rust/tests/tests/architecture.rs` fails if a file here
//! isn't registered.
#![forbid(unsafe_code)]

mod args;
mod mismatch;
mod recording;
mod registry;
mod settle;
mod workflow;

// One line per tool (rustfmt keeps them sorted):
mod batch;
mod click;
mod controls;
mod desktop_input;
mod desktop_screenshot;
mod desktop_windows;
mod downloads;
mod drag;
mod focus_window;
mod forget_workflow;
mod key;
mod launch_app;
mod mouse_down;
mod mouse_up;
mod r#move;
mod open_url;
mod press_control;
mod read_clipboard;
mod read_screen;
mod release_screen;
mod request_takeover;
mod run_workflow;
mod save_workflow;
mod screenshot;
mod scroll;
mod tab;
mod tabs;
mod r#type;
mod wait_for;
mod windows;

pub use mismatch::{differing, looks_same};
pub use recording::{RecordedStep, Recording, Reference};
pub use registry::{
    Admit, Call, CallError, Content, Outcome, Refusal, Registry, ToolOutput, ToolSpec,
};
pub use settle::Settle;
