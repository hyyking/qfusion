//! User configuration paths, audio settings, and configurable input bindings.
//!
//! [`crate::config::keybinds`] loads TOML keyboard, mouse, and wheel bindings and translates inputs into
//! [`crate::command::ClientCommand`] values.  [`crate::config::paths`] derives the platform-specific
//! QFusion configuration directory and the HUD, audio, and keybind file locations.

/// Persistent master-volume settings.
pub mod audio;

/// Character-key binding definitions and loading helpers.
pub mod keybinds;

/// Platform-specific QFusion configuration paths.
pub mod paths;
