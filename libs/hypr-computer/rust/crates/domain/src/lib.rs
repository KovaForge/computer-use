//! hypr-computer's state and the rules that change it.
//!
//! Pure: no I/O, no async, no clock reads, no dependency on another workspace
//! crate. Everything the rules need from the outside world comes in as an
//! argument. `rust/tests/tests/architecture.rs` enforces this.
#![forbid(unsafe_code)]

/// Defines a plain, visible 1..=64 ASCII folder-name newtype and its `BadName` error.
macro_rules! plain_name {
    ($name:ident, $err:ident, $kind:literal) => {
        const MAX_LEN: usize = 64;

        /// 1 to 64 ASCII letters, digits, '.', '_' and '-', starting with a letter or digit.
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// The name, if `name` follows the rule.
            pub fn parse(name: &str) -> Result<Self, $err> {
                let starts_well = name
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphanumeric());
                let holds_only_allowed = name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
                if starts_well && holds_only_allowed && name.len() <= MAX_LEN {
                    Ok(Self(name.to_owned()))
                } else {
                    Err($err(()))
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        /// Why a string isn't a valid name (never repeats the input).
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $err(());

        impl std::fmt::Display for $err {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(
                    f,
                    concat!(
                        "a ",
                        $kind,
                        "'s name is 1 to {} ASCII letters, digits, '.', '_' and '-', \
                         starting with a letter or a digit"
                    ),
                    MAX_LEN
                )
            }
        }

        impl std::error::Error for $err {}
    };
}

pub mod channel;
pub mod control;
pub mod desktop;
pub mod lifecycle;
pub mod limits;
pub mod notice;
pub mod paths;
pub mod profiles;
pub mod session;
pub mod stop;
pub mod takeover;
pub mod view;
pub mod workflows;

pub use session::{EndReason, Gone, SessionId, Sessions, Stepped};
