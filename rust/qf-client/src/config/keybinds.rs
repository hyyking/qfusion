//! Configurable keyboard, mouse-button, and wheel bindings.
//!
//! Bindings are stored as TOML under `[bindings]`, for example:
//!
//! ```toml
//! [bindings]
//! move_forward = "KeyW"
//! fire = "MouseLeft"
//! next_weapon = "WheelDown"
//! weapon_gunblade = "Digit1"
//! ```
//!
//! Older `[keys]` tables for character shortcuts remain supported. Bindings use physical
//! [`winit::keyboard::KeyCode`] names so they remain consistent across keyboard layouts.
//! Weapon slots follow [`qf_sim::combat::WeaponId::ALL`]: keys `1` through `9` select Gunblade,
//! Machinegun, Riotgun, Grenade Launcher, Rocket Launcher, Plasmagun, Lasergun, Electrobolt, and
//! Shockwave; `0` selects Instagun. The in-client editor shows each weapon name beside its key.
//!
//! # Example
//!
//! ```
//! use qf_client::config::keybinds::Keybinds;
//! use qf_client::command::ClientCommand;
//!
//! let (binds, warnings) = Keybinds::parse("[bindings]\nteam_menu = \"KeyT\"\nbogus = \"KeyX\"\n");
//! assert!(warnings.iter().any(|warning| warning.contains("unknown action")));
//! assert_eq!(binds.action_for("t"), Some(qf_client::config::keybinds::Action::TeamMenu));
//! assert_eq!(binds.command_for("t"), Some(ClientCommand::OpenTeamMenu));
//! ```

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

use crate::command::{ClientCommand, LoadoutMenuId};

/// Character-configurable client action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    /// Play the in-client test sound.
    SoundTest,
    /// Drop the bomb through the `drop` game command.
    DropBomb,
    /// Commit suicide through the `suicide` game command.
    Suicide,
    /// Open the loadout menu.
    LoadoutMenu,
    /// Open the team-selection menu.
    TeamMenu,
    /// Open the HUD settings screen.
    HudEditor,
}

impl Action {
    /// Every configurable action, in stable configuration and duplicate-check order.
    pub const ALL: [Action; 6] = [
        Action::SoundTest,
        Action::DropBomb,
        Action::Suicide,
        Action::LoadoutMenu,
        Action::TeamMenu,
        Action::HudEditor,
    ];

    /// TOML action name and textual key used by configuration diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Action::SoundTest => "sound_test",
            Action::DropBomb => "drop_bomb",
            Action::Suicide => "suicide",
            Action::LoadoutMenu => "loadout_menu",
            Action::TeamMenu => "team_menu",
            Action::HudEditor => "hud_editor",
        }
    }

    /// Legacy character key assigned when no override is present.
    pub fn default_key(self) -> char {
        match self {
            Action::SoundTest => 'b',
            Action::DropBomb => 'g',
            Action::Suicide => 'k',
            Action::LoadoutMenu => 'l',
            Action::TeamMenu => 'm',
            Action::HudEditor => 'h',
        }
    }
}

/// One rebindable client control.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BindingAction {
    MoveForward,
    MoveBackward,
    StrafeLeft,
    StrafeRight,
    Jump,
    Crouch,
    FlyUp,
    FlyDown,
    LookUp,
    LookDown,
    LookLeft,
    LookRight,
    Zoom,
    Scoreboard,
    Fire,
    Special,
    PreviousWeapon,
    NextWeapon,
    SelectWeapon(u8),
    Client(Action),
}

impl BindingAction {
    /// Every rebindable control, in stable display and configuration order.
    pub const ALL: [BindingAction; 34] = [
        BindingAction::MoveForward,
        BindingAction::MoveBackward,
        BindingAction::StrafeLeft,
        BindingAction::StrafeRight,
        BindingAction::Jump,
        BindingAction::Crouch,
        BindingAction::FlyUp,
        BindingAction::FlyDown,
        BindingAction::LookUp,
        BindingAction::LookDown,
        BindingAction::LookLeft,
        BindingAction::LookRight,
        BindingAction::Zoom,
        BindingAction::Scoreboard,
        BindingAction::Fire,
        BindingAction::Special,
        BindingAction::PreviousWeapon,
        BindingAction::NextWeapon,
        BindingAction::SelectWeapon(0),
        BindingAction::SelectWeapon(1),
        BindingAction::SelectWeapon(2),
        BindingAction::SelectWeapon(3),
        BindingAction::SelectWeapon(4),
        BindingAction::SelectWeapon(5),
        BindingAction::SelectWeapon(6),
        BindingAction::SelectWeapon(7),
        BindingAction::SelectWeapon(8),
        BindingAction::SelectWeapon(9),
        BindingAction::Client(Action::SoundTest),
        BindingAction::Client(Action::DropBomb),
        BindingAction::Client(Action::Suicide),
        BindingAction::Client(Action::LoadoutMenu),
        BindingAction::Client(Action::TeamMenu),
        BindingAction::Client(Action::HudEditor),
    ];

    /// Stable TOML name.
    pub fn name(self) -> &'static str {
        match self {
            BindingAction::MoveForward => "move_forward",
            BindingAction::MoveBackward => "move_backward",
            BindingAction::StrafeLeft => "strafe_left",
            BindingAction::StrafeRight => "strafe_right",
            BindingAction::Jump => "jump",
            BindingAction::Crouch => "crouch",
            BindingAction::FlyUp => "fly_up",
            BindingAction::FlyDown => "fly_down",
            BindingAction::LookUp => "look_up",
            BindingAction::LookDown => "look_down",
            BindingAction::LookLeft => "look_left",
            BindingAction::LookRight => "look_right",
            BindingAction::Zoom => "zoom",
            BindingAction::Scoreboard => "scoreboard",
            BindingAction::Fire => "fire",
            BindingAction::Special => "special",
            BindingAction::PreviousWeapon => "previous_weapon",
            BindingAction::NextWeapon => "next_weapon",
            BindingAction::SelectWeapon(0) => "weapon_gunblade",
            BindingAction::SelectWeapon(1) => "weapon_machinegun",
            BindingAction::SelectWeapon(2) => "weapon_riotgun",
            BindingAction::SelectWeapon(3) => "weapon_grenade_launcher",
            BindingAction::SelectWeapon(4) => "weapon_rocket_launcher",
            BindingAction::SelectWeapon(5) => "weapon_plasmagun",
            BindingAction::SelectWeapon(6) => "weapon_lasergun",
            BindingAction::SelectWeapon(7) => "weapon_electrobolt",
            BindingAction::SelectWeapon(8) => "weapon_shockwave",
            BindingAction::SelectWeapon(9) => "weapon_instagun",
            BindingAction::SelectWeapon(_) => "invalid_weapon",
            BindingAction::Client(action) => action.name(),
        }
    }

    /// Human-readable menu label.
    pub fn label(self) -> String {
        match self {
            BindingAction::MoveForward => "MOVE FORWARD".into(),
            BindingAction::MoveBackward => "MOVE BACKWARD".into(),
            BindingAction::StrafeLeft => "STRAFE LEFT".into(),
            BindingAction::StrafeRight => "STRAFE RIGHT".into(),
            BindingAction::Jump => "JUMP".into(),
            BindingAction::Crouch => "CROUCH".into(),
            BindingAction::FlyUp => "FLY UP".into(),
            BindingAction::FlyDown => "FLY DOWN".into(),
            BindingAction::LookUp => "LOOK UP".into(),
            BindingAction::LookDown => "LOOK DOWN".into(),
            BindingAction::LookLeft => "LOOK LEFT".into(),
            BindingAction::LookRight => "LOOK RIGHT".into(),
            BindingAction::Zoom => "ZOOM".into(),
            BindingAction::Scoreboard => "SCOREBOARD".into(),
            BindingAction::Fire => "FIRE".into(),
            BindingAction::Special => "SPECIAL".into(),
            BindingAction::PreviousWeapon => "PREVIOUS WEAPON".into(),
            BindingAction::NextWeapon => "NEXT WEAPON".into(),
            BindingAction::SelectWeapon(index @ 0..=9) => {
                let weapon = qf_sim::combat::WeaponId::ALL[index as usize];
                let slot = if index == 9 { 0 } else { index + 1 };
                let name = match weapon {
                    qf_sim::combat::WeaponId::Gunblade => "GUNBLADE",
                    qf_sim::combat::WeaponId::Machinegun => "MACHINEGUN",
                    qf_sim::combat::WeaponId::Riotgun => "RIOTGUN",
                    qf_sim::combat::WeaponId::GrenadeLauncher => "GRENADE LAUNCHER",
                    qf_sim::combat::WeaponId::RocketLauncher => "ROCKET LAUNCHER",
                    qf_sim::combat::WeaponId::Plasmagun => "PLASMAGUN",
                    qf_sim::combat::WeaponId::Lasergun => "LASERGUN",
                    qf_sim::combat::WeaponId::Electrobolt => "ELECTROBOLT",
                    qf_sim::combat::WeaponId::Shockwave => "SHOCKWAVE",
                    qf_sim::combat::WeaponId::Instagun => "INSTAGUN",
                };
                format!("{name} ({slot})")
            }
            BindingAction::SelectWeapon(_) => "INVALID WEAPON".into(),
            BindingAction::Client(action) => match action {
                Action::SoundTest => "TEST SOUND".into(),
                Action::DropBomb => "DROP BOMB".into(),
                Action::Suicide => "SUICIDE".into(),
                Action::LoadoutMenu => "LOADOUT MENU".into(),
                Action::TeamMenu => "TEAM MENU".into(),
                Action::HudEditor => "HUD SETTINGS".into(),
            },
        }
    }

    /// Default physical or mouse binding.
    pub fn default_binding(self) -> Binding {
        use BindingAction as B;
        match self {
            B::MoveForward => Binding::Keyboard(KeyCode::KeyW),
            B::MoveBackward => Binding::Keyboard(KeyCode::KeyS),
            B::StrafeLeft => Binding::Keyboard(KeyCode::KeyA),
            B::StrafeRight => Binding::Keyboard(KeyCode::KeyD),
            B::Jump => Binding::Keyboard(KeyCode::Space),
            B::Crouch => Binding::Keyboard(KeyCode::KeyC),
            B::FlyUp => Binding::Keyboard(KeyCode::KeyR),
            B::FlyDown => Binding::Keyboard(KeyCode::KeyF),
            B::LookUp => Binding::Keyboard(KeyCode::ArrowUp),
            B::LookDown => Binding::Keyboard(KeyCode::ArrowDown),
            B::LookLeft => Binding::Keyboard(KeyCode::ArrowLeft),
            B::LookRight => Binding::Keyboard(KeyCode::ArrowRight),
            B::Zoom => Binding::Shift,
            B::Scoreboard => Binding::Keyboard(KeyCode::Tab),
            B::Fire => Binding::Mouse(MouseButton::Left),
            B::Special => Binding::Mouse(MouseButton::Right),
            B::PreviousWeapon => Binding::WheelUp,
            B::NextWeapon => Binding::WheelDown,
            B::SelectWeapon(index @ 0..=8) => {
                Binding::Keyboard(digit_key_code(char::from(b'1' + index)))
            }
            B::SelectWeapon(9) => Binding::Keyboard(KeyCode::Digit0),
            B::SelectWeapon(_) => Binding::Keyboard(KeyCode::Digit0),
            B::Client(action) => Binding::Keyboard(
                char_key_code(action.default_key()).expect("default action keys are ASCII letters"),
            ),
        }
    }

    /// Return the legacy character action represented by this binding, if any.
    pub fn client_action(self) -> Option<Action> {
        match self {
            BindingAction::Client(action) => Some(action),
            _ => None,
        }
    }

    /// Return whether this control requires a held input rather than a one-shot press.
    fn is_held_control(self) -> bool {
        matches!(
            self,
            BindingAction::MoveForward
                | BindingAction::MoveBackward
                | BindingAction::StrafeLeft
                | BindingAction::StrafeRight
                | BindingAction::Jump
                | BindingAction::Crouch
                | BindingAction::FlyUp
                | BindingAction::FlyDown
                | BindingAction::LookUp
                | BindingAction::LookDown
                | BindingAction::LookLeft
                | BindingAction::LookRight
                | BindingAction::Zoom
                | BindingAction::Scoreboard
                | BindingAction::Fire
                | BindingAction::Special
        )
    }

    /// Return a weapon-selection digit for this action.
    pub fn weapon_digit(self) -> Option<char> {
        match self {
            BindingAction::SelectWeapon(index @ 0..=8) => Some(char::from(b'1' + index)),
            BindingAction::SelectWeapon(9) => Some('0'),
            _ => None,
        }
    }
}

/// A physical keyboard key, mouse button, or vertical wheel direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Binding {
    Keyboard(KeyCode),
    Mouse(MouseButton),
    WheelUp,
    WheelDown,
    /// Both Shift keys; used as the default zoom binding.
    Shift,
}

impl Binding {
    /// Format this binding for TOML.
    pub fn config_value(self) -> Option<String> {
        match self {
            Binding::Keyboard(code) => key_code_name(code).map(str::to_owned),
            Binding::Mouse(MouseButton::Left) => Some("MouseLeft".into()),
            Binding::Mouse(MouseButton::Right) => Some("MouseRight".into()),
            Binding::Mouse(MouseButton::Middle) => Some("MouseMiddle".into()),
            Binding::Mouse(MouseButton::Back) => Some("MouseBack".into()),
            Binding::Mouse(MouseButton::Forward) => Some("MouseForward".into()),
            Binding::Mouse(MouseButton::Other(number)) => Some(format!("MouseOther:{number}")),
            Binding::WheelUp => Some("WheelUp".into()),
            Binding::WheelDown => Some("WheelDown".into()),
            Binding::Shift => Some("Shift".into()),
        }
    }

    /// Parse a TOML binding value.
    pub fn parse_config_value(value: &str) -> Option<Self> {
        if let Some(code) = key_code_from_name(value) {
            return Some(Binding::Keyboard(code));
        }
        match value {
            "MouseLeft" => Some(Binding::Mouse(MouseButton::Left)),
            "MouseRight" => Some(Binding::Mouse(MouseButton::Right)),
            "MouseMiddle" => Some(Binding::Mouse(MouseButton::Middle)),
            "MouseBack" => Some(Binding::Mouse(MouseButton::Back)),
            "MouseForward" => Some(Binding::Mouse(MouseButton::Forward)),
            "WheelUp" => Some(Binding::WheelUp),
            "WheelDown" => Some(Binding::WheelDown),
            "Shift" => Some(Binding::Shift),
            _ => value
                .strip_prefix("MouseOther:")
                .and_then(|number| number.parse().ok())
                .map(|number| Binding::Mouse(MouseButton::Other(number))),
        }
    }

    /// Return a compact label for use in the keybinding menu.
    pub fn display_name(self) -> String {
        match self {
            Binding::Keyboard(KeyCode::ArrowUp) => "UP".into(),
            Binding::Keyboard(KeyCode::ArrowDown) => "DOWN".into(),
            Binding::Keyboard(KeyCode::ArrowLeft) => "LEFT".into(),
            Binding::Keyboard(KeyCode::ArrowRight) => "RIGHT".into(),
            Binding::Keyboard(KeyCode::Space) => "SPACE".into(),
            Binding::Keyboard(KeyCode::ShiftLeft) => "LEFT SHIFT".into(),
            Binding::Keyboard(KeyCode::ShiftRight) => "RIGHT SHIFT".into(),
            Binding::Keyboard(KeyCode::ControlLeft) => "LEFT CTRL".into(),
            Binding::Keyboard(KeyCode::ControlRight) => "RIGHT CTRL".into(),
            Binding::Keyboard(KeyCode::AltLeft) => "LEFT ALT".into(),
            Binding::Keyboard(KeyCode::AltRight) => "RIGHT ALT".into(),
            Binding::Keyboard(code) => key_code_name(code)
                .map(|name| {
                    name.strip_prefix("Key")
                        .or_else(|| name.strip_prefix("Digit"))
                        .unwrap_or(name)
                        .to_uppercase()
                })
                .unwrap_or_else(|| "UNSUPPORTED".into()),
            Binding::Mouse(MouseButton::Left) => "MOUSE 1".into(),
            Binding::Mouse(MouseButton::Right) => "MOUSE 2".into(),
            Binding::Mouse(MouseButton::Middle) => "MOUSE 3".into(),
            Binding::Mouse(MouseButton::Back) => "MOUSE BACK".into(),
            Binding::Mouse(MouseButton::Forward) => "MOUSE FORWARD".into(),
            Binding::Mouse(MouseButton::Other(number)) => format!("MOUSE {number}"),
            Binding::WheelUp => "WHEEL UP".into(),
            Binding::WheelDown => "WHEEL DOWN".into(),
            Binding::Shift => "SHIFT".into(),
        }
    }

    /// Return whether this binding overlaps another, including the aggregate Shift binding.
    pub fn conflicts_with(self, other: Self) -> bool {
        self == other
            || matches!(
                (self, other),
                (
                    Binding::Shift,
                    Binding::Keyboard(KeyCode::ShiftLeft | KeyCode::ShiftRight)
                ) | (
                    Binding::Keyboard(KeyCode::ShiftLeft | KeyCode::ShiftRight),
                    Binding::Shift
                )
            )
    }

    fn is_reserved(self) -> bool {
        matches!(
            self,
            Binding::Keyboard(
                KeyCode::Escape
                    | KeyCode::Enter
                    | KeyCode::F9
                    | KeyCode::F11
                    | KeyCode::Equal
                    | KeyCode::Minus
            )
        )
    }
}

macro_rules! key_code_names {
    ($($name:ident),+ $(,)?) => {
        fn key_code_name(code: KeyCode) -> Option<&'static str> {
            match code {
                $(KeyCode::$name => Some(stringify!($name)),)+
                _ => None,
            }
        }

        fn key_code_from_name(name: &str) -> Option<KeyCode> {
            match name {
                $(stringify!($name) => Some(KeyCode::$name),)+
                _ => None,
            }
        }
    };
}

key_code_names! {
    Backquote, Backslash, BracketLeft, BracketRight, Comma,
    Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    Equal, IntlBackslash, IntlRo, IntlYen,
    KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM,
    KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    Minus, Period, Quote, Semicolon, Slash,
    AltLeft, AltRight, Backspace, CapsLock, ContextMenu, ControlLeft, ControlRight,
    Enter, SuperLeft, SuperRight, ShiftLeft, ShiftRight, Space, Tab,
    Convert, KanaMode, Lang1, Lang2, Lang3, Lang4, Lang5, NonConvert,
    Delete, End, Help, Home, Insert, PageDown, PageUp,
    ArrowDown, ArrowLeft, ArrowRight, ArrowUp,
    NumLock, Numpad0, Numpad1, Numpad2, Numpad3, Numpad4, Numpad5, Numpad6,
    Numpad7, Numpad8, Numpad9, NumpadAdd, NumpadBackspace, NumpadClear,
    NumpadClearEntry, NumpadComma, NumpadDecimal, NumpadDivide, NumpadEnter,
    NumpadEqual, NumpadHash, NumpadMemoryAdd, NumpadMemoryClear, NumpadMemoryRecall,
    NumpadMemoryStore, NumpadMemorySubtract, NumpadMultiply, NumpadParenLeft,
    NumpadParenRight, NumpadStar, NumpadSubtract,
    Escape, Fn, FnLock, PrintScreen, ScrollLock, Pause,
    BrowserBack, BrowserFavorites, BrowserForward, BrowserHome, BrowserRefresh,
    BrowserSearch, BrowserStop, Eject, LaunchApp1, LaunchApp2, LaunchMail,
    MediaPlayPause, MediaSelect, MediaStop, MediaTrackNext, MediaTrackPrevious,
    Power, Sleep, AudioVolumeDown, AudioVolumeMute, AudioVolumeUp, WakeUp,
    Meta, Hyper, Turbo, Abort, Resume, Suspend, Again, Copy, Cut, Find, Open, Paste,
    Props, Select, Undo, Hiragana, Katakana,
    F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
    F13, F14, F15, F16, F17, F18, F19, F20, F21, F22, F23, F24,
    F25, F26, F27, F28, F29, F30, F31, F32, F33, F34, F35,
}

fn char_key_code(value: char) -> Option<KeyCode> {
    match value.to_ascii_lowercase() {
        'a' => Some(KeyCode::KeyA),
        'b' => Some(KeyCode::KeyB),
        'c' => Some(KeyCode::KeyC),
        'd' => Some(KeyCode::KeyD),
        'e' => Some(KeyCode::KeyE),
        'f' => Some(KeyCode::KeyF),
        'g' => Some(KeyCode::KeyG),
        'h' => Some(KeyCode::KeyH),
        'i' => Some(KeyCode::KeyI),
        'j' => Some(KeyCode::KeyJ),
        'k' => Some(KeyCode::KeyK),
        'l' => Some(KeyCode::KeyL),
        'm' => Some(KeyCode::KeyM),
        'n' => Some(KeyCode::KeyN),
        'o' => Some(KeyCode::KeyO),
        'p' => Some(KeyCode::KeyP),
        'q' => Some(KeyCode::KeyQ),
        'r' => Some(KeyCode::KeyR),
        's' => Some(KeyCode::KeyS),
        't' => Some(KeyCode::KeyT),
        'u' => Some(KeyCode::KeyU),
        'v' => Some(KeyCode::KeyV),
        'w' => Some(KeyCode::KeyW),
        'x' => Some(KeyCode::KeyX),
        'y' => Some(KeyCode::KeyY),
        'z' => Some(KeyCode::KeyZ),
        '0' | ')' => Some(KeyCode::Digit0),
        '1' | '!' => Some(KeyCode::Digit1),
        '2' | '@' => Some(KeyCode::Digit2),
        '3' | '#' => Some(KeyCode::Digit3),
        '4' | '$' => Some(KeyCode::Digit4),
        '5' | '%' => Some(KeyCode::Digit5),
        '6' | '^' => Some(KeyCode::Digit6),
        '7' | '&' => Some(KeyCode::Digit7),
        '8' | '*' => Some(KeyCode::Digit8),
        '9' | '(' => Some(KeyCode::Digit9),
        '`' | '~' => Some(KeyCode::Backquote),
        '\\' | '|' => Some(KeyCode::Backslash),
        '[' | '{' => Some(KeyCode::BracketLeft),
        ']' | '}' => Some(KeyCode::BracketRight),
        ',' | '<' => Some(KeyCode::Comma),
        '=' | '+' => Some(KeyCode::Equal),
        '-' | '_' => Some(KeyCode::Minus),
        '.' | '>' => Some(KeyCode::Period),
        '\'' | '"' => Some(KeyCode::Quote),
        ';' | ':' => Some(KeyCode::Semicolon),
        '/' | '?' => Some(KeyCode::Slash),
        _ => None,
    }
}

fn digit_key_code(digit: char) -> KeyCode {
    char_key_code(digit).unwrap_or(KeyCode::Digit0)
}

fn char_for_key_code(code: KeyCode) -> Option<char> {
    match code {
        KeyCode::KeyA => Some('a'),
        KeyCode::KeyB => Some('b'),
        KeyCode::KeyC => Some('c'),
        KeyCode::KeyD => Some('d'),
        KeyCode::KeyE => Some('e'),
        KeyCode::KeyF => Some('f'),
        KeyCode::KeyG => Some('g'),
        KeyCode::KeyH => Some('h'),
        KeyCode::KeyI => Some('i'),
        KeyCode::KeyJ => Some('j'),
        KeyCode::KeyK => Some('k'),
        KeyCode::KeyL => Some('l'),
        KeyCode::KeyM => Some('m'),
        KeyCode::KeyN => Some('n'),
        KeyCode::KeyO => Some('o'),
        KeyCode::KeyP => Some('p'),
        KeyCode::KeyQ => Some('q'),
        KeyCode::KeyR => Some('r'),
        KeyCode::KeyS => Some('s'),
        KeyCode::KeyT => Some('t'),
        KeyCode::KeyU => Some('u'),
        KeyCode::KeyV => Some('v'),
        KeyCode::KeyW => Some('w'),
        KeyCode::KeyX => Some('x'),
        KeyCode::KeyY => Some('y'),
        KeyCode::KeyZ => Some('z'),
        KeyCode::Digit0 => Some('0'),
        KeyCode::Digit1 => Some('1'),
        KeyCode::Digit2 => Some('2'),
        KeyCode::Digit3 => Some('3'),
        KeyCode::Digit4 => Some('4'),
        KeyCode::Digit5 => Some('5'),
        KeyCode::Digit6 => Some('6'),
        KeyCode::Digit7 => Some('7'),
        KeyCode::Digit8 => Some('8'),
        KeyCode::Digit9 => Some('9'),
        KeyCode::Backquote => Some('`'),
        KeyCode::Backslash => Some('\\'),
        KeyCode::BracketLeft => Some('['),
        KeyCode::BracketRight => Some(']'),
        KeyCode::Comma => Some(','),
        KeyCode::Equal => Some('='),
        KeyCode::Minus => Some('-'),
        KeyCode::Period => Some('.'),
        KeyCode::Quote => Some('\''),
        KeyCode::Semicolon => Some(';'),
        KeyCode::Slash => Some('/'),
        _ => None,
    }
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keys: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    bindings: BTreeMap<String, String>,
}

/// Effective bindings for the client's keyboard, mouse, and wheel controls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keybinds {
    bindings: BTreeMap<BindingAction, Binding>,
}

/// Builds the default bindings from [`BindingAction::ALL`].
impl Default for Keybinds {
    fn default() -> Self {
        Self {
            bindings: BindingAction::ALL
                .iter()
                .map(|action| (*action, action.default_binding()))
                .collect(),
        }
    }
}

impl Keybinds {
    /// Return the effective binding for an action.
    ///
    /// Missing in-memory entries use the action's default.
    pub fn binding(&self, action: BindingAction) -> Binding {
        self.bindings
            .get(&action)
            .copied()
            .unwrap_or_else(|| action.default_binding())
    }

    /// Assign a binding, swapping with the action that currently owns it.
    ///
    /// Wheel directions cannot be assigned to controls that require a held input. The returned
    /// action, when present, received the target action's previous binding.
    pub fn bind(
        &mut self,
        action: BindingAction,
        binding: Binding,
    ) -> Result<Option<BindingAction>, String> {
        if !BindingAction::ALL.contains(&action) {
            return Err("unknown action".into());
        }
        if binding.is_reserved() {
            return Err("that key is reserved for a global shortcut".into());
        }
        if let Binding::Keyboard(code) = binding
            && key_code_name(code).is_none()
        {
            return Err("that keyboard key is not supported".into());
        }
        if matches!(binding, Binding::WheelUp | Binding::WheelDown) && action.is_held_control() {
            return Err("the mouse wheel cannot be used for a held control".into());
        }

        let conflicts = BindingAction::ALL
            .into_iter()
            .filter(|candidate| *candidate != action)
            .filter(|candidate| self.binding(*candidate).conflicts_with(binding))
            .collect::<Vec<_>>();
        if conflicts.len() > 1 {
            return Err("that binding is already used by multiple controls".into());
        }
        let displaced = conflicts.first().copied();
        let previous = self.binding(action);
        self.bindings.insert(action, binding);
        if let Some(displaced) = displaced {
            self.bindings.insert(displaced, previous);
        }
        Ok(displaced)
    }

    /// Restore all default keyboard, mouse, and wheel bindings.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Find the action currently assigned to a physical key, mouse button, or wheel direction.
    pub fn action_for_binding(&self, binding: Binding) -> Option<BindingAction> {
        BindingAction::ALL
            .into_iter()
            .find(|action| self.binding(*action).conflicts_with(binding))
    }

    /// Find a binding action for a single printable character.
    ///
    /// This helper preserves support for the legacy `[keys]` format and callers that only have
    /// a logical character. Runtime input should prefer [`Self::action_for_binding`] with the
    /// physical key code.
    pub fn binding_action_for(&self, typed: &str) -> Option<BindingAction> {
        let mut chars = typed.chars();
        let code = char_key_code(chars.next()?.to_ascii_lowercase())?;
        if chars.next().is_some() {
            return None;
        }
        self.action_for_binding(Binding::Keyboard(code))
    }

    /// Return the legacy character for an action, or its previous default if it uses a non-text key.
    pub fn key(&self, action: Action) -> char {
        char_for_key_code(match self.binding(BindingAction::Client(action)) {
            Binding::Keyboard(code) => code,
            _ => return action.default_key(),
        })
        .unwrap_or_else(|| action.default_key())
    }

    /// Find the action for a single-character typed string.
    ///
    /// The input is ASCII-lowercased and must contain exactly one Unicode character.
    /// Two-character strings and characters without a binding return `None`.
    pub fn action_for(&self, typed: &str) -> Option<Action> {
        self.binding_action_for(typed)?.client_action()
    }

    /// Translate a typed character into the client's corresponding command.
    ///
    /// `drop` and `suicide` become free-form [`crate::command::ClientCommand::GameCommand`] values, while
    /// loadout, team, sound, and HUD editor actions map to their direct UI or session
    /// commands.
    pub fn command_for(&self, typed: &str) -> Option<ClientCommand> {
        self.command_for_action(BindingAction::Client(self.action_for(typed)?))
    }

    /// Translate a configurable client action into its command.
    pub fn command_for_action(&self, action: BindingAction) -> Option<ClientCommand> {
        match action.client_action()? {
            Action::SoundTest => Some(ClientCommand::PlayTestSound),
            Action::DropBomb => Some(ClientCommand::GameCommand {
                name: "drop".into(),
                args: String::new(),
            }),
            Action::Suicide => Some(ClientCommand::GameCommand {
                name: "suicide".into(),
                args: String::new(),
            }),
            Action::LoadoutMenu => Some(ClientCommand::OpenLoadoutMenu(LoadoutMenuId::Loadout)),
            Action::TeamMenu => Some(ClientCommand::OpenTeamMenu),
            Action::HudEditor => Some(ClientCommand::OpenHudSettings),
        }
    }

    /// Parse a TOML keybind document and collect recoverable warnings.
    ///
    /// New files use `[bindings]` and physical key names; old `[keys]` character entries remain
    /// supported. Conflicts swap the earlier binding according to [`BindingAction::ALL`] order.
    /// Broken TOML returns the defaults and one `invalid keybinds` warning.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let file: File = match toml::from_str(text) {
            Ok(file) => file,
            Err(error) => return (Self::default(), vec![format!("invalid keybinds: {error}")]),
        };
        let mut binds = Self::default();
        for name in file.keys.keys().chain(file.bindings.keys()) {
            if !BindingAction::ALL
                .into_iter()
                .any(|action| action.name() == name)
            {
                warnings.push(format!("unknown action `{name}`"));
            }
        }

        for action in BindingAction::ALL {
            let legacy = file.keys.get(action.name()).and_then(|value| {
                let mut chars = value.chars();
                match (chars.next(), chars.next()) {
                    (Some(character), None) if character.is_ascii_graphic() => {
                        char_key_code(character).map(Binding::Keyboard)
                    }
                    _ => None,
                }
            });
            if file.keys.contains_key(action.name()) && legacy.is_none() {
                warnings.push(format!(
                    "`{}`: expected one supported printable key in `[keys]`",
                    action.name()
                ));
            }

            let configured = file
                .bindings
                .get(action.name())
                .and_then(|value| Binding::parse_config_value(value));
            if file.bindings.contains_key(action.name()) && configured.is_none() {
                warnings.push(format!("`{}`: unsupported binding", action.name()));
            }
            let Some(binding) = configured.or(legacy) else {
                continue;
            };
            match binds.bind(action, binding) {
                Ok(Some(displaced)) => warnings.push(format!(
                    "`{}` conflicts with `{}`; their bindings were swapped",
                    action.name(),
                    displaced.name()
                )),
                Ok(None) => {}
                Err(error) => warnings.push(format!("`{}`: {error}", action.name())),
            }
        }
        (binds, warnings)
    }

    /// Load keybinds from [`crate::config::paths::keybinds_path`], or return defaults.
    ///
    /// If no platform config directory can be resolved, this method skips filesystem access
    /// and returns defaults.  If the file is absent, [`Self::load`] also uses defaults.
    pub fn load_default() -> (Self, Vec<String>) {
        match crate::config::paths::keybinds_path() {
            Some(path) => Self::load(&path),
            None => (Self::default(), Vec::new()),
        }
    }

    /// Load and parse keybinds from an explicit path.
    ///
    /// A missing file silently yields defaults.  Read errors and TOML errors yield defaults
    /// plus a warning string containing the path or TOML diagnostic.
    pub fn load(path: &Path) -> (Self, Vec<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (Self::default(), Vec::new())
            }
            Err(error) => (
                Self::default(),
                vec![format!("{}: {error}", path.display())],
            ),
        }
    }

    /// Write all effective bindings as TOML, creating the parent directory if necessary.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bindings = BindingAction::ALL
            .into_iter()
            .filter_map(|action| {
                self.binding(action)
                    .config_value()
                    .map(|value| (action.name().to_owned(), value))
            })
            .collect();
        let file = File {
            keys: BTreeMap::new(),
            bindings,
        };
        let text = toml::to_string_pretty(&file)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_map_back_to_actions() {
        let binds = Keybinds::default();
        for action in Action::ALL {
            assert_eq!(
                binds.action_for(&action.default_key().to_string()),
                Some(action)
            );
        }
        assert_eq!(binds.action_for("M"), Some(Action::TeamMenu));
        assert_eq!(binds.action_for("mm"), None);
        assert_eq!(binds.action_for("z"), None);
    }

    #[test]
    fn commands_map_to_client_commands() {
        let binds = Keybinds::default();
        assert_eq!(binds.command_for("b"), Some(ClientCommand::PlayTestSound));
        assert_eq!(
            binds.command_for("g"),
            Some(ClientCommand::GameCommand {
                name: "drop".into(),
                args: String::new()
            })
        );
        assert_eq!(
            binds.command_for("l"),
            Some(ClientCommand::OpenLoadoutMenu(LoadoutMenuId::Loadout))
        );
    }

    #[test]
    fn overrides_apply_and_unknown_is_warned() {
        let (binds, warnings) =
            Keybinds::parse("[bindings]\nteam_menu = \"KeyT\"\nbogus = \"KeyX\"\n");
        assert_eq!(binds.action_for("t"), Some(Action::TeamMenu));
        assert_eq!(binds.action_for("m"), None);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn full_bindings_and_legacy_character_bindings_load() {
        let (binds, warnings) = Keybinds::parse(
            "[bindings]\nmove_forward = \"KeyI\"\nfire = \"MouseMiddle\"\nweapon_rocket_launcher = \"KeyV\"\n[keys]\nteam_menu = \"T\"\n",
        );
        assert!(warnings.is_empty());
        assert_eq!(
            binds.binding(BindingAction::MoveForward),
            Binding::Keyboard(KeyCode::KeyI)
        );
        assert_eq!(
            binds.binding(BindingAction::Fire),
            Binding::Mouse(MouseButton::Middle)
        );
        assert_eq!(
            binds.binding(BindingAction::SelectWeapon(4)),
            Binding::Keyboard(KeyCode::KeyV)
        );
        assert_eq!(binds.action_for("t"), Some(Action::TeamMenu));
    }

    #[test]
    fn conflicting_bindings_swap_and_invalid_bindings_are_reported() {
        let (binds, warnings) = Keybinds::parse(
            "[bindings]\nmove_forward = \"KeyS\"\nfire = \"Escape\"\njump = \"WheelUp\"\n",
        );
        assert_eq!(
            binds.binding(BindingAction::MoveForward),
            Binding::Keyboard(KeyCode::KeyS)
        );
        assert_eq!(
            binds.binding(BindingAction::MoveBackward),
            Binding::Keyboard(KeyCode::KeyW)
        );
        assert_eq!(
            binds.binding(BindingAction::Fire),
            Binding::Mouse(MouseButton::Left)
        );
        assert_eq!(
            binds.binding(BindingAction::Jump),
            Binding::Keyboard(KeyCode::Space)
        );
        assert_eq!(warnings.len(), 3);
    }

    #[test]
    fn binding_assignments_swap_and_reject_reserved_or_held_wheel_controls() {
        let mut binds = Keybinds::default();
        assert_eq!(
            binds
                .bind(BindingAction::MoveForward, Binding::Keyboard(KeyCode::KeyS))
                .unwrap(),
            Some(BindingAction::MoveBackward)
        );
        assert_eq!(
            binds.binding(BindingAction::MoveBackward),
            Binding::Keyboard(KeyCode::KeyW)
        );
        assert!(
            binds
                .bind(BindingAction::Fire, Binding::Keyboard(KeyCode::Escape))
                .is_err()
        );
        assert!(binds.bind(BindingAction::Jump, Binding::WheelUp).is_err());
    }

    #[test]
    fn saved_bindings_round_trip() {
        let path = std::env::temp_dir().join(format!(
            "qf-keybinds-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut binds = Keybinds::default();
        binds
            .bind(BindingAction::MoveForward, Binding::Keyboard(KeyCode::KeyI))
            .unwrap();
        binds.save(&path).unwrap();
        let (loaded, warnings) = Keybinds::load(&path);
        assert!(warnings.is_empty());
        assert_eq!(loaded, binds);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn duplicates_and_invalid_legacy_values_are_reported() {
        let (binds, warnings) =
            Keybinds::parse("[keys]\nteam_menu = \"l\"\nloadout_menu = \"\"\nsuicide = \"ab\"\n");
        assert_eq!(binds.key(Action::LoadoutMenu), 'm');
        assert_eq!(binds.key(Action::TeamMenu), 'l');
        assert_eq!(binds.key(Action::Suicide), 'k');
        assert_eq!(warnings.len(), 3);
    }

    #[test]
    fn broken_toml_gives_defaults() {
        let (binds, warnings) = Keybinds::parse("[keys");
        assert_eq!(binds, Keybinds::default());
        assert_eq!(warnings.len(), 1);
    }
}
