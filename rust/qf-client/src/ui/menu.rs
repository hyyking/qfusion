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

use crate::command::{FrontendCommand, FrontendPage, InputContext, TeamChoice};
use crate::session::GametypeKind;
use qf_render::canvas::{Canvas, Screen};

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

const PANEL_WIDTH: f32 = 480.0;
const ROW_HEIGHT: f32 = 44.0;
const PAD: f32 = 12.0;
const SLIDER_STEP_PERCENT: f32 = 5.0;

fn slider_bounds(row: &Bounds, _label: &str, _screen: &Screen) -> Bounds {
    Bounds {
        x: row.x + row.w * 0.48,
        y: row.y,
        w: row.w * 0.32,
        h: row.h,
    }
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
    dragging_slider: Option<usize>,
    dim_background: bool,
    /// Command produced by Escape/back navigation.
    pub back_action: UiAction,
}

impl Menu {
    /// Create a closed menu with a title, items, and resume as the default back action.
    pub fn new(title: &str, items: Vec<MenuItem>) -> Self {
        Self {
            open: false,
            title: title.to_owned(),
            items,
            selected: 0,
            dragging_slider: None,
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

    /// Build the sound settings menu with a master-volume slider.
    pub fn sound_settings(volume: f32) -> Self {
        let volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            tracing::warn!(volume, "invalid master volume for sound settings");
            qf_audio::system::DEFAULT_MASTER_VOLUME
        };
        Self::new(
            "SOUND SETTINGS",
            vec![
                MenuItem {
                    label: "VOLUME".into(),
                    action: UiAction::SetMasterVolume(volume),
                },
                MenuItem {
                    label: "BACK".into(),
                    action: UiAction::BackToPause,
                },
            ],
        )
        .set_back_action(UiAction::BackToPause)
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
        self.dragging_slider = None;
    }

    /// Close the menu without changing its title/items/selection.
    pub fn close(&mut self) {
        self.open = false;
        self.dragging_slider = None;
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

    /// Return the current item index.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Return all menu items in display order.
    pub fn items(&self) -> &[MenuItem] {
        &self.items
    }

    /// Update any displayed master-volume slider without emitting an action.
    pub(crate) fn set_master_volume(&mut self, volume: f32) {
        for item in &mut self.items {
            if let UiAction::SetMasterVolume(current) = &mut item.action {
                *current = volume;
            }
        }
    }

    /// Return whether a slider is currently capturing a pointer drag.
    pub fn is_dragging_slider(&self) -> bool {
        self.dragging_slider.is_some()
    }

    /// Calculate panel and item bounds in the supplied screen-pixel coordinate system.
    ///
    /// Layout width/height scale with [`qf_render::canvas::Screen::scale`]; the panel is centered in the screen.
    /// The returned item bounds exclude the outer panel padding.
    pub fn layout(&self, screen: &Screen) -> (Bounds, Vec<Bounds>) {
        let scale = screen.scale.max(0.1);
        let margin = (PAD * scale).min(screen.width.min(screen.height) * 0.1);
        let width = (PANEL_WIDTH * scale).min((screen.width - margin * 2.0).max(0.0));
        let available_height = (screen.height - margin * 2.0).max(1.0);
        let header = (64.0 * scale).min(available_height * 0.4);
        let pad = (PAD * scale).min(available_height * 0.05);
        let row_space = (available_height - header - pad * 2.0).max(1.0);
        let row = (ROW_HEIGHT * scale).min(row_space);
        let visible = ((row_space / row).floor() as usize).max(1);
        let count = self.items.len().min(visible);
        let height = header + pad * 2.0 + row * count as f32;
        let panel = Bounds {
            x: (screen.width - width) * 0.5,
            y: (screen.height - height) * 0.5,
            w: width,
            h: height,
        };
        let first = self.selected.saturating_sub(visible.saturating_sub(1));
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
                    w: (width - pad * 2.0).max(0.0),
                    h: row,
                }
            })
            .collect();
        (panel, items)
    }

    /// Selects the item under the cursor, if any.
    pub fn hover(&mut self, screen: &Screen, cursor: [f32; 2]) {
        if !self.open || self.is_dragging_slider() {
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
        let (_, items) = self.layout(screen);
        let i = items.iter().position(|b| b.contains(cursor))?;
        self.selected = i;
        if matches!(self.items[i].action, UiAction::SetMasterVolume(_)) {
            let track = slider_bounds(&items[i], &self.items[i].label, screen);
            let half_thumb = 4.0 * screen.scale;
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
        let i = self.dragging_slider?;
        let (_, items) = self.layout(screen);
        let track = slider_bounds(items.get(i)?, &self.items[i].label, screen);
        self.slider_at(i, &track, cursor[0])
    }

    /// Release any captured slider drag.
    pub fn pointer_up(&mut self) {
        self.dragging_slider = None;
    }

    fn slider_at(&mut self, index: usize, track: &Bounds, x: f32) -> Option<UiAction> {
        let percent = ((x - track.x) / track.w * 100.0).round().clamp(0.0, 100.0);
        self.update_slider(index, percent / 100.0)
    }

    fn update_slider(&mut self, index: usize, volume: f32) -> Option<UiAction> {
        let UiAction::SetMasterVolume(current) = &mut self.items[index].action else {
            return None;
        };
        if *current == volume {
            return None;
        }
        *current = volume;
        Some(UiAction::SetMasterVolume(volume))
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
                if let UiAction::SetMasterVolume(volume) = self.items[self.selected].action {
                    let step = if key == MenuKey::Left {
                        -SLIDER_STEP_PERCENT
                    } else {
                        SLIDER_STEP_PERCENT
                    };
                    let percent = (volume * 100.0).round();
                    return self
                        .update_slider(self.selected, (percent + step).clamp(0.0, 100.0) / 100.0);
                }
                return adjusted_action(&self.items[self.selected].action, direction);
            }
            MenuKey::Activate => {
                if !matches!(
                    self.items[self.selected].action,
                    UiAction::SetMasterVolume(_) | UiAction::Unavailable(_)
                ) {
                    return Some(self.items[self.selected].action.clone());
                }
            }
            MenuKey::Back => return Some(self.back_action.clone()),
        }
        None
    }

    /// Draw a dimmed-screen panel, styled text, selection, and optional cursor.
    pub fn draw(&self, screen: &Screen, _cursor: Option<[f32; 2]>, canvas: &mut Canvas) {
        if !self.open {
            return;
        }
        let scale = screen.scale.max(0.1);
        let pad = PAD * scale;
        if self.dim_background {
            canvas.draw_solid_rect(0.0, 0.0, screen.width, screen.height, [0.0, 0.0, 0.0, 0.55]);
        }
        let (panel, items) = self.layout(screen);
        panel.draw(canvas, style::PANEL);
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
        let title_size = (24.0 * scale).min(panel.h * 0.15).max(1.0);
        let title = style::fit_label(&self.title, (panel.w - pad * 6.0).max(1.0), title_size);
        style::text(
            canvas,
            title,
            [
                panel.x + pad * 2.0,
                panel.y + (32.0 * scale).min(panel.h * 0.2),
            ],
            title_size,
            style::TEXT,
            true,
            Some((panel.w - pad * 6.0).max(1.0)),
        );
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
            if let UiAction::SetMasterVolume(volume) = &item.action {
                let track = slider_bounds(bounds, &item.label, screen);
                let center_y = bounds.y + bounds.h * 0.5;
                style::text(
                    canvas,
                    &item.label,
                    [bounds.x + pad, center_y],
                    size,
                    color,
                    false,
                    Some((track.x - bounds.x - pad * 2.0).max(1.0)),
                );
                let bar = Bounds {
                    x: track.x,
                    y: center_y - 2.0 * screen.scale,
                    w: track.w,
                    h: 4.0 * screen.scale,
                };
                bar.draw(canvas, [0.3, 0.34, 0.4, 1.0]);
                if *volume > 0.0 {
                    Bounds {
                        w: bar.w * volume,
                        ..bar
                    }
                    .draw(canvas, style::ACCENT);
                }
                Bounds {
                    x: bar.x + bar.w * volume - 4.0 * scale,
                    y: center_y - 6.0 * scale,
                    w: 8.0 * scale,
                    h: 12.0 * scale,
                }
                .draw(canvas, style::TEXT);
                style::text(
                    canvas,
                    format!("{}%", (volume * 100.0).round() as u32),
                    [track.x + track.w + pad, center_y],
                    size,
                    color,
                    false,
                    None,
                );
                continue;
            }
            let label = style::fit_label(&item.label, (bounds.w - pad * 2.0).max(1.0), size);
            style::text(
                canvas,
                label,
                [bounds.x + pad, bounds.y + bounds.h * 0.5],
                size,
                color,
                false,
                Some((bounds.w - pad * 2.0).max(1.0)),
            );
        }
    }
}

fn adjusted_action(action: &UiAction, direction: i8) -> Option<UiAction> {
    match action {
        UiAction::Frontend(FrontendCommand::AdjustBots(_)) => {
            Some(UiAction::Frontend(FrontendCommand::AdjustBots(direction)))
        }
        UiAction::SetFov(value) => {
            let next =
                (*value + f32::from(direction) * 5.0).clamp(value.min(2.0), value.max(178.0));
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
    fn layout_scales_with_dpi() {
        let menu = open_menu();
        let large = Screen {
            width: 1400.0,
            height: 900.0,
            ..SCREEN
        };
        let (a, _) = menu.layout(&large);
        let (b, _) = menu.layout(&Screen {
            scale: 2.0,
            ..large
        });
        assert!((b.w - a.w * 2.0).abs() < 0.01);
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
        let track = slider_bounds(&rows[0], "VOLUME", &SCREEN);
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
    fn volume_slider_keyboard_adjusts_and_clamps_without_activating() {
        let mut menu = Menu::sound_settings(0.8);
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
            let track = slider_bounds(&rows[0], "VOLUME", &screen);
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
    fn existing_low_fov_and_sensitivity_do_not_jump_up_on_decrease() {
        let mut menu = Menu::new(
            "SETTINGS",
            vec![
                MenuItem {
                    label: "FOV".into(),
                    action: UiAction::SetFov(1.5),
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
