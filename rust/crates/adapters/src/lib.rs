//! Real implementations of the traits in `ports`: the system clock and the
//! user's desktop, and its notification service; and the saved browser
//! profiles and workflows on disk.
//! FORK PATCH: #2: also the user's real desktop, for the desktop tools.
#![forbid(unsafe_code)]

mod clock;
mod desktop;
mod hyprland;
mod notifications;
pub mod profiles;
mod store;
mod user_desktop;
pub mod workflows;

pub use clock::SystemClock;
pub use desktop::desktop;
pub use notifications::{notifications, session_bus};
pub use user_desktop::user_desktop;
