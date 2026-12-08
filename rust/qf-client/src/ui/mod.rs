//! UI state for disconnected and in-game menus.
//!
//! [`crate::ui::UiManager`] owns the currently open menu, routes pointer and keyboard
//! input to it, and draws it onto the HUD canvas. Menu actions are represented by
//! [`crate::command::ClientCommand`] values and are applied by the application command handler.
//! The module re-exports the menu toolkit used by event handling.

pub(crate) mod catalog;
pub(crate) mod font;
pub(crate) mod frontend;
pub(crate) mod frontend_assets;
pub mod loadout;
pub mod menu;
pub(crate) mod progress;
pub(crate) mod style;

use loadout::authoritative_page_id;
pub use loadout::options_menu;
pub use menu::{Bounds, LobbyMenuContext, Menu, MenuItem, MenuKey, UiAction};

use crate::command::{InputContext, LoadoutMenuId, TeamChoice};
use crate::config::keybinds::Keybinds;
use crate::hud::layout::HudLayout;
use qf_render::canvas::{Canvas, Screen};

/// Coordinates the active menu and cursor overlay.
pub struct UiManager {
    /// Current pause, lobby, team, options, sound, or HUD settings menu.
    pub menu: Menu,
    /// Latest cursor position in screen pixels.
    pub cursor: [f32; 2],
    option_menu_id: Option<LoadoutMenuId>,
}

impl Default for UiManager {
    fn default() -> Self {
        Self {
            menu: Menu::pause(),
            cursor: [0.0, 0.0],
            option_menu_id: None,
        }
    }
}

impl UiManager {
    /// Return whether a menu is currently active.
    pub fn is_active(&self) -> bool {
        self.menu.is_open()
    }

    /// Select the input context for the currently active UI.
    ///
    pub fn input_context(&self) -> InputContext {
        if self.menu.is_open() {
            InputContext::Menu
        } else {
            InputContext::Game
        }
    }

    /// Replace the menu with the generic pause menu and open it.
    pub fn open_pause(&mut self) {
        self.option_menu_id = None;
        self.menu = Menu::pause();
        self.menu.open();
    }

    /// Replace the menu with the session-specific lobby/in-game menu and open it.
    ///
    pub fn open_in_game(&mut self, ctx: &LobbyMenuContext) {
        self.option_menu_id = None;
        self.menu = Menu::in_game(ctx);
        self.menu.open();
    }

    /// Replace the menu with a HUD settings menu for the supplied layout and presets.
    pub fn open_hud_settings(&mut self, layout: &HudLayout, available_huds: &[String]) {
        self.option_menu_id = None;
        self.menu = Menu::hud_settings(layout, available_huds);
        self.menu.open();
    }

    /// Replace the menu with sound settings for the current volume and default reverb amount.
    pub fn open_sound_settings(&mut self, volume: f32) {
        self.open_sound_settings_with_reverb(volume, crate::config::audio::DEFAULT_REVERB_AMOUNT);
    }

    /// Replace the menu with sound settings for the current volume and reverb amount.
    pub fn open_sound_settings_with_reverb(&mut self, volume: f32, reverb_amount: f32) {
        self.option_menu_id = None;
        self.menu = Menu::sound_settings_with_reverb(volume, reverb_amount);
        self.menu.open();
    }

    /// Replace the current screen with the keyboard, mouse, and wheel binding editor.
    pub fn open_keybindings(&mut self, keybinds: &Keybinds) {
        self.option_menu_id = None;
        self.menu = Menu::keybindings(keybinds);
        self.menu.open();
    }

    /// Rebuild the binding editor after an assignment while retaining its selected row.
    pub fn refresh_keybindings(&mut self, selected: usize, keybinds: &Keybinds) {
        self.option_menu_id = None;
        self.menu = Menu::keybindings(keybinds);
        self.menu.open();
        self.menu.set_selected(selected);
    }

    /// Rebuild the HUD settings menu and restore a bounded selected index.
    pub fn refresh_hud_settings(
        &mut self,
        selected: usize,
        layout: &HudLayout,
        available_huds: &[String],
    ) {
        self.option_menu_id = None;
        self.menu = Menu::hud_settings(layout, available_huds);
        self.menu.set_selected(selected);
        self.menu.open();
    }

    /// Replace the menu with team selection and open it.
    pub fn open_team(&mut self, current: TeamChoice) {
        self.option_menu_id = None;
        self.menu = Menu::team(current);
        self.menu.open();
    }

    /// Replace the menu with the requested schema-driven options page and open it.
    pub fn open_loadout(
        &mut self,
        schema: &[qf_protocol::GametypeOptionDef],
        values: &std::collections::BTreeMap<String, String>,
        id: LoadoutMenuId,
    ) {
        self.option_menu_id = Some(id.clone());
        self.menu = options_menu(schema, values, &id);
        self.menu.open();
    }

    /// Rebuild the open options page from authoritative values without losing its selection.
    pub fn refresh_loadout(
        &mut self,
        schema: &[qf_protocol::GametypeOptionDef],
        values: &std::collections::BTreeMap<String, String>,
    ) {
        let Some(id) = self.option_menu_id.clone() else {
            return;
        };
        let id = authoritative_page_id(schema, values, &id);
        self.option_menu_id = Some(id.clone());
        let selected = self.menu.selected();
        self.menu = options_menu(schema, values, &id);
        self.menu.open();
        self.menu.set_selected(selected);
    }

    /// Return the identifier for the currently open options page, if any.
    pub fn option_menu_id(&self) -> Option<&LoadoutMenuId> {
        self.option_menu_id.as_ref()
    }

    /// Close the menu.
    pub fn close_menu(&mut self) {
        self.option_menu_id = None;
        self.menu.close();
    }

    /// Update cursor state and hover-highlight the menu.
    pub fn pointer_hover(&mut self, screen: &Screen, cursor: [f32; 2]) {
        self.cursor = cursor;
        self.menu.hover(screen, cursor);
    }
    /// End a menu slider pointer drag.
    pub fn pointer_up(&mut self) {
        self.menu.pointer_up();
    }

    /// Return whether a menu slider or scrollbar currently owns the pointer.
    pub fn is_dragging_pointer(&self) -> bool {
        self.menu.is_dragging_pointer()
    }

    /// Scroll the menu viewport and keep its selected row visible.
    pub fn scroll_by(&mut self, screen: &Screen, steps: i32) {
        self.menu.scroll_by(screen, steps);
    }

    pub(crate) fn model_preview_bounds(&self, screen: &Screen) -> Option<Bounds> {
        self.menu.model_preview_bounds(screen)
    }

    /// Update a captured menu slider drag.
    pub fn pointer_drag(&mut self, screen: &Screen, cursor: [f32; 2]) -> Option<UiAction> {
        self.cursor = cursor;
        self.menu.drag(screen, cursor)
    }
    /// Update cursor state and activate a menu item under the pointer.
    ///
    /// Clicking outside menu items or while the menu is closed returns `None`.
    pub fn pointer_click(&mut self, screen: &Screen, cursor: [f32; 2]) -> Option<UiAction> {
        self.cursor = cursor;
        self.menu.click(screen, cursor)
    }

    /// Route menu-key navigation and activation.
    pub fn key(&mut self, key: MenuKey) -> Option<UiAction> {
        self.menu.key(key)
    }
    /// Draw the open menu above the existing HUD canvas.
    pub fn draw(&self, screen: &Screen, canvas: &mut Canvas) {
        if self.menu.is_open() {
            for rect in std::mem::take(&mut canvas.rects) {
                canvas.draw_solid_rect(rect.x, rect.y, rect.w, rect.h, rect.color);
            }
        }
        self.menu.draw(screen, Some(self.cursor), canvas);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qf_protocol::{GametypeOptionDef, OptionChoice, OptionKind};
    use std::collections::BTreeMap;

    #[test]
    fn refresh_moves_to_the_page_containing_the_authoritative_selection() {
        let choices = (0..20)
            .map(|index| OptionChoice {
                value: format!("choice{index}"),
                label: format!("Choice {index}"),
            })
            .collect();
        let schema = [GametypeOptionDef {
            id: "map".into(),
            label: "Map".into(),
            command: "map".into(),
            kind: OptionKind::SingleSelect,
            choices,
        }];
        let mut values = BTreeMap::from([("map".to_owned(), "choice1".to_owned())]);
        let mut ui = UiManager::default();
        ui.open_loadout(
            &schema,
            &values,
            LoadoutMenuId::Option {
                id: "map".into(),
                page: 0,
            },
        );
        assert_eq!(ui.menu.title(), "MAP [1/2]");
        values.insert("map".into(), "choice18".into());
        ui.refresh_loadout(&schema, &values);
        assert_eq!(ui.menu.title(), "MAP [2/2]");
        assert!(
            ui.menu
                .items()
                .iter()
                .any(|item| item.label == "> CHOICE 18")
        );
    }

    #[test]
    fn open_options_refreshes_from_authority_without_optimistic_mutation() {
        let schema = [GametypeOptionDef {
            id: "carrier".into(),
            label: "Carrier".into(),
            command: "carrier".into(),
            kind: OptionKind::Toggle,
            choices: vec![
                OptionChoice {
                    value: "on".into(),
                    label: "On".into(),
                },
                OptionChoice {
                    value: "off".into(),
                    label: "Off".into(),
                },
            ],
        }];
        let mut values = BTreeMap::from([("carrier".to_owned(), "on".to_owned())]);
        let mut ui = UiManager::default();
        ui.open_loadout(&schema, &values, LoadoutMenuId::Loadout);
        assert_eq!(ui.menu.items()[0].label, "CARRIER: ON");
        assert_eq!(
            ui.key(MenuKey::Activate),
            Some(UiAction::SetOption {
                command: "carrier".into(),
                args: "off".into()
            })
        );
        assert_eq!(ui.menu.items()[0].label, "CARRIER: ON");
        values.insert("carrier".into(), "off".into());
        ui.refresh_loadout(&schema, &values);
        assert_eq!(ui.menu.items()[0].label, "CARRIER: OFF");
        assert_eq!(ui.menu.selected(), 0);
    }

    #[test]
    fn keybinding_menu_lists_current_bindings_and_reset_action() {
        let keybinds = Keybinds::default();
        let mut ui = UiManager::default();
        ui.open_keybindings(&keybinds);

        assert_eq!(ui.menu.title(), "KEY BINDINGS");
        assert_eq!(
            ui.menu.items().len(),
            crate::config::keybinds::BindingAction::ALL.len() + 2
        );
        assert_eq!(ui.menu.items()[0].label, "MOVE FORWARD: W");
        assert_eq!(
            ui.menu.items()[0].action,
            crate::command::ClientCommand::BeginKeybindingCapture(
                crate::config::keybinds::BindingAction::MoveForward
            )
        );
        assert_eq!(
            ui.menu.items()[crate::config::keybinds::BindingAction::ALL.len()].action,
            crate::command::ClientCommand::ResetKeybindings
        );
        let weapon_one = crate::config::keybinds::BindingAction::ALL
            .iter()
            .position(|action| *action == crate::config::keybinds::BindingAction::SelectWeapon(0))
            .unwrap();
        let weapon_ten = crate::config::keybinds::BindingAction::ALL
            .iter()
            .position(|action| *action == crate::config::keybinds::BindingAction::SelectWeapon(9))
            .unwrap();
        assert_eq!(ui.menu.items()[weapon_one].label, "GUNBLADE (1): 1");
        assert_eq!(ui.menu.items()[weapon_ten].label, "INSTAGUN (0): 0");
    }
}
