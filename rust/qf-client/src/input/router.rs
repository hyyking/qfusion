//! Winit event translation from UI/game context into input state and commands.
//!
//! Keyboard routing differs by [`crate::command::InputContext`]: menu context allows only named
//! global shortcuts, game context adds weapon/keybind and look controls, and the console
//! contexts do not route gameplay character keys here. Pointer and mouse-wheel functions update
//! [`crate::input::state::InputState`] but do not perform window grabbing themselves.
//!
//! # Example
//!
//! ```
//! use qf_client::command::ClientCommand;
//! use qf_client::config::keybinds::Keybinds;
//! use qf_client::input::{InputState, translate_keyboard_input};
//! use qf_client::command::InputContext;
//! use winit::event::ElementState;
//! use winit::keyboard::{Key, NamedKey};
//!
//! let mut state = InputState::new([0.0; 3], 3.0, 100.0);
//! let commands = translate_keyboard_input(
//!     &mut state,
//!     &Keybinds::default(),
//!     InputContext::Game,
//!     Some(winit::keyboard::KeyCode::F11),
//!     &Key::Named(NamedKey::F11),
//!     ElementState::Pressed,
//!     false,
//! );
//! assert_eq!(commands, vec![ClientCommand::ToggleFullscreen]);
//! ```

use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use winit::keyboard::{Key, KeyCode, NamedKey};

use crate::command::{ClientCommand, CommandQueue, InputContext};
use crate::config::keybinds::{Binding, BindingAction, Keybinds};

use super::state::{InputState, SENSITIVITY_STEP};

/// Global UI keyboard event representation.
#[derive(Clone, Debug, PartialEq)]
pub enum UiKeyEvent {
    /// Request exit.
    Quit,
    /// Toggle fullscreen.
    ToggleFullscreen,
    /// Open the pause/in-game menu.
    OpenPauseMenu,
    /// Change sensitivity to the carried value.
    AdjustSensitivity(f32),
    /// Start or stop recording.
    ToggleRecording,
}

/// Logical menu navigation key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuNavKey {
    /// Move selection to the previous/upper item.
    Up,
    /// Move selection to the next/lower item.
    Down,
    /// Decrease the selected slider value.
    Left,
    /// Increase the selected slider value.
    Right,
    /// Activate the selected item.
    Activate,
    /// Trigger the menu's back action.
    Back,
}

#[allow(clippy::too_many_arguments)]
/// Route one keyboard event into held state and queued client commands.
///
/// In game context, a physical key updates held state and routes its configured binding. UI
/// contexts retain only modifier keys for global shortcuts; gameplay bindings are not routed
/// while a menu is active. Repeated and released key events do not create one-shot commands.
///
/// The `Console` context receives no routes from this function.
pub fn route_keyboard_input(
    state: &mut InputState,
    keybinds: &Keybinds,
    context: InputContext,
    code: Option<KeyCode>,
    logical: &Key,
    element_state: ElementState,
    repeat: bool,
    queue: &mut CommandQueue,
) {
    if let Some(code) = code {
        if context == InputContext::Game {
            state.update_physical_key_with_keybinds(code, element_state, keybinds);
        } else if matches!(
            code,
            KeyCode::ShiftLeft
                | KeyCode::ShiftRight
                | KeyCode::AltLeft
                | KeyCode::AltRight
                | KeyCode::ControlLeft
                | KeyCode::ControlRight
        ) {
            if element_state == ElementState::Pressed {
                state.pressed_keys.insert(code);
            } else {
                state.pressed_keys.remove(&code);
            }
        } else if element_state == ElementState::Released {
            state.pressed_keys.remove(&code);
        }
    }
    if context == InputContext::Menu {
        if element_state == ElementState::Pressed && !repeat {
            match logical {
                Key::Named(NamedKey::F11) => queue.push(ClientCommand::ToggleFullscreen),
                Key::Named(NamedKey::Enter) if state.alt_held() => {
                    queue.push(ClientCommand::ToggleFullscreen)
                }
                Key::Named(NamedKey::Escape) if state.shift_held() => {
                    queue.push(ClientCommand::Quit)
                }
                Key::Named(NamedKey::F9) => queue.push(ClientCommand::ToggleRecording),
                _ => {}
            }
        }
        return;
    }
    if context != InputContext::Game || element_state != ElementState::Pressed || repeat {
        return;
    }

    match logical {
        Key::Named(NamedKey::F11) => {
            queue.push(ClientCommand::ToggleFullscreen);
            return;
        }
        Key::Named(NamedKey::Enter) if state.alt_held() => {
            queue.push(ClientCommand::ToggleFullscreen);
            return;
        }
        Key::Named(NamedKey::Escape) => {
            queue.push(if state.shift_held() {
                ClientCommand::Quit
            } else {
                ClientCommand::OpenPauseMenu
            });
            return;
        }
        Key::Character(key)
            if (key.as_ref() == "+" || key.as_ref() == "=")
                && code.is_none_or(|code| code == KeyCode::Equal) =>
        {
            let sensitivity = state.adjust_sensitivity(SENSITIVITY_STEP);
            queue.push(ClientCommand::AdjustSensitivity(sensitivity));
            return;
        }
        Key::Character(key)
            if (key.as_ref() == "-" || key.as_ref() == "_")
                && code.is_none_or(|code| code == KeyCode::Minus) =>
        {
            let sensitivity = state.adjust_sensitivity(-SENSITIVITY_STEP);
            queue.push(ClientCommand::AdjustSensitivity(sensitivity));
            return;
        }
        Key::Named(NamedKey::F9) => {
            queue.push(ClientCommand::ToggleRecording);
            return;
        }
        _ => {}
    }
    let action = code
        .and_then(|code| keybinds.action_for_binding(Binding::Keyboard(code)))
        .or_else(|| {
            if code.is_none() {
                match logical {
                    Key::Character(typed) => keybinds.binding_action_for(typed.as_ref()),
                    _ => None,
                }
            } else {
                None
            }
        });
    if let Some(action) = action {
        route_binding_action(action, state, keybinds, queue);
    }
}

/// Route a keyboard event and return the resulting commands as an owned vector.
///
/// This convenience wrapper uses a local [`CommandQueue`] and drains it before returning.
pub fn translate_keyboard_input(
    state: &mut InputState,
    keybinds: &Keybinds,
    context: InputContext,
    code: Option<KeyCode>,
    logical: &Key,
    element_state: ElementState,
    repeat: bool,
) -> Vec<ClientCommand> {
    let mut queue = CommandQueue::default();
    route_keyboard_input(
        state,
        keybinds,
        context,
        code,
        logical,
        element_state,
        repeat,
        &mut queue,
    );
    queue.drain().collect()
}

/// Route left/right mouse button state while accounting for grab and UI mode.
///
/// Left fire is held only while the window is grabbed and no UI is active.  Pressing left
/// while not grabbed is left to the host window to acquire grab.  Right mouse updates the
/// special-action edge only while grabbed and outside UI.
pub fn route_mouse_input(
    state: &mut InputState,
    button: MouseButton,
    element_state: ElementState,
    ui_active: bool,
) {
    let keybinds = Keybinds::default();
    let mut queue = CommandQueue::default();
    route_mouse_input_with_bindings(
        state,
        button,
        element_state,
        ui_active,
        &keybinds,
        &mut queue,
    );
}

/// Route a mouse button using the active binding map.
pub fn route_mouse_input_with_bindings(
    state: &mut InputState,
    button: MouseButton,
    element_state: ElementState,
    ui_active: bool,
    keybinds: &Keybinds,
    queue: &mut CommandQueue,
) {
    if ui_active {
        return;
    }
    if state.mouse_grabbed && element_state == ElementState::Pressed {
        state.pressed_mouse_buttons.insert(button);
    } else {
        state.pressed_mouse_buttons.remove(&button);
    }
    state.refresh_bound_actions(keybinds);
    if state.mouse_grabbed
        && element_state == ElementState::Pressed
        && let Some(action) = keybinds.action_for_binding(Binding::Mouse(button))
    {
        route_binding_action(action, state, keybinds, queue);
    }
}

/// Convert a mouse wheel event into one-shot weapon cycle input.
///
/// Events are ignored unless the mouse is grabbed and no UI is active.  Line deltas use their
/// vertical value directly; pixel deltas divide vertical pixels by 40 and round to whole
/// weapon steps.  Positive wheel lines move the cycle in the negative direction.
pub fn route_mouse_wheel(state: &mut InputState, delta: MouseScrollDelta, ui_active: bool) {
    let keybinds = Keybinds::default();
    let mut queue = CommandQueue::default();
    route_mouse_wheel_with_bindings(state, delta, ui_active, &keybinds, &mut queue);
}

/// Route a mouse-wheel input using the active binding map.
pub fn route_mouse_wheel_with_bindings(
    state: &mut InputState,
    delta: MouseScrollDelta,
    ui_active: bool,
    keybinds: &Keybinds,
    queue: &mut CommandQueue,
) {
    if !state.mouse_grabbed || ui_active {
        return;
    }
    let lines = match delta {
        MouseScrollDelta::LineDelta(_, y) => y,
        MouseScrollDelta::PixelDelta(position) => position.y as f32 / 40.0,
    };
    let steps = lines.round() as i32;
    if steps == 0 {
        return;
    }
    let binding = if lines > 0.0 {
        Binding::WheelUp
    } else {
        Binding::WheelDown
    };
    if let Some(action) = keybinds.action_for_binding(binding) {
        match action {
            BindingAction::NextWeapon => state.weapon_input.cycle(steps.saturating_abs()),
            BindingAction::PreviousWeapon => state.weapon_input.cycle(-steps.saturating_abs()),
            _ => route_binding_action(action, state, keybinds, queue),
        }
    }
}

fn route_binding_action(
    action: BindingAction,
    state: &mut InputState,
    keybinds: &Keybinds,
    queue: &mut CommandQueue,
) {
    match action {
        BindingAction::NextWeapon => state.weapon_input.cycle(1),
        BindingAction::PreviousWeapon => state.weapon_input.cycle(-1),
        BindingAction::SelectWeapon(_) => {
            if let Some(digit) = action.weapon_digit() {
                state.weapon_input.select_key(&digit.to_string());
            }
        }
        _ => {
            if let Some(command) = keybinds.command_for_action(action) {
                queue.push(command);
            }
        }
    }
}

/// Store a Winit cursor position, casting doubles to the input state's `f32` screen coordinates.
pub fn route_cursor_moved(state: &mut InputState, x: f64, y: f64) {
    state.cursor = [x as f32, y as f32];
}

/// Apply focus state to mouse grab.
///
/// A focused window acquires grab only when no UI is active.  Losing focus clears gameplay
/// inputs and releases grab.
pub fn route_focused(state: &mut InputState, focused: bool, ui_active: bool) {
    if focused {
        if !ui_active {
            state.set_grab_state(true);
        }
    } else {
        state.on_focus_lost();
    }
}

/// Translate a menu logical key into a menu navigation key.
///
/// Enter activates only when Alt is not held, and Escape goes back only when Shift is not
/// held. Arrow keys navigate rows or adjust a selected slider.
pub fn menu_key_for(logical: &Key, shift: bool, alt: bool) -> Option<MenuNavKey> {
    match logical {
        Key::Named(NamedKey::ArrowUp) => Some(MenuNavKey::Up),
        Key::Named(NamedKey::ArrowDown) => Some(MenuNavKey::Down),
        Key::Named(NamedKey::Tab) if shift => Some(MenuNavKey::Up),
        Key::Named(NamedKey::Tab) => Some(MenuNavKey::Down),
        Key::Named(NamedKey::ArrowLeft) => Some(MenuNavKey::Left),
        Key::Named(NamedKey::ArrowRight) => Some(MenuNavKey::Right),
        Key::Named(NamedKey::Enter) if !alt => Some(MenuNavKey::Activate),
        Key::Named(NamedKey::Escape) if !shift => Some(MenuNavKey::Back),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_fullscreen_quit_escape_and_recording() {
        let mut state = InputState::new([0.0; 3], 3.0, 100.0);
        let binds = Keybinds::default();
        let mut queue = CommandQueue::default();
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            Some(KeyCode::F11),
            &Key::Named(NamedKey::F11),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            Some(KeyCode::Escape),
            &Key::Named(NamedKey::Escape),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        assert_eq!(
            queue.drain().collect::<Vec<_>>(),
            vec![
                ClientCommand::ToggleFullscreen,
                ClientCommand::OpenPauseMenu
            ]
        );
    }

    #[test]
    fn routes_sensitivity_weapons_and_keybind_commands() {
        let mut state = InputState::new([0.0; 3], 3.0, 100.0);
        let binds = Keybinds::default();
        let mut queue = CommandQueue::default();
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            None,
            &Key::Character("+".into()),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            None,
            &Key::Character("5".into()),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            None,
            &Key::Character("g".into()),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        let commands = queue.drain().collect::<Vec<_>>();
        assert!(matches!(
            commands.first(),
            Some(ClientCommand::AdjustSensitivity(3.5))
        ));
        assert!(commands.contains(&ClientCommand::GameCommand {
            name: "drop".into(),
            args: String::new()
        }));
    }

    #[test]
    fn menu_context_allows_only_named_global_shortcuts() {
        let mut state = InputState::new([0.0; 3], 3.0, 100.0);
        let binds = Keybinds::default();
        let mut queue = CommandQueue::default();

        state.pressed_keys.insert(KeyCode::ShiftLeft);
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Menu,
            Some(KeyCode::Escape),
            &Key::Named(NamedKey::Escape),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        assert_eq!(
            menu_key_for(&Key::Named(NamedKey::Escape), true, false),
            None
        );

        state.pressed_keys.remove(&KeyCode::ShiftLeft);
        state.pressed_keys.insert(KeyCode::AltLeft);
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Menu,
            Some(KeyCode::Enter),
            &Key::Named(NamedKey::Enter),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        assert_eq!(
            menu_key_for(&Key::Named(NamedKey::Enter), false, true),
            None
        );

        state.pressed_keys.remove(&KeyCode::AltLeft);
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Menu,
            Some(KeyCode::F9),
            &Key::Named(NamedKey::F9),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Menu,
            Some(KeyCode::KeyG),
            &Key::Character("g".into()),
            ElementState::Pressed,
            false,
            &mut queue,
        );

        assert_eq!(
            queue.drain().collect::<Vec<_>>(),
            vec![
                ClientCommand::Quit,
                ClientCommand::ToggleFullscreen,
                ClientCommand::ToggleRecording,
            ]
        );
    }

    #[test]
    fn menu_routes_horizontal_arrows_and_tab_navigation() {
        assert_eq!(
            menu_key_for(&Key::Named(NamedKey::ArrowLeft), false, false),
            Some(MenuNavKey::Left)
        );
        assert_eq!(
            menu_key_for(&Key::Named(NamedKey::ArrowRight), false, false),
            Some(MenuNavKey::Right)
        );
        assert_eq!(
            menu_key_for(&Key::Named(NamedKey::Tab), false, false),
            Some(MenuNavKey::Down)
        );
        assert_eq!(
            menu_key_for(&Key::Named(NamedKey::Tab), true, false),
            Some(MenuNavKey::Up)
        );
    }

    #[test]
    fn mouse_wheel_mouse_and_focus_update_input() {
        let mut state = InputState::new([0.0; 3], 3.0, 100.0);
        state.set_grab_state(true);
        route_mouse_input(&mut state, MouseButton::Right, ElementState::Pressed, false);
        assert!(state.right_mouse_down);
        route_mouse_wheel(&mut state, MouseScrollDelta::LineDelta(0.0, 1.0), false);
        route_cursor_moved(&mut state, 12.0, 34.0);
        assert_eq!(state.cursor, [12.0, 34.0]);
        route_focused(&mut state, false, false);
        assert!(!state.mouse_grabbed);
    }

    #[test]
    fn menu_keys_and_right_click_never_latch_gameplay_input() {
        let mut state = InputState::new([0.0; 3], 3.0, 100.0);
        let binds = Keybinds::default();
        let mut queue = CommandQueue::default();
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Menu,
            Some(KeyCode::KeyW),
            &Key::Character("w".into()),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        assert!(!state.pressed_keys.contains(&KeyCode::KeyW));
        state.set_grab_state(true);
        route_mouse_input(&mut state, MouseButton::Right, ElementState::Pressed, true);
        assert!(!state.right_mouse_down);
        assert!(!state.peek_special_edge());
    }

    #[test]
    fn focus_menu_and_generation_changes_clear_all_gameplay_edges() {
        let mut state = InputState::new([0.0; 3], 3.0, 100.0);
        state.set_grab_state(true);
        state.update_physical_key(KeyCode::Space, ElementState::Pressed);
        route_mouse_input(&mut state, MouseButton::Right, ElementState::Pressed, false);
        route_mouse_input(&mut state, MouseButton::Left, ElementState::Pressed, false);
        assert!(state.peek_action_edges().0);
        assert!(state.peek_action_edges().1);
        assert!(state.weapon_input.peek().fire);

        route_focused(&mut state, false, false);
        assert!(!state.pressed_keys.contains(&KeyCode::Space));
        assert!(!state.right_mouse_down);
        assert!(!state.weapon_input.peek().fire);
        route_focused(&mut state, true, false);
        assert!(!state.peek_action_edges().0);
        assert!(!state.peek_action_edges().1);

        state.update_physical_key(KeyCode::KeyW, ElementState::Pressed);
        state.set_special_held(true);
        state.weapon_input.set_fire(true);
        state.on_generation_transition();
        assert!(!state.pressed_keys.contains(&KeyCode::KeyW));
        assert!(!state.right_mouse_down);
        assert!(!state.weapon_input.peek().fire);
        assert!(!state.peek_action_edges().0);
        assert!(!state.peek_action_edges().1);
    }

    #[test]
    fn configured_keyboard_mouse_and_wheel_bindings_drive_gameplay() {
        let mut binds = Keybinds::default();
        binds
            .bind(BindingAction::MoveForward, Binding::Keyboard(KeyCode::KeyI))
            .unwrap();
        binds
            .bind(
                BindingAction::SelectWeapon(2),
                Binding::Keyboard(KeyCode::KeyQ),
            )
            .unwrap();
        binds
            .bind(BindingAction::Special, Binding::Keyboard(KeyCode::KeyE))
            .unwrap();
        binds
            .bind(BindingAction::Fire, Binding::Mouse(MouseButton::Middle))
            .unwrap();
        binds
            .bind(BindingAction::NextWeapon, Binding::WheelUp)
            .unwrap();

        let mut state = InputState::new([0.0; 3], 3.0, 100.0);
        let mut queue = CommandQueue::default();
        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            Some(KeyCode::KeyI),
            &Key::Character("i".into()),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        assert_eq!(
            state
                .step_frame_input_with_keybinds(std::time::Duration::ZERO, 0, true, true, &binds,)
                .forward,
            1.0
        );

        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            Some(KeyCode::KeyQ),
            &Key::Character("q".into()),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        assert_eq!(
            state.weapon_input.peek().select,
            qf_sim::combat::WeaponId::ALL.get(2).copied()
        );

        route_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            Some(KeyCode::KeyE),
            &Key::Character("e".into()),
            ElementState::Pressed,
            false,
            &mut queue,
        );
        assert!(state.right_mouse_down);
        assert!(state.peek_action_edges_with_keybinds(&binds).1);

        state.set_grab_state(true);
        route_mouse_input_with_bindings(
            &mut state,
            MouseButton::Middle,
            ElementState::Pressed,
            false,
            &binds,
            &mut queue,
        );
        assert!(state.weapon_input.is_firing());
        route_mouse_wheel_with_bindings(
            &mut state,
            MouseScrollDelta::LineDelta(0.0, 1.0),
            false,
            &binds,
            &mut queue,
        );
        assert_eq!(state.weapon_input.peek().cycle, 1);
        assert!(queue.is_empty());
    }

    #[test]
    fn numpad_plus_binding_is_not_swallowed_by_sensitivity_shortcut() {
        let mut binds = Keybinds::default();
        binds
            .bind(
                BindingAction::Client(crate::config::keybinds::Action::DropBomb),
                Binding::Keyboard(KeyCode::NumpadAdd),
            )
            .unwrap();
        let mut state = InputState::new([0.0; 3], 3.0, 100.0);
        let commands = translate_keyboard_input(
            &mut state,
            &binds,
            InputContext::Game,
            Some(KeyCode::NumpadAdd),
            &Key::Character("+".into()),
            ElementState::Pressed,
            false,
        );

        assert_eq!(
            commands,
            vec![ClientCommand::GameCommand {
                name: "drop".into(),
                args: String::new(),
            }]
        );
        assert_eq!(state.sensitivity, 3.0);
    }
}
