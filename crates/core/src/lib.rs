//! The rita core: what must be fast, must work with nothing else installed, or must be trusted.
//!
//! | Part | Module | Fails |
//! | --- | --- | --- |
//! | Event loop | [`engine`] | open for hints, closed for policy |
//! | Policy | [`policy`] | closed |
//! | Grants | [`grants`] | closed |
//! | Audit and receipts | `rita_store` and [`receipts`] | closed |
//! | Meter | [`meter`] | open |
//! | Secrets | [`secrets`] | closed |
//! | Plugin host | [`host`], [`manifest`] | open per plugin, closed for `required` |
//! | Profiles and switches | [`profile`] | closed |
//!
//! The core never imports a plugin. Built-in plugins reach it as [`host::Builtin`] values handed
//! to [`engine::Engine::new`] by the binary.

pub mod engine;
pub mod grants;
pub mod host;
pub mod manifest;
pub mod meter;
pub mod operator;
pub mod policy;
pub mod profile;
pub mod receipts;
pub mod secrets;
pub mod util;

pub use engine::{Answer, Asker, Engine, Options};

/// The version this core was built as (the release writes the tag's version into Cargo.toml first).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// True for a version before 1.0.0. Until then rita never blocks a prompt or a tool call: every deny
/// and every ask, whatever caused it (a rule, a plugin, a crash, a profile that does not load, a failed
/// preflight, the budget), is recorded as `shadow_deny` and shown as a warning, and the call goes
/// through. Blocking is a 1.0.0 feature, not a switch.
pub fn never_blocks(version: &str) -> bool {
    version.split(['.', '-', '+']).next() == Some("0")
}
pub use host::Builtin;
pub use util::Home;

#[cfg(test)]
mod tests {
    use super::never_blocks;

    #[test]
    fn nothing_blocks_before_1_0_0() {
        for v in ["0.1.0", "0.9.0", "0.10.3", "0.99.0-rc.1", "0.4.0+abc"] {
            assert!(never_blocks(v), "{v}");
        }
        for v in ["1.0.0", "1.0.0-rc.1", "2.3.4", "10.0.0"] {
            assert!(!never_blocks(v), "{v}");
        }
    }
}
