//! The daemon's requests: read from stdin, answered on stdout, in the format
//! in `screen::protocol`.

use std::io::{self, BufRead, Write};

use ports::Action;
use screen::protocol::{Reply, Request, Status};
use smithay::reexports::calloop::channel::Sender;

use crate::clipboard::ClipboardRead;
use crate::state::State;

/// A request, or the line that wasn't one.
pub type Incoming = Result<Request, String>;

/// Passes each line of `input` to the event loop until it ends.
pub fn read(input: impl BufRead, to_loop: &Sender<Incoming>) {
    for line in input.lines() {
        let Ok(line) = line else { return };
        let request = Request::parse(&line).ok_or(line);
        if to_loop.send(request).is_err() {
            return;
        }
    }
}

fn act(state: &mut State, action: Action) -> Result<(), String> {
    match action {
        Action::Move(to) => {
            state.move_pointer(to)?;
            state.note_agent_move(to);
            Ok(())
        }
        Action::Click { at, button, count } => {
            state.click(at, button, count)?;
            state.note_agent_click(at, button, count);
            Ok(())
        }
        Action::Type(text) => state.type_text(&text),
        Action::Key(combo) => state.press_keys(&combo),
        Action::KeyHold { .. } => Err("a held key comes as a keydown and a keyup".to_owned()),
        Action::Scroll { at, down, right } => {
            state.scroll(at, down, right)?;
            state.note_agent_scroll(at);
            Ok(())
        }
        Action::Drag { .. } => Err("a drag comes as a press, moves and a release".to_owned()),
        Action::DragHold { .. } => Err("a held drag comes as a press and moves".to_owned()),
        Action::MouseDown { at, button } => {
            state.press_button(at, button)?;
            state.note_agent_press(at);
            Ok(())
        }
        Action::MouseUp { at, button } => {
            state.release_button(at, button)?;
            state.note_agent_release_at(at);
            Ok(())
        }
    }
}

/// Gives an input, and answers `done` with how many times apps had drawn by
/// then, or why the input couldn't be given.
fn give(
    state: &mut State,
    out: &mut impl Write,
    input: impl FnOnce(&mut State) -> Result<(), String>,
) -> io::Result<()> {
    // Apps can't have drawn a response yet: they get the input once this
    // turn of the event loop flushes it.
    let reply = match input(state) {
        Ok(()) => {
            state.input_given();
            Reply::Done(state.commits)
        }
        Err(why) => Reply::Error(why),
    };
    out.write_all(reply.line().as_bytes())
}

/// Answers one request. `Err` only if the answer can't be written: the
/// daemon is gone.
pub fn answer(state: &mut State, request: Incoming, out: &mut impl Write) -> io::Result<()> {
    match request {
        Ok(Request::Screenshot) => match state.screenshot() {
            Ok(png) => {
                out.write_all(Reply::Png(png.len()).line().as_bytes())?;
                out.write_all(&png)?;
            }
            Err(why) => out.write_all(Reply::Error(why).line().as_bytes())?,
        },
        Ok(Request::Status) => {
            let status = Status {
                windows: state.windows_drawn,
                commits: state.commits,
                idle: state.last_commit.elapsed(),
                unread: state.input_unread(),
                front: state.front_pid(),
                refused: state.refused,
                renderer: state.backend.renderer(),
                dmabuf_commits: state.dmabuf_commits,
            };
            out.write_all(Reply::Status(status).line().as_bytes())?;
        }
        Ok(Request::Act(action)) => give(state, out, |state| act(state, action))?,
        Ok(Request::Press(at)) => give(state, out, |state| {
            state.press(at)?;
            state.note_agent_press(at);
            Ok(())
        })?,
        Ok(Request::Moves(points)) => give(state, out, |state| {
            for to in points {
                state.move_pointer(to)?;
                state.note_agent_move(to);
            }
            Ok(())
        })?,
        Ok(Request::Release(at)) => give(state, out, |state| {
            state.release(at)?;
            state.note_agent_release(at);
            Ok(())
        })?,
        Ok(Request::KeyDown(combo)) => give(state, out, |state| state.key_down(&combo))?,
        Ok(Request::KeyUp(combo)) => give(state, out, |state| state.key_up(&combo))?,
        Ok(Request::Crop { left, top, side }) => match state.crop_rgba(left, top, side) {
            Ok(rgba) => {
                out.write_all(Reply::Raw(rgba.len()).line().as_bytes())?;
                out.write_all(&rgba)?;
            }
            Err(why) => out.write_all(Reply::Error(why).line().as_bytes())?,
        },
        Ok(Request::Windows) => {
            let json = state.window_list();
            out.write_all(Reply::Json(json.len()).line().as_bytes())?;
            out.write_all(&json)?;
        }
        Ok(Request::FocusWindow(id)) => give(state, out, |state| state.focus_window(id))?,
        Ok(Request::View(title)) => {
            // Not input: the app has nothing new to read.
            let reply = match state.open_view(&title) {
                Ok(()) => Reply::Done(state.commits),
                Err(why) => Reply::Error(why),
            };
            out.write_all(reply.line().as_bytes())?;
        }
        Ok(Request::CloseView) => {
            state.release_view("released by agent");
            out.write_all(Reply::Done(state.commits).line().as_bytes())?;
        }
        Ok(Request::ReleaseButtons) => {
            if state.held_buttons.is_empty() {
                out.write_all(Reply::Done(state.commits).line().as_bytes())?;
            } else {
                give(state, out, |state| {
                    state.release_agent_buttons();
                    Ok(())
                })?;
            }
        }
        Ok(Request::GetClipboard) => match state.begin_get_clipboard() {
            ClipboardRead::Ready(json) => {
                out.write_all(Reply::Json(json.len()).line().as_bytes())?;
                out.write_all(&json)?;
            }
            ClipboardRead::Pending => return Ok(()),
            ClipboardRead::Error(why) => {
                out.write_all(Reply::Error(why).line().as_bytes())?;
            }
        },
        Ok(Request::SetClipboard(text)) => {
            // Not pointer/keyboard input: the app has nothing new to ack.
            let reply = match state.set_agent_clipboard(text) {
                Ok(()) => Reply::Done(state.commits),
                Err(why) => Reply::Error(why),
            };
            out.write_all(reply.line().as_bytes())?;
        }
        Err(line) => {
            let why = format!("unknown request {line:?}");
            out.write_all(Reply::Error(why).line().as_bytes())?;
        }
    }
    out.flush()
}
