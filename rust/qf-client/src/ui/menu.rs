//! Immediate-mode menu toolkit drawn on the HUD [`qf_render::canvas::Canvas`].
//!
//! Pure layout, hit-testing and input handling (no window or GPU types). A menu never touches
//! gameplay state: it returns [`crate::ui::menu::UiAction`] values that the client applies at a frame boundary.
// Screens added by later PRs build on the full toolkit surface.
//!
//! # Example
//!
//! ```
//! use qf_client::ui::menu::{Menu, MenuKey, UiAction};
//!
//! let mut menu = Menu::pause();
//! menu.open();
//! assert_eq!(menu.key(MenuKey::Activate), Some(UiAction::ResumeGame));
//! assert_eq!(menu.key(MenuKey::Back), Some(UiAction::ResumeGame));
//! ```
#![allow(dead_code)]

use std::cell::Cell;
use std::time::Instant;

use crate::command::{FrontendCommand, FrontendPage, InputContext, TeamChoice};
use crate::config::keybinds::{BindingAction, Keybinds};
use crate::session::GametypeKind;
use qf_render::canvas::{Canvas, HudModelDraw, Screen};

use super::style;

/// Menu action alias for a queued [`crate::command::ClientCommand`].
pub type UiAction = crate::command::ClientCommand;

/// Session snapshot fields used to construct the lobby/in-game menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LobbyMenuContext {
    /// Active gametype used for title and available menu actions.
    pub gametype: GametypeKind,
    /// Match state text such as warmup, countdown, playing, or postmatch.
    pub match_state: String,
    /// Current team choice used for team menus.
    pub team_choice: TeamChoice,
    /// Whether the local player is currently spectating.
    pub is_spectating: bool,
    /// Whether readiness controls should be shown.
    pub can_ready: bool,
    /// Whether the current player is ready.
    pub is_ready: bool,
    /// Whether the active gametype declares any schema-driven options.
    pub has_options: bool,
}

/// Logical menu navigation operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuKey {
    /// Move to the previous item, wrapping at the menu boundary.
    Up,
    /// Move to the next item, wrapping at the menu boundary.
    Down,
    /// Decrease the selected slider value.
    Left,
    /// Increase the selected slider value.
    Right,
    /// Activate the selected item.
    Activate,
    /// Use the menu's configured back action.
    Back,
}

/// A visible menu row and the command it produces.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    /// Text rendered in the menu.
    pub label: String,
    /// Command emitted on activation.
    pub action: UiAction,
}

/// Rectangle in screen pixels used for layout and hit testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    /// Left edge in screen pixels.
    pub x: f32,
    /// Top edge in screen pixels.
    pub y: f32,
    /// Width in screen pixels.
    pub w: f32,
    /// Height in screen pixels.
    pub h: f32,
}

impl Bounds {
    /// Return whether `point` is inside this rectangle.
    ///
    /// The right and bottom edges are exclusive: a point on `x + w` or `y + h` is outside.
    pub fn contains(&self, point: [f32; 2]) -> bool {
        point[0] >= self.x
            && point[0] < self.x + self.w
            && point[1] >= self.y
            && point[1] < self.y + self.h
    }

    fn draw(&self, canvas: &mut Canvas, color: [f32; 4]) {
        canvas.draw_solid_rect(self.x, self.y, self.w, self.h, color);
    }
}

const PANEL_WIDTH_RATIO: f32 = 0.72;
const ROW_HEIGHT_RATIO: f32 = 0.075;
const MIN_ROW_HEIGHT: f32 = 32.0;
const PREVIEW_LIST_RATIO: f32 = 0.62;
const SENSITIVITY_SLIDER_MAX: f32 = 20.0;

fn slider_bounds(row: &Bounds) -> Bounds {
    Bounds {
        x: row.x + row.w * 0.46,
        y: row.y,
        w: row.w * 0.30,
        h: row.h,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SliderRange {
    min: f32,
    max: f32,
    pointer_step: f32,
    key_step: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuPreview {
    Image(String),
    Model {
        model: String,
        skin: Option<String>,
        animation_config: String,
    },
}

impl SliderRange {
    fn fraction(self, value: f32) -> f32 {
        ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }
}

fn slider_range(action: &UiAction) -> Option<SliderRange> {
    let (min, max, pointer_step, key_step) = match action {
        UiAction::SetMasterVolume(value) | UiAction::SetReverbAmount(value)
            if value.is_finite() =>
        {
            (0.0, 1.0, 0.01, 0.05)
        }
        UiAction::SetFov(_) => (2.0, 178.0, 1.0, 5.0),
        UiAction::SetSensitivity(value) if value.is_finite() && *value > 0.0 => (
            value.min(crate::input::MIN_SENSITIVITY),
            SENSITIVITY_SLIDER_MAX,
            0.1,
            0.5,
        ),
        UiAction::Frontend(FrontendCommand::SetBots(_)) => (0.0, 63.0, 1.0, 1.0),
        _ => return None,
    };
    (max > min).then_some(SliderRange {
        min,
        max,
        pointer_step,
        key_step,
    })
}

fn slider_value(action: &UiAction) -> Option<f32> {
    match action {
        UiAction::SetMasterVolume(value)
        | UiAction::SetReverbAmount(value)
        | UiAction::SetSensitivity(value) => Some(*value),
        UiAction::SetFov(value) => Some(f32::from(*value)),
        UiAction::Frontend(FrontendCommand::SetBots(value)) => Some(f32::from(*value)),
        _ => None,
    }
}

fn slider_action(action: &UiAction, value: f32) -> Option<UiAction> {
    match action {
        UiAction::SetMasterVolume(_) => Some(UiAction::SetMasterVolume(value)),
        UiAction::SetReverbAmount(_) => Some(UiAction::SetReverbAmount(value)),
        UiAction::SetFov(_) => Some(UiAction::SetFov(value.round().clamp(2.0, 178.0) as u8)),
        UiAction::SetSensitivity(_) => Some(UiAction::SetSensitivity(value)),
        UiAction::Frontend(FrontendCommand::SetBots(_)) => Some(UiAction::Frontend(
            FrontendCommand::SetBots(value.round().clamp(0.0, 63.0) as u8),
        )),
        _ => None,
    }
}

fn slider_value_label(action: &UiAction) -> Option<String> {
    match action {
        UiAction::SetMasterVolume(value) | UiAction::SetReverbAmount(value) => {
            Some(format!("{}%", (value * 100.0).round() as u32))
        }
        UiAction::SetFov(value) => Some(value.to_string()),
        UiAction::SetSensitivity(value) => Some(format!("{value:.1}")),
        UiAction::Frontend(FrontendCommand::SetBots(value)) => Some(value.to_string()),
        _ => None,
    }
}

fn same_slider_kind(left: &UiAction, right: &UiAction) -> bool {
    matches!(
        (left, right),
        (UiAction::SetMasterVolume(_), UiAction::SetMasterVolume(_))
            | (UiAction::SetReverbAmount(_), UiAction::SetReverbAmount(_))
            | (UiAction::SetFov(_), UiAction::SetFov(_))
            | (UiAction::SetSensitivity(_), UiAction::SetSensitivity(_))
            | (
                UiAction::Frontend(FrontendCommand::SetBots(_)),
                UiAction::Frontend(FrontendCommand::SetBots(_))
            )
    )
}

fn weapon_icon_paths(action: &UiAction) -> Vec<&'static str> {
    let UiAction::SetOption { command, args } = action else {
        return Vec::new();
    };
    if !matches!(command.as_str(), "primary" | "secondary") {
        return Vec::new();
    }
    args.split_whitespace()
        .filter_map(|name| {
            qf_content::items::DEFAULT_ITEM_DEFS
                .iter()
                .find(|item| {
                    item.kind == qf_content::items::ItemKind::Weapon
                        && item.short_name.eq_ignore_ascii_case(name)
                })
                .and_then(|item| item.icon)
        })
        .collect()
}

fn menu_pad(width: f32, screen: &Screen) -> f32 {
    let margin = screen.width.min(screen.height).max(0.0) * 0.04;
    let available_height = (screen.height - margin * 2.0).max(1.0);
    (width.min(available_height) * 0.02).min(available_height * 0.05)
}

fn preview_pane_bounds(panel: Bounds, screen: &Screen, pad: f32) -> Bounds {
    let list_width = (panel.w - pad * 3.0).max(0.0) * PREVIEW_LIST_RATIO;
    let margin = screen.width.min(screen.height).max(0.0) * 0.04;
    let available_height = (screen.height - margin * 2.0).max(1.0);
    let header = (available_height * 0.12).min(available_height * 0.4);
    let x = panel.x + pad * 2.0 + list_width;
    let y = panel.y + header + pad;
    Bounds {
        x,
        y,
        w: (panel.x + panel.w - pad - x).max(0.0),
        h: (panel.y + panel.h - pad - y).max(0.0),
    }
}

fn draw_model_preview_background(canvas: &mut Canvas, panel: Bounds, pane: Bounds) {
    let right = panel.x + panel.w;
    let bottom = panel.y + panel.h;
    let background = style::PANEL;
    for (x, y, w, h) in [
        (panel.x, panel.y, pane.x - panel.x, panel.h),
        (pane.x + pane.w, panel.y, right - pane.x - pane.w, panel.h),
        (pane.x, panel.y, pane.w, pane.y - panel.y),
        (pane.x, pane.y + pane.h, pane.w, bottom - pane.y - pane.h),
    ] {
        if w > 0.0 && h > 0.0 {
            canvas.draw_solid_rect(x, y, w, h, background);
        }
    }
    canvas.draw_solid_rect(
        pane.x,
        pane.y,
        pane.w,
        pane.h,
        [background[0], background[1], background[2], 0.14],
    );
}

fn options_item() -> MenuItem {
    MenuItem {
        label: "OPTIONS".into(),
        action: UiAction::OpenLoadoutMenu(crate::command::LoadoutMenuId::Loadout),
    }
}

/// Immediate-mode menu state and renderer.
///
/// A menu owns its title, items, selection, and slider-drag state. It translates pointer and
/// keyboard input to [`UiAction`] commands and has no access to the simulation or window.
pub struct Menu {
    open: bool,
    title: String,
    items: Vec<MenuItem>,
    selected: usize,
    scroll_offset: Cell<usize>,
    slider_ranges: Vec<Option<SliderRange>>,
    row_previews: Vec<Option<MenuPreview>>,
    preview_started: Instant,
    dragging_slider: Option<usize>,
    dragging_scrollbar: bool,
    dim_background: bool,
    /// Command produced by Escape/back navigation.
    pub back_action: UiAction,
}

impl Menu {
    /// Create a closed menu with a title, items, and resume as the default back action.
    pub fn new(title: &str, items: Vec<MenuItem>) -> Self {
        let slider_ranges = items
            .iter()
            .map(|item| slider_range(&item.action))
            .collect();
        let row_previews = vec![None; items.len()];
        Self {
            open: false,
            title: title.to_owned(),
            items,
            selected: 0,
            scroll_offset: Cell::new(0),
            slider_ranges,
            row_previews,
            preview_started: Instant::now(),
            dragging_slider: None,
            dragging_scrollbar: false,
            dim_background: true,
            back_action: UiAction::ResumeGame,
        }
    }

    /// Set the action used by [`crate::ui::menu::MenuKey::Back`] and return the modified menu.
    pub fn set_back_action(mut self, action: UiAction) -> Self {
        self.back_action = action;
        self
    }

    /// Control whether the menu darkens the scene beneath it.
    pub fn set_dim_background(&mut self, dim: bool) {
        self.dim_background = dim;
    }

    /// Build the lobby/in-game menu for a session snapshot.
    ///
    /// Bomb titles include the recognized match phase; custom gametypes use their server name.
    /// Spectators receive Join and Spectate rows, and either role receives an options row only
    /// when the server declared a non-empty schema. Settings, unavailable actions,
    /// Disconnect and Quit are appended.
    pub fn in_game(ctx: &LobbyMenuContext) -> Self {
        let title = match &ctx.gametype {
            GametypeKind::Bomb => {
                let phase = match ctx.match_state.as_str() {
                    "playing" => "LIVE".to_owned(),
                    "warmup" => "WARMUP".to_owned(),
                    "countdown" => "COUNTDOWN".to_owned(),
                    "postmatch" => "POSTMATCH".to_owned(),
                    state => state.to_uppercase(),
                };
                format!("BOMB - {phase}")
            }
            GametypeKind::Freeplay => "FREEPLAY".to_owned(),
            GametypeKind::Custom(name) if name.trim().is_empty() => "CUSTOM GAMETYPE".to_owned(),
            GametypeKind::Custom(name) => name.trim().to_uppercase(),
        };
        let mut items = Vec::new();
        if ctx.is_spectating {
            items.push(MenuItem {
                label: "JOIN".into(),
                action: UiAction::OpenTeamMenu,
            });
            items.push(MenuItem {
                label: "SPECTATE".into(),
                action: UiAction::ResumeGame,
            });
            if ctx.has_options {
                items.push(options_item());
            }
        } else {
            items.push(MenuItem {
                label: "RESUME".into(),
                action: UiAction::ResumeGame,
            });
            if ctx.can_ready {
                items.push(MenuItem {
                    label: if ctx.is_ready {
                        "NOT READY".to_owned()
                    } else {
                        "READY".to_owned()
                    },
                    action: UiAction::ToggleReady,
                });
            }
            if ctx.has_options {
                items.push(options_item());
            }
            items.push(MenuItem {
                label: "SWITCH TEAM".into(),
                action: UiAction::OpenTeamMenu,
            });
            items.push(MenuItem {
                label: "SPECTATE".into(),
                action: UiAction::SetTeam(TeamChoice::Spectator),
            });
        }
        items.push(MenuItem {
            label: "SETTINGS".into(),
            action: UiAction::Frontend(FrontendCommand::Open(FrontendPage::Settings)),
        });
        for label in ["CHAT - NOT IMPLEMENTED", "VOTES - NOT IMPLEMENTED"] {
            items.push(MenuItem {
                label: label.into(),
                action: UiAction::Unavailable(label.into()),
            });
        }
        items.push(MenuItem {
            label: "DISCONNECT".into(),
            action: UiAction::Disconnect,
        });
        items.push(MenuItem {
            label: "QUIT".into(),
            action: UiAction::Frontend(FrontendCommand::Open(FrontendPage::Quit)),
        });
        Self::new(&title, items).set_back_action(UiAction::ResumeGame)
    }

    /// Build the generic pause menu.
    ///
    /// It contains Resume, Sound Settings, HUD Settings, Disconnect, and Quit.
    pub fn pause() -> Self {
        Self::new(
            "MENU",
            vec![
                MenuItem {
                    label: "RESUME".into(),
                    action: UiAction::ResumeGame,
                },
                MenuItem {
                    label: "SOUND SETTINGS".into(),
                    action: UiAction::OpenSoundSettings,
                },
                MenuItem {
                    label: "HUD SETTINGS".into(),
                    action: UiAction::OpenHudSettings,
                },
                MenuItem {
                    label: "DISCONNECT".into(),
                    action: UiAction::Disconnect,
                },
                MenuItem {
                    label: "QUIT".into(),
                    action: UiAction::Frontend(FrontendCommand::Open(FrontendPage::Quit)),
                },
            ],
        )
    }

    /// Build the sound settings menu with a master-volume slider and default reverb amount.
    pub fn sound_settings(volume: f32) -> Self {
        Self::sound_settings_with_reverb(volume, crate::config::audio::DEFAULT_REVERB_AMOUNT)
    }

    /// Build the sound settings menu with master-volume and reverb sliders.
    pub fn sound_settings_with_reverb(volume: f32, reverb_amount: f32) -> Self {
        let volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            tracing::warn!(volume, "invalid master volume for sound settings");
            qf_audio::system::DEFAULT_MASTER_VOLUME
        };
        let reverb_amount = if reverb_amount.is_finite() {
            reverb_amount.clamp(0.0, 1.0)
        } else {
            tracing::warn!(reverb_amount, "invalid reverb amount for sound settings");
            crate::config::audio::DEFAULT_REVERB_AMOUNT
        };
        Self::new(
            "SOUND SETTINGS",
            vec![
                MenuItem {
                    label: "VOLUME".into(),
                    action: UiAction::SetMasterVolume(volume),
                },
                MenuItem {
                    label: "REVERB".into(),
                    action: UiAction::SetReverbAmount(reverb_amount),
                },
                MenuItem {
                    label: "BACK".into(),
                    action: UiAction::BackToPause,
                },
            ],
        )
        .set_back_action(UiAction::BackToPause)
    }

    /// Build the scrollable keyboard, mouse, and wheel binding editor.
    pub fn keybindings(keybinds: &Keybinds) -> Self {
        let mut items = BindingAction::ALL
            .into_iter()
            .map(|action| MenuItem {
                label: format!(
                    "{}: {}",
                    action.label(),
                    keybinds.binding(action).display_name()
                ),
                action: UiAction::BeginKeybindingCapture(action),
            })
            .collect::<Vec<_>>();
        items.push(MenuItem {
            label: "RESET ALL TO DEFAULTS".into(),
            action: UiAction::ResetKeybindings,
        });
        items.push(MenuItem {
            label: "BACK".into(),
            action: UiAction::BackToPause,
        });
        Self::new("KEY BINDINGS", items).set_back_action(UiAction::BackToPause)
    }

    /// Build the HUD settings menu from layout toggles and available preset names.
    ///
    /// Speed modes `0`, `1`, `2`, and other values display OFF, BOTTOM, CENTER, and SWAP
    /// CLOCK respectively.  An unavailable preset name is displayed as `adem`.  Back returns
    /// to the in-game pause menu.
    pub fn hud_settings(layout: &crate::hud::layout::HudLayout, available_huds: &[String]) -> Self {
        let speed = match layout.show_speed {
            0 => "OFF",
            1 => "BOTTOM",
            2 => "CENTER",
            _ => "SWAP CLOCK",
        };
        let hud = if available_huds
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&layout.hud))
        {
            &layout.hud
        } else {
            "adem"
        };
        Self::new(
            "HUD SETTINGS",
            vec![
                MenuItem {
                    label: format!("HUD: {}", hud.to_uppercase()),
                    action: UiAction::CycleHudPreset,
                },
                MenuItem {
                    label: format!("SPEED: {speed}"),
                    action: UiAction::CycleSpeedMode,
                },
                MenuItem {
                    label: format!("FPS: {}", if layout.show_fps { "ON" } else { "OFF" }),
                    action: UiAction::ToggleHudFps,
                },
                MenuItem {
                    label: format!(
                        "MINIMAP: {}",
                        if layout.show_minimap != 0 {
                            "ON"
                        } else {
                            "OFF"
                        }
                    ),
                    action: UiAction::ToggleHudMinimap,
                },
                MenuItem {
                    label: format!(
                        "KEYSTATE: {}",
                        if layout.show_pressed_keys {
                            "ON"
                        } else {
                            "OFF"
                        }
                    ),
                    action: UiAction::ToggleHudKeys,
                },
                MenuItem {
                    label: format!(
                        "STRAFE HUD: {}",
                        if layout.show_strafe { "ON" } else { "OFF" }
                    ),
                    action: UiAction::ToggleHudStrafe,
                },
                MenuItem {
                    label: format!(
                        "ITEM TIMERS: {}",
                        if layout.show_item_timers { "ON" } else { "OFF" }
                    ),
                    action: UiAction::ToggleHudTimers,
                },
                MenuItem {
                    label: format!("CROSSHAIR: {}", layout.crosshair.style.name()),
                    action: UiAction::CycleCrosshairStyle,
                },
                MenuItem {
                    label: "CROSSHAIR COLOR".into(),
                    action: UiAction::CycleCrosshairColor,
                },
                MenuItem {
                    label: "BACK".into(),
                    action: UiAction::BackToPause,
                },
            ],
        )
        .set_back_action(UiAction::BackToPause)
    }
    /// Build the team join screen.
    ///
    /// The current choice is marked with a leading `>` label.  The menu returns
    /// [`crate::command::ClientCommand::BackToPause`] for Escape/back.
    pub fn team(current: TeamChoice) -> Self {
        let item = |label: &str, choice: TeamChoice| MenuItem {
            label: if choice == current {
                format!("> {label}")
            } else {
                label.to_owned()
            },
            action: UiAction::SetTeam(choice),
        };
        Self::new(
            "JOIN TEAM",
            vec![
                item("ALPHA", TeamChoice::Alpha),
                item("BETA", TeamChoice::Beta),
                item("ANY TEAM", TeamChoice::AnyTeam),
                item("SPECTATE", TeamChoice::Spectator),
                MenuItem {
                    label: "BACK".into(),
                    action: UiAction::BackToPause,
                },
            ],
        )
        .set_back_action(UiAction::BackToPause)
    }

    /// Return the current menu title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Return whether menu input and drawing are currently active.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Translate open/closed state to `Menu` or `Game` input context.
    pub fn context(&self) -> InputContext {
        if self.open {
            InputContext::Menu
        } else {
            InputContext::Game
        }
    }

    /// Open the menu and reset selection to the first item.
    pub fn open(&mut self) {
        self.open = true;
        self.selected = 0;
        self.scroll_offset.set(0);
        self.preview_started = Instant::now();
        self.dragging_slider = None;
        self.dragging_scrollbar = false;
    }

    /// Close the menu without changing its title/items/selection.
    pub fn close(&mut self) {
        self.open = false;
        self.dragging_slider = None;
        self.dragging_scrollbar = false;
    }

    /// Close an open menu or open a closed menu.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Set selection to a bounded item index.
    ///
    /// An empty menu keeps selection unchanged.
    pub fn set_selected(&mut self, index: usize) {
        if !self.items.is_empty() {
            self.selected = index.min(self.items.len() - 1);
        }
    }

    /// Scroll the visible list by `steps`, keeping the selection inside the viewport.
    pub fn scroll_by(&mut self, screen: &Screen, steps: i32) {
        if !self.open || self.items.is_empty() || steps == 0 {
            return;
        }
        let (_, rows) = self.layout(screen);
        let visible = rows.iter().filter(|row| row.w > 0.0 && row.h > 0.0).count();
        if visible == 0 {
            return;
        }
        if self.items.len() <= visible {
            let count = self.items.len();
            let distance = steps.unsigned_abs() as usize % count;
            self.selected = if steps > 0 {
                (self.selected + distance) % count
            } else {
                (self.selected + count - distance) % count
            };
            return;
        }
        let max_first = self.items.len() - visible;
        let current = self.scroll_offset.get().min(max_first);
        let distance = steps.unsigned_abs() as usize;
        let first = if steps > 0 {
            current.saturating_add(distance).min(max_first)
        } else {
            current.saturating_sub(distance)
        };
        self.scroll_offset.set(first);
        let last = first + visible - 1;
        self.selected = self.selected.clamp(first, last);
    }

    /// Return the current item index.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Return all menu items in display order.
    pub fn items(&self) -> &[MenuItem] {
        &self.items
    }

    pub(crate) fn model_preview_bounds(&self, screen: &Screen) -> Option<Bounds> {
        if !self.open
            || !matches!(
                self.row_previews
                    .get(self.selected)
                    .and_then(Option::as_ref),
                Some(MenuPreview::Model { .. })
            )
        {
            return None;
        }
        let (panel, _) = self.layout(screen);
        Some(preview_pane_bounds(
            panel,
            screen,
            menu_pad(panel.w, screen),
        ))
    }

    pub(crate) fn set_row_previews(&mut self, mut previews: Vec<Option<MenuPreview>>) {
        previews.resize_with(self.items.len(), || None);
        previews.truncate(self.items.len());
        self.row_previews = previews;
    }

    /// Update any displayed master-volume slider without emitting an action.
    pub(crate) fn set_master_volume(&mut self, volume: f32) {
        self.set_slider_value(UiAction::SetMasterVolume(volume));
    }

    /// Update the displayed reverb slider without emitting an action.
    pub(crate) fn set_reverb_amount(&mut self, amount: f32) {
        self.set_slider_value(UiAction::SetReverbAmount(amount));
    }

    /// Update a displayed slider value without emitting an action or ending a pointer drag.
    pub(crate) fn set_slider_value(&mut self, value: UiAction) {
        for item in &mut self.items {
            if same_slider_kind(&item.action, &value) {
                item.action = value.clone();
            }
        }
    }

    /// Return whether a slider is currently capturing a pointer drag.
    pub fn is_dragging_slider(&self) -> bool {
        self.dragging_slider.is_some()
    }

    pub fn is_dragging_pointer(&self) -> bool {
        self.is_dragging_slider() || self.dragging_scrollbar
    }

    /// Calculate responsive panel and item bounds in screen pixels.
    ///
    /// The selected item is kept within the visible viewport. Item bounds exclude the outer panel padding.
    pub fn layout(&self, screen: &Screen) -> (Bounds, Vec<Bounds>) {
        let scale = screen.scale.max(0.1);
        let short_edge = screen.width.min(screen.height).max(0.0);
        let margin = short_edge * 0.04;
        let width = (screen.width * PANEL_WIDTH_RATIO)
            .min((screen.width - margin * 2.0).max(0.0))
            .max(0.0);
        let available_height = (screen.height - margin * 2.0).max(1.0);
        let header = (available_height * 0.12).min(available_height * 0.4);
        let pad = (width.min(available_height) * 0.02).min(available_height * 0.05);
        let row_space = (available_height - header - pad * 2.0).max(1.0);
        let row = (available_height * ROW_HEIGHT_RATIO)
            .max(MIN_ROW_HEIGHT * scale)
            .min(row_space);
        let visible = ((row_space / row).floor() as usize).max(1);
        let row_width = if self.row_previews.iter().any(Option::is_some) {
            ((width - pad * 3.0).max(0.0) * PREVIEW_LIST_RATIO).max(0.0)
        } else {
            (width - pad * 2.0).max(0.0)
        };
        let max_first = self.items.len().saturating_sub(visible);
        let mut first = self.scroll_offset.get().min(max_first);
        if self.selected < first {
            first = self.selected;
        } else if self.selected >= first.saturating_add(visible) {
            first = self.selected.saturating_sub(visible.saturating_sub(1));
        }
        self.scroll_offset.set(first);
        let count = self.items.len().saturating_sub(first).min(visible);
        let height = header + pad * 2.0 + row * count as f32;
        let panel = Bounds {
            x: (screen.width - width) * 0.5,
            y: (screen.height - height) * 0.5,
            w: width,
            h: height,
        };
        let items = (0..self.items.len())
            .map(|i| {
                if i < first || i >= first + visible {
                    return Bounds {
                        x: 0.0,
                        y: 0.0,
                        w: 0.0,
                        h: 0.0,
                    };
                }
                Bounds {
                    x: panel.x + pad,
                    y: panel.y + header + pad + row * (i - first) as f32,
                    w: row_width,
                    h: row,
                }
            })
            .collect();
        (panel, items)
    }

    /// Selects the item under the cursor, if any.
    pub fn hover(&mut self, screen: &Screen, cursor: [f32; 2]) {
        if !self.open || self.is_dragging_pointer() {
            return;
        }
        let (_, items) = self.layout(screen);
        if let Some(i) = items.iter().position(|b| b.contains(cursor)) {
            self.selected = i;
        }
    }

    /// Activate a button or start a slider drag under the cursor.
    ///
    /// Clicking a slider outside its track only selects the row.
    pub fn click(&mut self, screen: &Screen, cursor: [f32; 2]) -> Option<UiAction> {
        if !self.open {
            return None;
        }
        let (panel, items) = self.layout(screen);
        let pad = menu_pad(panel.w, screen);
        if let Some((track, _)) = self.scrollbar_bounds(&items, pad) {
            let hit_bounds = Bounds {
                x: track.x - pad * 0.2,
                w: track.w + pad * 0.4,
                ..track
            };
            if hit_bounds.contains(cursor) {
                self.dragging_scrollbar = true;
                self.scrollbar_to(screen, cursor[1]);
                return None;
            }
        }
        let i = items.iter().position(|b| b.contains(cursor))?;
        self.selected = i;
        if self.slider_ranges[i].is_some() {
            let track = slider_bounds(&items[i]);
            let half_thumb = items[i].h * 0.1;
            if cursor[0] < track.x - half_thumb || cursor[0] > track.x + track.w + half_thumb {
                return None;
            }
            self.dragging_slider = Some(i);
            return self.slider_at(i, &track, cursor[0]);
        }
        let direction = if cursor[0] < items[i].x + items[i].w * 0.5 {
            -1
        } else {
            1
        };
        if let Some(action) = adjusted_action(&self.items[i].action, direction) {
            return Some(action);
        }
        if matches!(self.items[i].action, UiAction::Unavailable(_)) {
            return None;
        }
        Some(self.items[i].action.clone())
    }

    /// Update a captured slider drag, clamping positions beyond either end of the track.
    pub fn drag(&mut self, screen: &Screen, cursor: [f32; 2]) -> Option<UiAction> {
        if self.dragging_scrollbar {
            self.scrollbar_to(screen, cursor[1]);
            return None;
        }
        let i = self.dragging_slider?;
        let (_, items) = self.layout(screen);
        let track = slider_bounds(items.get(i)?);
        self.slider_at(i, &track, cursor[0])
    }

    /// Release any captured slider drag.
    pub fn pointer_up(&mut self) {
        self.dragging_slider = None;
        self.dragging_scrollbar = false;
    }

    fn slider_at(&mut self, index: usize, track: &Bounds, x: f32) -> Option<UiAction> {
        let range = self.slider_ranges.get(index).copied().flatten()?;
        if track.w <= 0.0 {
            return None;
        }
        let fraction = ((x - track.x) / track.w).clamp(0.0, 1.0);
        self.update_slider(index, range.min + (range.max - range.min) * fraction)
    }

    fn update_slider(&mut self, index: usize, value: f32) -> Option<UiAction> {
        let range = self.slider_ranges.get(index).copied().flatten()?;
        if !value.is_finite() {
            return None;
        }
        let steps = ((value.clamp(range.min, range.max) - range.min) / range.pointer_step).round();
        let precision = (1.0 / range.pointer_step).round();
        let value = ((range.min * precision + steps) / precision).clamp(range.min, range.max);
        let item = self.items.get_mut(index)?;
        let action = slider_action(&item.action, value.clamp(range.min, range.max))?;
        if item.action == action {
            return None;
        }
        item.action = action.clone();
        Some(action)
    }

    /// Apply menu-key navigation, slider adjustment, activation, or back.
    ///
    /// Up and Down wrap through the item list.  This method does nothing and returns `None`
    /// when the menu is closed or has no items.
    pub fn key(&mut self, key: MenuKey) -> Option<UiAction> {
        if !self.open || self.items.is_empty() {
            return None;
        }
        let count = self.items.len();
        match key {
            MenuKey::Up => self.selected = (self.selected + count - 1) % count,
            MenuKey::Down => self.selected = (self.selected + 1) % count,
            MenuKey::Left | MenuKey::Right => {
                let direction = if key == MenuKey::Left { -1 } else { 1 };
                if let Some(range) = self.slider_ranges[self.selected] {
                    if let Some(value) = slider_value(&self.items[self.selected].action) {
                        if value < range.min || value > range.max {
                            return adjusted_action(&self.items[self.selected].action, direction);
                        }
                        return self.update_slider(
                            self.selected,
                            value + f32::from(direction) * range.key_step,
                        );
                    }
                }
                return adjusted_action(&self.items[self.selected].action, direction);
            }
            MenuKey::Activate => {
                if self.slider_ranges[self.selected].is_none()
                    && !matches!(self.items[self.selected].action, UiAction::Unavailable(_))
                {
                    return Some(self.items[self.selected].action.clone());
                }
            }
            MenuKey::Back => return Some(self.back_action.clone()),
        }
        None
    }

    fn scrollbar_bounds(&self, rows: &[Bounds], pad: f32) -> Option<(Bounds, Bounds)> {
        let visible = rows.iter().filter(|row| row.w > 0.0 && row.h > 0.0).count();
        if visible == 0 || self.items.len() <= visible {
            return None;
        }
        let first = rows.iter().find(|row| row.w > 0.0 && row.h > 0.0)?;
        let last = rows.iter().rev().find(|row| row.w > 0.0 && row.h > 0.0)?;
        let track = Bounds {
            x: first.x + first.w + pad * 0.25,
            y: first.y,
            w: (pad * 0.35).max(1.0),
            h: last.y + last.h - first.y,
        };
        let max_first = self.items.len() - visible;
        let thumb_height = (track.h * visible as f32 / self.items.len() as f32)
            .max((track.h * 0.08).min(1.0))
            .min(track.h);
        let offset = self.scroll_offset.get().min(max_first) as f32 / max_first as f32;
        let thumb = Bounds {
            x: track.x,
            y: track.y + (track.h - thumb_height) * offset,
            w: track.w,
            h: thumb_height,
        };
        Some((track, thumb))
    }

    fn scrollbar_to(&mut self, screen: &Screen, cursor_y: f32) {
        let (panel, rows) = self.layout(screen);
        let Some((track, thumb)) = self.scrollbar_bounds(&rows, menu_pad(panel.w, screen)) else {
            return;
        };
        let visible = rows.iter().filter(|row| row.w > 0.0 && row.h > 0.0).count();
        let max_first = self.items.len().saturating_sub(visible);
        let travel = track.h - thumb.h;
        let fraction = if travel > 0.0 {
            ((cursor_y - track.y - thumb.h * 0.5) / travel).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let first = (fraction * max_first as f32).round() as usize;
        self.scroll_offset.set(first.min(max_first));
        self.selected = self.selected.clamp(first, first + visible - 1);
    }

    /// Draw a dimmed-screen panel, styled text, selection, and optional cursor.
    pub fn draw(&self, screen: &Screen, _cursor: Option<[f32; 2]>, canvas: &mut Canvas) {
        if !self.open {
            return;
        }
        let scale = screen.scale.max(0.1);
        if self.dim_background {
            canvas.draw_solid_rect(0.0, 0.0, screen.width, screen.height, [0.0, 0.0, 0.0, 0.55]);
        }
        let (panel, items) = self.layout(screen);
        let margin = screen.width.min(screen.height).max(0.0) * 0.04;
        let available_height = (screen.height - margin * 2.0).max(1.0);
        let header = (available_height * 0.12).min(available_height * 0.4);
        let pad = (panel.w.min(available_height) * 0.02).min(available_height * 0.05);
        let has_preview = self.row_previews.iter().any(Option::is_some);
        let preview = self
            .row_previews
            .get(self.selected)
            .and_then(Option::as_ref);
        let preview_pane = has_preview.then(|| preview_pane_bounds(panel, screen, pad));
        if let Some(pane) =
            preview_pane.filter(|_| matches!(preview, Some(MenuPreview::Model { .. })))
        {
            draw_model_preview_background(canvas, panel, pane);
        } else {
            panel.draw(canvas, style::PANEL);
        }
        canvas.draw_solid_rect(panel.x, panel.y, panel.w, 3.0 * scale, style::ACCENT);
        if panel.w > 100.0 * scale && panel.h > 80.0 * scale {
            for offset in [0.0, 8.0] {
                canvas.draw_rotated_pic(
                    "$whiteimage",
                    panel.x + panel.w - (30.0 + offset) * scale,
                    panel.y + 16.0 * scale,
                    3.0 * scale,
                    20.0 * scale,
                    -16.0,
                    style::ACCENT,
                );
            }
        }
        let title_size = (24.0 * scale).min(header * 0.6).max(1.0);
        let title = style::fit_label(&self.title, (panel.w - pad * 6.0).max(1.0), title_size);
        style::text(
            canvas,
            title,
            [panel.x + pad * 2.0, panel.y + header * 0.5],
            title_size,
            style::TEXT,
            true,
            Some((panel.w - pad * 6.0).max(1.0)),
        );
        if let Some(pane) = preview_pane {
            match preview {
                Some(MenuPreview::Image(image)) => {
                    canvas.draw_pic_fit(image, pane.x, pane.y, pane.w, pane.h, style::TEXT);
                }
                Some(MenuPreview::Model {
                    model,
                    skin,
                    animation_config,
                }) => {
                    let elapsed = self.preview_started.elapsed().as_secs_f32();
                    canvas.draw_model(HudModelDraw {
                        models: vec![model.clone()],
                        skin: skin.clone(),
                        shader_override: None,
                        animation_config: Some(animation_config.clone()),
                        animation_time_seconds: elapsed,
                        x: pane.x,
                        y: pane.y,
                        w: pane.w,
                        h: pane.h,
                        yaw_degrees: (elapsed * 36.0).rem_euclid(360.0),
                        frame: 0,
                    });
                }
                None => style::text(
                    canvas,
                    "NO PREVIEW",
                    [pane.x + pad, pane.y + pane.h * 0.5],
                    (pane.h * 0.08).max(1.0),
                    style::MUTED,
                    false,
                    Some((pane.w - pad * 2.0).max(1.0)),
                ),
            }
        }
        for (i, (bounds, item)) in items.iter().zip(&self.items).enumerate() {
            if bounds.w <= 0.0 || bounds.h <= 0.0 {
                continue;
            }
            let selected = i == self.selected;
            if selected {
                bounds.draw(canvas, style::HIGHLIGHT);
                canvas.draw_solid_rect(bounds.x, bounds.y, 3.0 * scale, bounds.h, style::ACCENT);
            }
            let size = (16.0 * scale).min(bounds.h * 0.4).max(1.0);
            let color = if matches!(item.action, UiAction::Unavailable(_)) {
                style::MUTED
            } else {
                style::TEXT
            };
            if matches!(item.action, UiAction::Frontend(FrontendCommand::Edit(_))) {
                canvas.draw_solid_rect(
                    bounds.x + pad,
                    bounds.y + bounds.h - 4.0 * scale,
                    (bounds.w - pad * 2.0).max(0.0),
                    scale,
                    style::MUTED,
                );
            }
            if let Some(range) = self.slider_ranges[i] {
                let (Some(value), Some(value_label)) =
                    (slider_value(&item.action), slider_value_label(&item.action))
                else {
                    continue;
                };
                let track = slider_bounds(bounds);
                let center_y = bounds.y + bounds.h * 0.5;
                let label_width = (track.x - bounds.x - pad * 2.0).max(1.0);
                style::text(
                    canvas,
                    &item.label,
                    [bounds.x + pad, center_y],
                    size,
                    color,
                    false,
                    Some(label_width),
                );
                let bar_height = (bounds.h * 0.09).max(1.0);
                let bar = Bounds {
                    x: track.x,
                    y: center_y - bar_height * 0.5,
                    w: track.w,
                    h: bar_height,
                };
                bar.draw(canvas, [0.3, 0.34, 0.4, 1.0]);
                let fraction = range.fraction(value);
                if fraction > 0.0 {
                    Bounds {
                        w: bar.w * fraction,
                        ..bar
                    }
                    .draw(canvas, style::ACCENT);
                }
                let thumb_width = (bounds.h * 0.18).max(2.0);
                let thumb_height = (bounds.h * 0.28).max(2.0);
                Bounds {
                    x: bar.x + bar.w * fraction - thumb_width * 0.5,
                    y: center_y - thumb_height * 0.5,
                    w: thumb_width,
                    h: thumb_height,
                }
                .draw(canvas, style::TEXT);
                let value_x = track.x + track.w + pad;
                let value_width = (bounds.x + bounds.w - pad - value_x).max(1.0);
                style::text(
                    canvas,
                    value_label,
                    [value_x, center_y],
                    size,
                    color,
                    false,
                    Some(value_width),
                );
                continue;
            }
            let icons = weapon_icon_paths(&item.action);
            let icon_size = (bounds.h * 0.58).min(bounds.w * 0.12).max(0.0);
            let icon_gap = icon_size * 0.12;
            let icons_width =
                icon_size * icons.len() as f32 + icon_gap * icons.len().saturating_sub(1) as f32;
            for (index, icon) in icons.iter().enumerate() {
                let x =
                    bounds.x + bounds.w - pad - icon_size - index as f32 * (icon_size + icon_gap);
                canvas.draw_pic(
                    *icon,
                    x,
                    bounds.y + (bounds.h - icon_size) * 0.5,
                    icon_size,
                    icon_size,
                    style::TEXT,
                );
            }
            let label_width = (bounds.w
                - pad * 2.0
                - icons_width
                - if icons.is_empty() { 0.0 } else { pad * 0.25 })
            .max(1.0);
            let label = style::fit_label(&item.label, label_width, size);
            style::text(
                canvas,
                label,
                [bounds.x + pad, bounds.y + bounds.h * 0.5],
                size,
                color,
                false,
                Some(label_width),
            );
        }
        if let Some((track, thumb)) = self.scrollbar_bounds(&items, pad) {
            track.draw(canvas, [0.15, 0.18, 0.22, 0.9]);
            thumb.draw(canvas, style::ACCENT);
        }
    }
}

fn adjusted_action(action: &UiAction, direction: i8) -> Option<UiAction> {
    match action {
        UiAction::Frontend(FrontendCommand::AdjustBots(_)) => {
            Some(UiAction::Frontend(FrontendCommand::AdjustBots(direction)))
        }
        UiAction::SetFov(value) => {
            let next = (i16::from(*value) + i16::from(direction) * 5).clamp(2, 178) as u8;
            (next != *value).then_some(UiAction::SetFov(next))
        }
        UiAction::SetSensitivity(value) => {
            let next =
                (*value + f32::from(direction) * 0.5).max(value.min(crate::input::MIN_SENSITIVITY));
            (next != *value).then_some(UiAction::SetSensitivity(next))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Screen = Screen {
        width: 1000.0,
        height: 600.0,
        scale: 1.0,
    };

    fn open_menu() -> Menu {
        let mut menu = Menu::pause();
        menu.open();
        menu
    }

    #[test]
    fn closed_menu_routes_to_game_and_ignores_input() {
        let mut menu = Menu::pause();
        assert_eq!(menu.context(), InputContext::Game);
        assert_eq!(menu.key(MenuKey::Activate), None);
        assert_eq!(menu.click(&SCREEN, [500.0, 300.0]), None);
        let mut canvas = Canvas::default();
        menu.draw(&SCREEN, None, &mut canvas);
        assert!(canvas.rects.is_empty());
    }

    #[test]
    fn team_menu_marks_current_and_emits_choices() {
        let mut menu = Menu::team(TeamChoice::Beta);
        menu.open();
        let labels: Vec<_> = menu.items().iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["ALPHA", "> BETA", "ANY TEAM", "SPECTATE", "BACK"]);
        assert_eq!(menu.back_action, UiAction::BackToPause);
        assert_eq!(
            menu.key(MenuKey::Activate),
            Some(UiAction::SetTeam(TeamChoice::Alpha))
        );
        menu.set_selected(2);
        assert_eq!(
            menu.key(MenuKey::Activate),
            Some(UiAction::SetTeam(TeamChoice::AnyTeam))
        );
        menu.set_selected(4);
        assert_eq!(menu.key(MenuKey::Back), Some(UiAction::BackToPause));
    }

    #[test]
    fn in_game_spectator_menu_uses_join_and_spectate() {
        let ctx = LobbyMenuContext {
            gametype: GametypeKind::Bomb,
            match_state: "warmup".into(),
            team_choice: TeamChoice::Spectator,
            is_spectating: true,
            can_ready: false,
            is_ready: false,
            has_options: true,
        };
        let menu = Menu::in_game(&ctx);
        assert_eq!(menu.title.as_str(), "BOMB - WARMUP");
        assert_eq!(
            menu.items()
                .iter()
                .map(|i| i.label.as_str())
                .collect::<Vec<_>>(),
            [
                "JOIN",
                "SPECTATE",
                "OPTIONS",
                "SETTINGS",
                "CHAT - NOT IMPLEMENTED",
                "VOTES - NOT IMPLEMENTED",
                "DISCONNECT",
                "QUIT"
            ]
        );
    }

    #[test]
    fn in_game_bomb_ready_live_and_freeplay_titles() {
        let not_ready = LobbyMenuContext {
            gametype: GametypeKind::Bomb,
            match_state: "warmup".into(),
            team_choice: TeamChoice::Alpha,
            is_spectating: false,
            can_ready: true,
            is_ready: false,
            has_options: true,
        };
        let menu = Menu::in_game(&not_ready);
        assert_eq!(menu.title.as_str(), "BOMB - WARMUP");
        assert!(menu.items().iter().any(|i| i.label == "READY"));
        let ready = LobbyMenuContext {
            is_ready: true,
            match_state: "countdown".into(),
            ..not_ready.clone()
        };
        assert!(
            Menu::in_game(&ready)
                .items()
                .iter()
                .any(|i| i.label == "NOT READY")
        );
        let live = LobbyMenuContext {
            match_state: "playing".into(),
            is_ready: false,
            can_ready: false,
            ..not_ready.clone()
        };
        assert_eq!(Menu::in_game(&live).title.as_str(), "BOMB - LIVE");
        let freeplay = LobbyMenuContext {
            gametype: GametypeKind::Freeplay,
            match_state: "playing".into(),
            is_ready: false,
            can_ready: false,
            ..not_ready
        };
        assert_eq!(Menu::in_game(&freeplay).title.as_str(), "FREEPLAY");
    }

    #[test]
    fn custom_gametype_title_is_not_mislabeled_as_bomb_and_options_are_schema_gated() {
        let custom = LobbyMenuContext {
            gametype: GametypeKind::Custom("Arena-X".into()),
            match_state: "playing".into(),
            team_choice: TeamChoice::Alpha,
            is_spectating: true,
            can_ready: false,
            is_ready: false,
            has_options: true,
        };
        let menu = Menu::in_game(&custom);
        assert_eq!(menu.title(), "ARENA-X");
        assert!(menu.items().iter().any(|item| item.label == "OPTIONS"));

        let empty_schema = LobbyMenuContext {
            has_options: false,
            ..custom
        };
        assert!(
            !Menu::in_game(&empty_schema)
                .items()
                .iter()
                .any(|item| item.label == "OPTIONS")
        );
    }

    #[test]
    fn toggle_switches_context() {
        let mut menu = Menu::pause();
        menu.toggle();
        assert_eq!(menu.context(), InputContext::Menu);
        menu.toggle();
        assert_eq!(menu.context(), InputContext::Game);
    }

    #[test]
    fn keys_wrap_and_activate() {
        let mut menu = open_menu();
        assert_eq!(menu.key(MenuKey::Up), None);
        assert_eq!(menu.selected(), 4);
        assert_eq!(
            menu.key(MenuKey::Activate),
            Some(UiAction::Frontend(FrontendCommand::Open(
                FrontendPage::Quit
            )))
        );
        menu.key(MenuKey::Down);
        assert_eq!(menu.selected(), 0);
        assert_eq!(menu.key(MenuKey::Activate), Some(UiAction::ResumeGame));
        menu.key(MenuKey::Down);
        assert_eq!(
            menu.key(MenuKey::Activate),
            Some(UiAction::OpenSoundSettings)
        );
        assert_eq!(menu.key(MenuKey::Back), Some(UiAction::ResumeGame));
    }

    #[test]
    fn layout_is_centered_and_items_inside_panel() {
        let menu = open_menu();
        let (panel, items) = menu.layout(&SCREEN);
        assert!((panel.x + panel.w * 0.5 - 500.0).abs() < 0.01);
        assert!((panel.y + panel.h * 0.5 - 300.0).abs() < 0.01);
        assert_eq!(items.len(), 5);
        for b in &items {
            assert!(panel.contains([b.x, b.y]));
            assert!(panel.contains([b.x + b.w - 1.0, b.y + b.h - 1.0]));
        }
        assert!(items[0].y + items[0].h <= items[1].y);
    }

    #[test]
    fn hover_and_click_hit_test_items() {
        let mut menu = open_menu();
        let (_, items) = menu.layout(&SCREEN);
        let center = |b: &Bounds| [b.x + b.w * 0.5, b.y + b.h * 0.5];
        menu.hover(&SCREEN, center(&items[1]));
        assert_eq!(menu.selected(), 1);
        assert_eq!(
            menu.click(&SCREEN, center(&items[0])),
            Some(UiAction::ResumeGame)
        );
        assert_eq!(menu.click(&SCREEN, [1.0, 1.0]), None);
    }

    #[test]
    fn layout_width_scales_with_the_screen() {
        let menu = open_menu();
        let large = Screen {
            width: 1400.0,
            height: 900.0,
            ..SCREEN
        };
        let (small_panel, _) = menu.layout(&SCREEN);
        let (large_panel, _) = menu.layout(&large);
        assert!(large_panel.w > small_panel.w);
        assert!((small_panel.w / SCREEN.width - large_panel.w / large.width).abs() < 0.01);
    }

    #[test]
    fn draw_stays_inside_screen() {
        let menu = open_menu();
        let mut canvas = Canvas::default();
        menu.draw(&SCREEN, Some([10.0, 10.0]), &mut canvas);
        assert!(canvas.commands.len() > 4);
        for command in &canvas.commands {
            if let qf_render::canvas::HudDrawCmd::Pic(rect) = command {
                assert!(rect.x >= 0.0 && rect.y >= 0.0);
                assert!(
                    rect.x + rect.w <= SCREEN.width + 0.01
                        && rect.y + rect.h <= SCREEN.height + 0.01
                );
            }
        }
    }

    #[test]
    fn volume_slider_click_drag_and_release_cover_the_full_range() {
        let mut menu = Menu::sound_settings(0.8);
        menu.open();
        let (_, rows) = menu.layout(&SCREEN);
        let track = slider_bounds(&rows[0]);
        let y = rows[0].y + rows[0].h * 0.5;

        assert_eq!(menu.click(&SCREEN, [rows[0].x + 1.0, y]), None);
        assert!(!menu.is_dragging_slider());
        assert_eq!(
            menu.click(&SCREEN, [track.x, y]),
            Some(UiAction::SetMasterVolume(0.0))
        );
        assert!(menu.is_dragging_slider());
        assert_eq!(
            menu.drag(&SCREEN, [track.x + track.w * 0.5, y + 100.0]),
            Some(UiAction::SetMasterVolume(0.5))
        );
        menu.hover(&SCREEN, [rows[1].x + 1.0, rows[1].y + 1.0]);
        assert_eq!(menu.selected(), 0);
        assert_eq!(
            menu.drag(&SCREEN, [track.x + track.w + 100.0, y]),
            Some(UiAction::SetMasterVolume(1.0))
        );
        assert_eq!(
            menu.drag(&SCREEN, [track.x - 100.0, y]),
            Some(UiAction::SetMasterVolume(0.0))
        );
        menu.pointer_up();
        assert_eq!(menu.drag(&SCREEN, [track.x, y]), None);
        assert_eq!(
            menu.click(&SCREEN, [track.x + track.w, y]),
            Some(UiAction::SetMasterVolume(1.0))
        );
        assert!(menu.is_dragging_slider());
        menu.close();
        assert!(!menu.is_dragging_slider());
    }

    #[test]
    fn reverb_slider_click_emits_a_bounded_amount() {
        let mut menu = Menu::sound_settings_with_reverb(0.8, 1.0);
        menu.open();
        let (_, rows) = menu.layout(&SCREEN);
        let track = slider_bounds(&rows[1]);
        let y = rows[1].y + rows[1].h * 0.5;

        assert_eq!(
            menu.click(&SCREEN, [track.x + track.w * 0.4, y]),
            Some(UiAction::SetReverbAmount(0.4))
        );
    }

    #[test]
    fn settings_sliders_adjust_and_display_the_current_values() {
        let mut menu = Menu::new(
            "SETTINGS",
            vec![
                MenuItem {
                    label: "FIELD OF VIEW".into(),
                    action: UiAction::SetFov(90),
                },
                MenuItem {
                    label: "SENSITIVITY".into(),
                    action: UiAction::SetSensitivity(3.2),
                },
                MenuItem {
                    label: "BOTS".into(),
                    action: UiAction::Frontend(FrontendCommand::SetBots(31)),
                },
            ],
        );
        menu.open();
        assert_eq!(
            slider_value_label(&menu.items[0].action).as_deref(),
            Some("90")
        );
        assert_eq!(
            slider_value_label(&menu.items[1].action).as_deref(),
            Some("3.2")
        );
        assert_eq!(
            slider_value_label(&menu.items[2].action).as_deref(),
            Some("31")
        );

        let (_, rows) = menu.layout(&SCREEN);
        let y = |row: &Bounds| row.y + row.h * 0.5;
        let fov_track = slider_bounds(&rows[0]);
        assert_eq!(
            menu.click(&SCREEN, [fov_track.x + fov_track.w / 3.0, y(&rows[0])]),
            Some(UiAction::SetFov(61))
        );
        menu.pointer_up();
        let (_, rows) = menu.layout(&SCREEN);
        let fov_track = slider_bounds(&rows[0]);
        assert_eq!(
            menu.click(&SCREEN, [fov_track.x + fov_track.w, y(&rows[0])]),
            Some(UiAction::SetFov(178))
        );
        menu.pointer_up();

        let (_, rows) = menu.layout(&SCREEN);
        let sensitivity_track = slider_bounds(&rows[1]);
        assert_eq!(
            menu.click(
                &SCREEN,
                [sensitivity_track.x + sensitivity_track.w, y(&rows[1])],
            ),
            Some(UiAction::SetSensitivity(20.0))
        );
        menu.pointer_up();

        let (_, rows) = menu.layout(&SCREEN);
        let bots_track = slider_bounds(&rows[2]);
        assert_eq!(
            menu.click(&SCREEN, [bots_track.x + bots_track.w * 0.51, y(&rows[2])]),
            Some(UiAction::Frontend(FrontendCommand::SetBots(32)))
        );
    }

    #[test]
    fn sound_sliders_keyboard_adjust_and_clamp_without_activating() {
        let mut menu = Menu::sound_settings_with_reverb(0.8, 0.5);
        menu.open();
        assert_eq!(menu.key(MenuKey::Activate), None);
        assert_eq!(
            menu.key(MenuKey::Left),
            Some(UiAction::SetMasterVolume(0.75))
        );
        assert_eq!(
            menu.key(MenuKey::Right),
            Some(UiAction::SetMasterVolume(0.8))
        );
        menu.set_master_volume(0.01);
        assert_eq!(
            menu.key(MenuKey::Left),
            Some(UiAction::SetMasterVolume(0.0))
        );
        assert_eq!(menu.key(MenuKey::Left), None);
        menu.set_master_volume(0.99);
        assert_eq!(
            menu.key(MenuKey::Right),
            Some(UiAction::SetMasterVolume(1.0))
        );
        assert_eq!(menu.key(MenuKey::Right), None);

        menu.set_selected(1);
        assert_eq!(
            menu.key(MenuKey::Left),
            Some(UiAction::SetReverbAmount(0.45))
        );
        assert_eq!(
            menu.key(MenuKey::Right),
            Some(UiAction::SetReverbAmount(0.5))
        );
        menu.set_reverb_amount(0.01);
        assert_eq!(
            menu.key(MenuKey::Left),
            Some(UiAction::SetReverbAmount(0.0))
        );
        assert_eq!(menu.key(MenuKey::Left), None);
        menu.set_reverb_amount(0.99);
        assert_eq!(
            menu.key(MenuKey::Right),
            Some(UiAction::SetReverbAmount(1.0))
        );
        assert_eq!(menu.key(MenuKey::Right), None);

        menu.set_selected(2);
        assert_eq!(menu.key(MenuKey::Right), None);
        assert_eq!(menu.key(MenuKey::Activate), Some(UiAction::BackToPause));
    }

    #[test]
    fn volume_slider_draws_a_changing_track_at_each_scale() {
        for scale in [1.0, 2.0] {
            let screen = Screen { scale, ..SCREEN };
            let mut muted = Menu::sound_settings(0.0);
            let mut full = Menu::sound_settings(1.0);
            muted.open();
            full.open();
            let (panel, rows) = muted.layout(&screen);
            let track = slider_bounds(&rows[0]);
            assert!(panel.contains([track.x, track.y]));
            assert!(panel.contains([track.x + track.w, track.y + track.h - 1.0]));
            let point = [track.x + track.w * 0.5, track.y + track.h * 0.5];
            let color_at = |canvas: &Canvas| {
                canvas
                    .commands
                    .iter()
                    .rev()
                    .find_map(|command| {
                        let qf_render::canvas::HudDrawCmd::Pic(rect) = command else {
                            return None;
                        };
                        (point[0] >= rect.x
                            && point[0] < rect.x + rect.w
                            && point[1] >= rect.y
                            && point[1] < rect.y + rect.h)
                            .then_some(rect.color)
                    })
                    .unwrap()
            };
            let mut muted_canvas = Canvas::default();
            let mut full_canvas = Canvas::default();
            muted.draw(&screen, None, &mut muted_canvas);
            full.draw(&screen, None, &mut full_canvas);
            assert_ne!(color_at(&muted_canvas), color_at(&full_canvas));
        }
    }

    #[test]
    fn disabled_items_do_not_activate_and_selection_scrolls_into_view() {
        let mut menu = Menu::new(
            "TEST",
            (0..20)
                .map(|index| MenuItem {
                    label: format!("ITEM {index}"),
                    action: if index == 19 {
                        UiAction::Unavailable("not implemented".into())
                    } else {
                        UiAction::ResumeGame
                    },
                })
                .collect(),
        );
        menu.open();
        menu.set_selected(19);
        let screen = Screen {
            width: 320.0,
            height: 180.0,
            scale: 1.0,
        };
        let (panel, rows) = menu.layout(&screen);
        assert!(panel.contains([rows[19].x, rows[19].y]));
        assert_eq!(menu.key(MenuKey::Activate), None);
        assert_eq!(
            menu.click(&screen, [rows[19].x + 1.0, rows[19].y + 1.0]),
            None
        );
    }

    #[test]
    fn scroll_position_survives_hover_and_moves_up_from_the_bottom() {
        let screen = Screen {
            width: 320.0,
            height: 180.0,
            scale: 1.0,
        };
        let mut menu = Menu::new(
            "TEST",
            (0..20)
                .map(|index| MenuItem {
                    label: format!("ITEM {index}"),
                    action: UiAction::ResumeGame,
                })
                .collect(),
        );
        menu.open();
        menu.set_selected(19);

        let (_, rows) = menu.layout(&screen);
        assert_eq!(rows.iter().position(|row| row.w > 0.0), Some(16));
        let top_y = rows[16].y;
        menu.hover(&screen, [rows[16].x + 1.0, rows[16].y + 1.0]);
        assert_eq!(menu.selected(), 16);
        let (_, hovered_rows) = menu.layout(&screen);
        assert_eq!(hovered_rows[16].y, top_y);

        menu.set_selected(19);
        for _ in 0..4 {
            menu.key(MenuKey::Up);
        }
        let (_, scrolled_rows) = menu.layout(&screen);
        assert_eq!(scrolled_rows.iter().position(|row| row.w > 0.0), Some(15));
        assert_eq!(scrolled_rows[15].y, top_y);
    }

    #[test]
    fn scrollbar_thumb_tracks_the_visible_window() {
        let screen = Screen {
            width: 320.0,
            height: 180.0,
            scale: 1.0,
        };
        let short = Menu::new(
            "SHORT",
            (0..3)
                .map(|index| MenuItem {
                    label: format!("ITEM {index}"),
                    action: UiAction::ResumeGame,
                })
                .collect(),
        );
        let (panel, rows) = short.layout(&screen);
        let margin = screen.width.min(screen.height) * 0.04;
        let available_height = (screen.height - margin * 2.0).max(1.0);
        let pad = (panel.w.min(available_height) * 0.02).min(available_height * 0.05);
        assert!(short.scrollbar_bounds(&rows, pad).is_none());

        let mut long = Menu::new(
            "LONG",
            (0..20)
                .map(|index| MenuItem {
                    label: format!("ITEM {index}"),
                    action: UiAction::ResumeGame,
                })
                .collect(),
        );
        long.open();
        long.set_selected(19);
        let (panel, rows) = long.layout(&screen);
        let pad = (panel.w.min(available_height) * 0.02).min(available_height * 0.05);
        let (track, thumb) = long.scrollbar_bounds(&rows, pad).unwrap();
        assert!(track.contains([thumb.x, thumb.y]));
        assert!(thumb.y > track.y);

        long.set_selected(0);
        let (_, rows) = long.layout(&screen);
        let (_, top_thumb) = long.scrollbar_bounds(&rows, pad).unwrap();
        assert_eq!(top_thumb.y, track.y);
    }

    #[test]
    fn wheel_and_dragged_scrollbar_move_the_visible_rows() {
        let screen = Screen {
            width: 320.0,
            height: 180.0,
            scale: 1.0,
        };
        let mut menu = Menu::new(
            "LONG",
            (0..20)
                .map(|index| MenuItem {
                    label: format!("ITEM {index}"),
                    action: UiAction::ResumeGame,
                })
                .collect(),
        );
        menu.open();
        let (_, initial_rows) = menu.layout(&screen);
        assert_eq!(initial_rows.iter().position(|row| row.w > 0.0), Some(0));

        menu.scroll_by(&screen, 1);
        let (_, wheel_rows) = menu.layout(&screen);
        assert_eq!(wheel_rows.iter().position(|row| row.w > 0.0), Some(1));
        menu.scroll_by(&screen, -1);
        let (_, top_rows) = menu.layout(&screen);
        assert_eq!(top_rows.iter().position(|row| row.w > 0.0), Some(0));

        let (panel, rows) = menu.layout(&screen);
        let pad = menu_pad(panel.w, &screen);
        let (track, _) = menu.scrollbar_bounds(&rows, pad).unwrap();
        let cursor = [track.x + track.w * 0.5, track.y + track.h * 0.75];
        assert_eq!(menu.click(&screen, cursor), None);
        assert!(menu.is_dragging_pointer());
        menu.drag(&screen, [cursor[0], track.y + track.h * 0.9]);
        let (_, dragged_rows) = menu.layout(&screen);
        assert!(dragged_rows.iter().position(|row| row.w > 0.0).unwrap() > 0);
        menu.pointer_up();
        assert!(!menu.is_dragging_pointer());
    }

    #[test]
    fn bomb_loadout_values_resolve_to_their_weapon_icons() {
        let primary = UiAction::SetOption {
            command: "primary".into(),
            args: "rl eb".into(),
        };
        assert_eq!(
            weapon_icon_paths(&primary),
            [
                "gfx/hud/icons/weapon/rocket",
                "gfx/hud/icons/weapon/electro"
            ]
        );
        assert!(
            weapon_icon_paths(&UiAction::SetOption {
                command: "carrier".into(),
                args: "on".into(),
            })
            .is_empty()
        );
    }

    #[test]
    fn model_preview_emits_a_rotating_animated_iqm_draw() {
        let mut menu = Menu::new(
            "PLAYER MODEL",
            vec![MenuItem {
                label: "VICIOUS".into(),
                action: UiAction::ResumeGame,
            }],
        );
        menu.set_row_previews(vec![Some(MenuPreview::Model {
            model: "models/players/viciious/tris.iqm".into(),
            skin: Some("models/players/viciious/default.skin".into()),
            animation_config: "models/players/viciious/animation.cfg".into(),
        })]);
        menu.open();
        let mut canvas = Canvas::default();
        menu.draw(&SCREEN, None, &mut canvas);

        assert_eq!(canvas.models_3d.len(), 1);
        let draw = &canvas.models_3d[0];
        assert_eq!(draw.models, ["models/players/viciious/tris.iqm"]);
        assert_eq!(
            draw.skin.as_deref(),
            Some("models/players/viciious/default.skin")
        );
        assert_eq!(
            draw.animation_config.as_deref(),
            Some("models/players/viciious/animation.cfg")
        );
        assert!(draw.animation_time_seconds >= 0.0);
        assert!(draw.w > 0.0 && draw.h > 0.0);
    }

    #[test]
    fn existing_low_fov_and_sensitivity_do_not_jump_up_on_decrease() {
        let mut menu = Menu::new(
            "SETTINGS",
            vec![
                MenuItem {
                    label: "FOV".into(),
                    action: UiAction::SetFov(2),
                },
                MenuItem {
                    label: "SENSITIVITY".into(),
                    action: UiAction::SetSensitivity(0.1),
                },
            ],
        );
        menu.open();
        assert_eq!(menu.key(MenuKey::Left), None);
        menu.set_selected(1);
        assert_eq!(menu.key(MenuKey::Left), None);
    }
}
