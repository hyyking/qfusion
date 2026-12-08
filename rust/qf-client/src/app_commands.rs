//! Application adapters for queued network-client commands.

use winit::event_loop::ActiveEventLoop;
use winit::window::{CursorGrabMode, Fullscreen, ImePurpose};

use crate::app::App;
use crate::audio::GameSound;
use crate::command::{
    ClientCommand, FrontendCommand, FrontendField, FrontendPage, LoadoutMenuId, TeamChoice,
};
use crate::hud::Screen;
use crate::session::{RecorderEvent, SessionSnapshot};
use crate::ui::LobbyMenuContext;

impl App {
    /// Current authoritative snapshot, when the network session is active.
    pub(crate) fn current_snapshot(&self) -> Option<SessionSnapshot> {
        self.session.active().map(|active| active.snapshot())
    }

    /// Initialize audio from the verified active session, including one-shot initial speaker events.
    pub(crate) fn start_audio(&mut self) {
        let Some(active) = self.session.active() else {
            return;
        };
        match GameSound::from_init_with_volume(
            active.audio_init_data(),
            self.audio_settings.master_volume,
        ) {
            Ok(mut audio) => {
                audio.set_reverb_amount(self.audio_settings.reverb_amount);
                self.audio = Some(audio);
            }
            Err(error) => tracing::warn!(%error, "audio unavailable (press B to retry)"),
        }
    }

    /// Try to acquire confined/locked mouse grab and synchronize cursor/input state.
    pub(crate) fn set_mouse_grab(&mut self, grab: bool) {
        let grab = grab && self.session.active().is_some() && self.fatal_error.is_none();
        let Some(window) = &self.window else { return };
        let grabbed = grab
            && window
                .set_cursor_grab(CursorGrabMode::Confined)
                .or_else(|_| window.set_cursor_grab(CursorGrabMode::Locked))
                .is_ok();
        if !grabbed {
            let _ = window.set_cursor_grab(CursorGrabMode::None);
            self.input.clear_gameplay_inputs();
        }
        window.set_cursor_visible(!grabbed);
        self.input.set_grab_state(grabbed);
        self.input.on_ui_transition(self.ui.is_active());
    }

    /// Compute physical pixel size and Winit DPI scale for HUD/UI layout.
    pub(crate) fn screen(&self) -> Screen {
        let [width, height] = self
            .renderer
            .as_ref()
            .map(crate::client_renderer::ClientRenderer::size)
            .unwrap_or([1.0, 1.0]);
        Screen {
            width,
            height,
            scale: self
                .window
                .as_ref()
                .map_or(1.0, |window| window.scale_factor() as f32),
        }
    }

    /// Toggle borderless fullscreen and resize the existing surface.
    pub(crate) fn toggle_fullscreen(&mut self) {
        let Some(window) = &self.window else { return };
        let fullscreen = window.fullscreen().is_none();
        window.set_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
        if let Some(renderer) = &mut self.renderer {
            let size = window.inner_size();
            renderer.resize(size.width, size.height);
        }
        if self.input.mouse_grabbed {
            self.set_mouse_grab(true);
        }
    }

    /// Retry audio initialization if needed, then play the test menu sound.
    pub(crate) fn play_sound(&mut self) {
        if self.audio.is_none() {
            self.start_audio();
        }
        if let Some(audio) = &mut self.audio {
            audio.play_test_sound();
        }
    }

    /// Apply a recorder lifecycle event to the HUD and trace log.
    pub(crate) fn recording_status(&mut self, event: RecorderEvent) {
        let path = self
            .session
            .latest()
            .recording_path
            .as_ref()
            .map(|path| path.display().to_string());
        match event {
            RecorderEvent::Started => {
                if let Some(hud) = &mut self.hud {
                    hud.record.set_recording(0);
                    hud.record.show_message("REC STARTED");
                }
                tracing::info!(path = path.as_deref().unwrap_or(""), "recording started");
            }
            RecorderEvent::NeedWalkMode => {
                if let Some(hud) = &mut self.hud {
                    hud.record.show_message("REC NEED WALK");
                }
                tracing::warn!("recording needs an active walking player");
            }
            RecorderEvent::TickCount(ticks) => {
                if let Some(hud) = &mut self.hud {
                    hud.record.set_recording(ticks);
                }
            }
            RecorderEvent::Saved => {
                if let Some(hud) = &mut self.hud {
                    hud.record.show_message("REC SAVED");
                }
            }
            RecorderEvent::SaveFailed => {
                if let Some(hud) = &mut self.hud {
                    hud.record.show_message("REC FAILED");
                }
            }
        }
    }

    /// Start recording from the current verified map and exact predicted walking state.
    pub(crate) fn start_recording(&mut self, path: Option<std::path::PathBuf>) -> RecorderEvent {
        match self.session.start_recording(path) {
            Ok(event) => {
                self.recording_status(event);
                event
            }
            Err(error) => {
                self.set_command_notice(format!("RECORDING FAILED: {error}"));
                RecorderEvent::NeedWalkMode
            }
        }
    }

    /// Start the CLI-requested recording once, retaining its path until walking is available.
    pub(crate) fn try_start_auto_recording(&mut self) {
        let Some(path) = self.auto_record_path.clone() else {
            return;
        };
        if self.session.latest().recording
            || !self
                .session
                .active()
                .is_some_and(|active| active.local_walk_pmove_state().is_some())
        {
            return;
        }
        if self.start_recording(Some(path)) == RecorderEvent::Started {
            self.auto_record_path = None;
        }
    }

    /// Stop and flush the active recording.
    pub(crate) fn stop_recording(&mut self) {
        if self.session.latest().recording {
            match self.session.stop_recording() {
                Ok(event) => self.recording_status(event),
                Err(error) => self.set_command_notice(format!("RECORDING STOP FAILED: {error}")),
            }
        }
    }

    /// Refresh the HUD recording tick counter after network stepping.
    pub(crate) fn collect_recorded_ticks(&mut self) {
        let view = self.session.latest();
        if view.recording {
            self.recording_status(RecorderEvent::TickCount(view.recording_ticks));
        }
    }

    /// Build the lobby context from authoritative active-session values.
    pub(crate) fn lobby_menu_context(&self) -> Option<LobbyMenuContext> {
        let active = self.session.active()?;
        let snapshot = active.snapshot();
        Some(LobbyMenuContext {
            gametype: snapshot.gametype,
            match_state: snapshot.match_state,
            team_choice: snapshot.team_choice,
            is_spectating: snapshot.is_spectating,
            can_ready: snapshot.can_ready,
            is_ready: snapshot.is_ready,
            has_options: !active.options_schema.is_empty(),
        })
    }

    /// Open the active network lobby and release mouse grab.
    pub(crate) fn open_in_game_menu(&mut self) {
        if let Some(ctx) = self.lobby_menu_context() {
            self.ui.open_in_game(&ctx);
            self.lobby_menu_open = true;
            self.team_menu_open = false;
            self.last_lobby_context = Some(ctx);
            self.input.on_ui_transition(true);
            self.set_mouse_grab(false);
        }
    }

    /// Rebuild the HUD settings menu and save the selected layout.
    pub(crate) fn refresh_hud_settings(&mut self, selected: usize) {
        if let Some(hud) = &mut self.hud {
            self.ui
                .refresh_hud_settings(selected, &hud.layout, &hud.available_huds);
            if let Err(error) = hud.try_save_layout() {
                tracing::error!(%error, "HUD settings not saved");
                self.set_command_notice(format!("HUD SETTINGS NOT SAVED: {error}"));
            }
        }
    }

    /// Apply a master-volume change and persist it after keyboard or pointer interaction.
    pub(crate) fn set_master_volume(&mut self, volume: f32) {
        if !volume.is_finite() {
            tracing::warn!(volume, "invalid master volume ignored");
            return;
        }
        let volume = volume.clamp(0.0, 1.0);
        self.ui.menu.set_master_volume(volume);
        if self.audio_settings.master_volume == volume {
            return;
        }
        self.audio_settings.master_volume = volume;
        self.audio_settings_dirty = true;
        if let Some(audio) = &mut self.audio {
            audio.set_master_volume(volume);
        }
        if !self.ui.menu.is_dragging_slider() {
            self.save_audio_settings();
        }
    }

    /// Apply a reverb-amount change and persist it after keyboard or pointer interaction.
    pub(crate) fn set_reverb_amount(&mut self, amount: f32) {
        if !amount.is_finite() {
            tracing::warn!(amount, "invalid reverb amount ignored");
            return;
        }
        let amount = amount.clamp(0.0, 1.0);
        self.ui.menu.set_reverb_amount(amount);
        if self.audio_settings.reverb_amount == amount {
            return;
        }
        self.audio_settings.reverb_amount = amount;
        self.audio_settings_dirty = true;
        if let Some(audio) = &mut self.audio {
            audio.set_reverb_amount(amount);
        }
        if !self.ui.menu.is_dragging_slider() {
            self.save_audio_settings();
        }
    }

    /// Save pending audio changes; retain them for retry if saving fails.
    pub(crate) fn save_audio_settings(&mut self) {
        if !self.audio_settings_dirty {
            return;
        }
        if let Some(path) = &self.audio_settings_path {
            match self.audio_settings.save(path) {
                Ok(()) => {
                    self.audio_settings_dirty = false;
                    if self
                        .command_notice
                        .as_deref()
                        .is_some_and(|notice| notice.starts_with("SOUND SETTINGS NOT SAVED:"))
                    {
                        self.command_notice = None;
                        self.refresh_window_title();
                    }
                }
                Err(error) => {
                    tracing::error!(path = %path.display(), %error, "audio settings not saved");
                    self.set_command_notice(format!("SOUND SETTINGS NOT SAVED: {error}"));
                }
            }
        } else {
            tracing::warn!("audio settings not saved: configuration directory unavailable");
            self.set_command_notice("SOUND SETTINGS NOT SAVED: NO CONFIGURATION DIRECTORY");
        }
    }

    /// Save a pending keybinding change; retain it for retry if saving fails.
    pub(crate) fn save_keybinds(&mut self) {
        if !self.keybinds_dirty {
            return;
        }
        let Some(path) = self.keybinds_settings_path.as_deref() else {
            tracing::warn!("key bindings not saved: configuration directory unavailable");
            self.set_command_notice("KEY BINDINGS NOT SAVED: NO CONFIGURATION DIRECTORY");
            return;
        };
        match self.keybinds.save(path) {
            Ok(()) => {
                self.keybinds_dirty = false;
                if self
                    .command_notice
                    .as_deref()
                    .is_some_and(|notice| notice.starts_with("KEY BINDINGS NOT SAVED:"))
                {
                    self.command_notice = None;
                    self.refresh_window_title();
                }
            }
            Err(error) => {
                tracing::error!(path = %path.display(), %error, "key bindings not saved");
                self.set_command_notice(format!("KEY BINDINGS NOT SAVED: {error}"));
            }
        }
    }

    /// Open a schema-driven gametype options page when the server declares options.
    pub(crate) fn open_option_menu(&mut self, id: LoadoutMenuId) {
        let Some(active) = self.session.active() else {
            return;
        };
        if active.options_schema.is_empty() {
            return;
        }
        self.ui
            .open_loadout(&active.options_schema, &active.options_values, id);
        self.lobby_menu_open = false;
        self.team_menu_open = false;
        self.last_lobby_context = None;
        self.input.on_ui_transition(true);
        self.set_mouse_grab(false);
    }

    fn refresh_option_menu(&mut self) {
        if self.ui.option_menu_id().is_none() {
            return;
        }
        let Some(active) = self.session.active() else {
            return;
        };
        if active.options_schema.is_empty() {
            return;
        }
        self.ui
            .refresh_loadout(&active.options_schema, &active.options_values);
    }

    fn option_request_is_authoritative(&self, command: &str, args: &str) -> bool {
        let Some(active) = self.session.active() else {
            return false;
        };
        let Some(option) = active
            .options_schema
            .iter()
            .find(|option| option.command == command)
        else {
            return false;
        };
        let Some(value) = active
            .options_values
            .get(&option.id)
            .or_else(|| active.options_values.get(&option.command))
        else {
            return false;
        };
        option_values_match(option.kind, args, value)
    }

    fn frontend_error(&mut self, error: impl Into<String>) {
        self.frontend.error = Some(error.into());
        self.rebuild_frontend(true);
    }

    fn settings_visible(&self) -> bool {
        self.ui.menu.is_open()
            && self.frontend.page == FrontendPage::Settings
            && self.ui.menu.title() == "SETTINGS"
    }

    pub(crate) fn apply_frontend_command(&mut self, command: FrontendCommand) {
        match command {
            FrontendCommand::Open(page) => {
                self.frontend.quit_from_game = page == FrontendPage::Quit && !self.frontend_visible;
                if page == FrontendPage::Settings {
                    self.frontend.settings_from_game = !self.frontend_visible;
                }
                if self.frontend_visible
                    && self.renderer.is_some()
                    && matches!(page, FrontendPage::LocalMaps | FrontendPage::PlayerModels)
                {
                    self.refresh_frontend_assets();
                }
                self.lobby_menu_open = false;
                self.team_menu_open = false;
                self.last_lobby_context = None;
                self.frontend.page = page;
                self.frontend.error = None;
                if page == FrontendPage::LocalMaps
                    && self.frontend.catalog.is_none()
                    && !self.frontend.catalog_pending()
                {
                    self.frontend.start_catalog();
                }
                self.rebuild_frontend(false);
            }
            FrontendCommand::Edit(field) => {
                self.frontend.begin_edit(field);
                if let Some(window) = &self.window {
                    window.set_ime_purpose(if field == FrontendField::Password {
                        ImePurpose::Password
                    } else {
                        ImePurpose::Normal
                    });
                    window.set_ime_allowed(true);
                }
                self.rebuild_frontend(true);
            }
            FrontendCommand::ChooseBomb | FrontendCommand::ChooseFreeplay => {
                self.frontend.gametype = if matches!(command, FrontendCommand::ChooseBomb) {
                    crate::session::GametypeKind::Bomb
                } else {
                    crate::session::GametypeKind::Freeplay
                };
                if self.frontend_visible && self.renderer.is_some() {
                    self.refresh_frontend_assets();
                }
                self.frontend.page = FrontendPage::LocalMaps;
                self.frontend.start_catalog();
                self.rebuild_frontend(false);
            }
            FrontendCommand::SelectMap(index) => {
                let choice = self
                    .frontend
                    .catalog
                    .as_ref()
                    .and_then(|catalog| catalog.maps.get(index))
                    .cloned();
                if let Some(choice) = choice {
                    self.frontend.selected_map = Some(choice);
                    self.frontend.page = FrontendPage::LocalRules;
                    self.frontend.error = None;
                    self.rebuild_frontend(false);
                } else {
                    self.frontend_error("The selected map is no longer available");
                }
            }
            FrontendCommand::ChoosePlayerModel(index) => {
                let choice = self.frontend.player_models.get(index).cloned();
                if let Some(choice) = choice {
                    self.frontend.selected_player_model = Some(choice);
                    self.frontend.page = FrontendPage::Settings;
                    self.frontend.error = None;
                    self.player_animator = None;
                    self.player_animation_unavailable = false;
                    self.rebuild_frontend(false);
                } else {
                    self.frontend_error("The selected player model is no longer available");
                }
            }
            FrontendCommand::RescanMaps => {
                if self.frontend_visible && self.renderer.is_some() {
                    self.reload_frontend_assets();
                }
                self.frontend.start_catalog();
                self.start_font_lookup();
                self.rebuild_frontend(false);
            }
            FrontendCommand::AdjustBots(delta) => {
                self.frontend.bots =
                    (i16::from(self.frontend.bots) + i16::from(delta)).clamp(0, 63) as u8;
                self.rebuild_frontend(true);
            }
            FrontendCommand::SetBots(bots) => {
                self.frontend.bots = bots.min(63);
                self.ui
                    .menu
                    .set_slider_value(ClientCommand::Frontend(FrontendCommand::SetBots(
                        self.frontend.bots,
                    )));
            }
            FrontendCommand::ToggleDownloads => {
                self.frontend.no_downloads = !self.frontend.no_downloads;
                self.rebuild_frontend(true);
            }
            FrontendCommand::StartLocal => match self.frontend.local_options(&self.options) {
                Ok(options) => self.begin_launch(options),
                Err(error) => {
                    self.frontend_error(error);
                }
            },
            FrontendCommand::Connect => match self.frontend.remote_options(&self.options) {
                Ok(options) => self.begin_launch(options),
                Err(error) => {
                    self.frontend_error(error);
                }
            },
        }
    }

    /// Drain and apply queued commands in FIFO order.
    pub(crate) fn process_commands(&mut self, event_loop: &ActiveEventLoop) {
        let commands = self.commands.drain().collect::<Vec<_>>();
        for command in commands {
            let refresh_hud = matches!(
                &command,
                ClientCommand::CycleHudPreset
                    | ClientCommand::CycleSpeedMode
                    | ClientCommand::ToggleHudFps
                    | ClientCommand::ToggleHudMinimap
                    | ClientCommand::ToggleHudKeys
                    | ClientCommand::ToggleHudStrafe
                    | ClientCommand::ToggleHudTimers
                    | ClientCommand::CycleCrosshairStyle
                    | ClientCommand::CycleCrosshairColor
            );
            let selected = self.ui.menu.selected();
            match command {
                ClientCommand::ResumeGame => {
                    self.save_audio_settings();
                    self.save_keybinds();
                    self.binding_capture = None;
                    self.ui.close_menu();
                    self.lobby_menu_open = false;
                    self.team_menu_open = false;
                    self.last_lobby_context = None;
                    self.input.on_ui_transition(false);
                    self.set_mouse_grab(true);
                }
                ClientCommand::Quit => {
                    self.save_keybinds();
                    self.request_exit(event_loop);
                    break;
                }
                ClientCommand::Disconnect => {
                    self.save_keybinds();
                    self.return_to_menu();
                    break;
                }
                ClientCommand::Frontend(command) => {
                    self.save_keybinds();
                    let was_frontend = self.frontend_visible;
                    self.apply_frontend_command(command);
                    if was_frontend && !self.frontend_visible {
                        break;
                    }
                }
                ClientCommand::Unavailable(reason) => self.set_command_notice(reason),
                ClientCommand::BackToPause if self.settings_submenu => {
                    self.save_audio_settings();
                    self.save_keybinds();
                    self.binding_capture = None;
                    self.settings_submenu = false;
                    self.frontend.page = FrontendPage::Settings;
                    self.rebuild_frontend(false);
                }
                ClientCommand::OpenPauseMenu | ClientCommand::BackToPause
                    if self.frontend_visible =>
                {
                    self.save_audio_settings();
                    self.save_keybinds();
                    self.binding_capture = None;
                    self.frontend.page = FrontendPage::Settings;
                    self.rebuild_frontend(false);
                }
                ClientCommand::OpenPauseMenu | ClientCommand::BackToPause => {
                    self.save_audio_settings();
                    self.save_keybinds();
                    self.binding_capture = None;
                    self.open_in_game_menu();
                }
                ClientCommand::OpenHudSettings => {
                    if let Some(hud) = &self.hud {
                        self.settings_submenu = self.settings_visible();
                        self.ui.open_hud_settings(&hud.layout, &hud.available_huds);
                        self.lobby_menu_open = false;
                        self.team_menu_open = false;
                        self.last_lobby_context = None;
                        self.input.on_ui_transition(true);
                        self.set_mouse_grab(false);
                    }
                }
                ClientCommand::OpenSoundSettings => {
                    self.settings_submenu = self.settings_visible();
                    self.ui.open_sound_settings_with_reverb(
                        self.audio_settings.master_volume,
                        self.audio_settings.reverb_amount,
                    );
                    self.ui.menu.set_dim_background(!self.frontend_visible);
                    self.lobby_menu_open = false;
                    self.team_menu_open = false;
                    self.last_lobby_context = None;
                    self.input.on_ui_transition(true);
                    self.set_mouse_grab(false);
                }
                ClientCommand::OpenKeybindings => {
                    self.settings_submenu = self.settings_visible();
                    self.binding_capture = None;
                    self.ui.open_keybindings(&self.keybinds);
                    self.ui.menu.set_dim_background(!self.frontend_visible);
                    self.lobby_menu_open = false;
                    self.team_menu_open = false;
                    self.last_lobby_context = None;
                    self.input.on_ui_transition(true);
                    self.set_mouse_grab(false);
                }
                ClientCommand::BeginKeybindingCapture(action) => {
                    self.binding_capture = Some(action);
                    self.set_command_notice(format!(
                        "PRESS A KEY, MOUSE BUTTON OR WHEEL FOR {} - ESC TO CANCEL",
                        action.label()
                    ));
                }
                ClientCommand::ResetKeybindings => {
                    self.binding_capture = None;
                    self.keybinds.reset();
                    self.input.clear_gameplay_inputs();
                    self.keybinds_dirty = true;
                    self.save_keybinds();
                    self.ui.refresh_keybindings(selected, &self.keybinds);
                    self.ui.menu.set_dim_background(!self.frontend_visible);
                    if !self.keybinds_dirty {
                        self.command_notice = None;
                        self.refresh_window_title();
                    }
                }
                ClientCommand::OpenTeamMenu => {
                    if let Some(snapshot) = self.current_snapshot() {
                        self.ui.open_team(snapshot.team_choice);
                        self.lobby_menu_open = false;
                        self.team_menu_open = true;
                        self.last_lobby_context = self.lobby_menu_context();
                        self.input.on_ui_transition(true);
                        self.set_mouse_grab(false);
                    }
                }
                ClientCommand::OpenLoadoutMenu(id) => self.open_option_menu(id),
                ClientCommand::CycleHudPreset => {
                    if let Some(hud) = &mut self.hud {
                        hud.cycle_preset(&self.assets);
                    }
                }
                ClientCommand::CycleSpeedMode => {
                    if let Some(hud) = &mut self.hud {
                        hud.cycle_speed_mode();
                    }
                }
                ClientCommand::ToggleHudFps => {
                    if let Some(hud) = &mut self.hud {
                        hud.toggle_fps();
                    }
                }
                ClientCommand::ToggleHudMinimap => {
                    if let Some(hud) = &mut self.hud {
                        hud.toggle_minimap();
                    }
                }
                ClientCommand::ToggleHudKeys => {
                    if let Some(hud) = &mut self.hud {
                        hud.toggle_keys();
                    }
                }
                ClientCommand::ToggleHudStrafe => {
                    if let Some(hud) = &mut self.hud {
                        hud.toggle_strafe();
                    }
                }
                ClientCommand::ToggleHudTimers => {
                    if let Some(hud) = &mut self.hud {
                        hud.toggle_timers();
                    }
                }
                ClientCommand::CycleCrosshairStyle => {
                    if let Some(hud) = &mut self.hud {
                        hud.cycle_crosshair_style();
                    }
                }
                ClientCommand::CycleCrosshairColor => {
                    if let Some(hud) = &mut self.hud {
                        hud.cycle_crosshair_color();
                    }
                }
                ClientCommand::ToggleFullscreen => {
                    self.toggle_fullscreen();
                    if self.settings_visible() {
                        self.rebuild_frontend(true);
                    }
                }
                ClientCommand::AdjustSensitivity(value) => println!("sensitivity {value}"),
                ClientCommand::SetSensitivity(value) => {
                    if value.is_finite() && value > 0.0 {
                        self.input.sensitivity = value;
                        self.options.sensitivity = value;
                        if self.settings_visible() {
                            self.ui
                                .menu
                                .set_slider_value(ClientCommand::SetSensitivity(value));
                        }
                    } else {
                        self.set_command_notice("INVALID SENSITIVITY");
                    }
                }
                ClientCommand::SetFov(value) => {
                    if (2..=178).contains(&value) {
                        self.input.fov = value;
                        self.options.fov = value;
                        if let Some(renderer) = &mut self.renderer {
                            renderer.set_fov_x(f32::from(value));
                        }
                        if self.settings_visible() {
                            self.ui.menu.set_slider_value(ClientCommand::SetFov(value));
                        }
                    } else {
                        self.set_command_notice("INVALID FIELD OF VIEW");
                    }
                }
                ClientCommand::SetMasterVolume(value) => self.set_master_volume(value),
                ClientCommand::SetReverbAmount(value) => self.set_reverb_amount(value),
                ClientCommand::PlayTestSound => self.play_sound(),
                ClientCommand::ToggleRecording => {
                    if self.session.latest().recording {
                        self.stop_recording();
                    } else {
                        self.start_recording(None);
                    }
                }
                ClientCommand::SpectateCycleTarget => {
                    if let Err(error) = self.session.cycle_spectate_target() {
                        self.set_command_notice(format!("SPECTATE REQUEST FAILED: {error}"));
                    }
                }
                ClientCommand::SpectateToggleMode => {
                    if let Err(error) = self.session.toggle_spectate_mode() {
                        self.set_command_notice(format!("SPECTATE REQUEST FAILED: {error}"));
                    }
                }
                ClientCommand::SetTeam(choice) => {
                    let wire = match choice {
                        TeamChoice::Alpha => qf_protocol::messages::TeamChoiceWire::Alpha,
                        TeamChoice::Beta => qf_protocol::messages::TeamChoiceWire::Beta,
                        TeamChoice::AnyTeam => qf_protocol::messages::TeamChoiceWire::AnyTeam,
                        TeamChoice::Spectator => qf_protocol::messages::TeamChoiceWire::Spectator,
                    };
                    match self.session.join_team(wire) {
                        Ok(()) => {
                            self.pending_team = Some((choice, std::time::Instant::now()));
                            self.set_command_notice(
                                "TEAM CHANGE SENT; WAITING FOR SERVER CONFIRMATION",
                            );
                        }
                        Err(error) => {
                            self.set_command_notice(format!("TEAM CHANGE FAILED: {error}"))
                        }
                    }
                }
                ClientCommand::ToggleReady => {
                    let desired = self.current_snapshot().map(|snapshot| !snapshot.is_ready);
                    if let Some(snapshot) = self
                        .current_snapshot()
                        .filter(|snapshot| snapshot.can_ready)
                    {
                        match self.session.toggle_ready() {
                            Ok(()) => {
                                self.pending_ready = Some((
                                    desired.unwrap_or(snapshot.is_ready),
                                    std::time::Instant::now(),
                                ));
                                self.set_command_notice(
                                    "READY CHANGE SENT; WAITING FOR SERVER CONFIRMATION",
                                );
                            }
                            Err(error) => {
                                self.set_command_notice(format!("READY CHANGE FAILED: {error}"))
                            }
                        }
                    } else {
                        self.set_command_notice(
                            "READY CHANGE IS NOT AVAILABLE IN THE CURRENT ROUND",
                        );
                    }
                }
                ClientCommand::SetOption { command, args } => {
                    match self.session.set_option(command.clone(), args.clone()) {
                        Ok(()) => {
                            self.refresh_option_menu();
                            self.commands.push(ClientCommand::RefreshOptionsMenu {
                                command,
                                args,
                                remaining: 120,
                            });
                        }
                        Err(error) => {
                            self.set_command_notice(format!("OPTION REQUEST FAILED: {error}"))
                        }
                    }
                }
                ClientCommand::RefreshOptionsMenu {
                    command,
                    args,
                    remaining,
                } => {
                    self.refresh_option_menu();
                    if remaining > 0
                        && self.ui.option_menu_id().is_some()
                        && !self.option_request_is_authoritative(&command, &args)
                    {
                        self.commands.push(ClientCommand::RefreshOptionsMenu {
                            command,
                            args,
                            remaining: remaining - 1,
                        });
                    }
                }
                ClientCommand::GameCommand { name, args } => {
                    if let Err(error) = self.session.send_game_command(name, args) {
                        self.set_command_notice(format!("GAME COMMAND FAILED: {error}"));
                    }
                }
            }
            if refresh_hud {
                self.refresh_hud_settings(selected);
            }
        }
    }
}

fn option_values_match(kind: qf_protocol::OptionKind, requested: &str, value: &str) -> bool {
    match kind {
        qf_protocol::OptionKind::Toggle => {
            toggle_value(requested).is_some() && toggle_value(requested) == toggle_value(value)
        }
        qf_protocol::OptionKind::MultiSelect { count: 2 } => {
            let requested = requested.split_ascii_whitespace().collect::<Vec<_>>();
            let value = value.split_ascii_whitespace().collect::<Vec<_>>();
            requested.len() == 2
                && value.len() == 2
                && ((requested[0] == value[0] && requested[1] == value[1])
                    || (requested[0] == value[1] && requested[1] == value[0]))
        }
        _ => requested == value,
    }
}

fn toggle_value(value: &str) -> Option<bool> {
    if ["on", "true", "yes", "1"]
        .iter()
        .any(|truthy| value.eq_ignore_ascii_case(truthy))
    {
        Some(true)
    } else if ["off", "false", "no", "0"]
        .iter()
        .any(|falsey| value.eq_ignore_ascii_case(falsey))
    {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::audio::AudioSettings;
    use crate::ui::MenuKey;

    #[test]
    fn sound_sliders_persist_without_an_audio_device_and_flush_on_shutdown() {
        let action =
            crate::cli::parse_args_from(["--connect".to_owned(), "127.0.0.1:12345".to_owned()])
                .unwrap();
        let crate::cli::CliAction::Run(options) = action else {
            panic!("expected client options");
        };
        let mut app = App::new(&options, None);
        let path = std::env::temp_dir().join(format!(
            "qf-volume-app-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        app.audio_settings_path = Some(path.clone());
        app.audio_settings = AudioSettings::default();
        app.ui.open_sound_settings_with_reverb(
            app.audio_settings.master_volume,
            app.audio_settings.reverb_amount,
        );
        let Some(ClientCommand::SetMasterVolume(volume)) = app.ui.key(MenuKey::Left) else {
            panic!("slider did not produce a volume change");
        };
        app.set_master_volume(volume);
        assert!(app.audio.is_none());
        assert_eq!(AudioSettings::load(&path).0.master_volume, 0.75);
        app.ui.menu.set_selected(1);
        let Some(ClientCommand::SetReverbAmount(reverb_amount)) = app.ui.key(MenuKey::Left) else {
            panic!("slider did not produce a reverb change");
        };
        app.set_reverb_amount(reverb_amount);
        assert_eq!(AudioSettings::load(&path).0.reverb_amount, 0.95);

        app.audio_settings_path = Some(path.join("audio.toml"));
        app.set_master_volume(0.65);
        assert!(app.audio_settings_dirty);
        assert!(
            app.command_notice
                .as_deref()
                .is_some_and(|notice| notice.starts_with("SOUND SETTINGS NOT SAVED:"))
        );
        app.audio_settings_path = Some(path.clone());
        app.save_audio_settings();
        assert!(!app.audio_settings_dirty);
        assert!(app.command_notice.is_none());
        assert_eq!(AudioSettings::load(&path).0.master_volume, 0.65);
        assert_eq!(AudioSettings::load(&path).0.reverb_amount, 0.95);

        let screen = Screen {
            width: 1000.0,
            height: 600.0,
            scale: 1.0,
        };
        let (_, rows) = app.ui.menu.layout(&screen);
        let cursor = [rows[0].x + rows[0].w * 0.5, rows[0].y + rows[0].h * 0.5];
        let Some(ClientCommand::SetMasterVolume(dragged)) = app.ui.pointer_click(&screen, cursor)
        else {
            panic!("slider did not start a volume drag");
        };
        app.set_master_volume(dragged);
        assert!(app.audio_settings_dirty);
        assert_eq!(AudioSettings::load(&path).0.master_volume, 0.65);
        app.shutdown_session();
        assert!(!app.ui.menu.is_dragging_slider());
        assert_eq!(AudioSettings::load(&path).0.master_volume, dragged);
        assert!(!app.audio_settings_dirty);
        app.ui
            .open_sound_settings_with_reverb(dragged, app.audio_settings.reverb_amount);
        assert_eq!(
            app.ui.menu.items()[0].action,
            ClientCommand::SetMasterVolume(dragged)
        );
        assert_eq!(
            app.ui.menu.items()[1].action,
            ClientCommand::SetReverbAmount(0.95)
        );
        drop(app);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn option_ack_matching_uses_authoritative_values_without_ordering_assumptions() {
        assert!(option_values_match(
            qf_protocol::OptionKind::Toggle,
            "off",
            "0"
        ));
        assert!(!option_values_match(
            qf_protocol::OptionKind::Toggle,
            "on",
            "off"
        ));
        assert!(option_values_match(
            qf_protocol::OptionKind::MultiSelect { count: 2 },
            "rl lg",
            "lg rl"
        ));
        assert!(!option_values_match(
            qf_protocol::OptionKind::SingleSelect,
            "new",
            "old"
        ));
    }

    #[test]
    fn local_bot_control_respects_the_server_launch_limit() {
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(Vec::new()).unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        app.frontend.bots = 63;
        app.apply_frontend_command(FrontendCommand::AdjustBots(1));
        assert_eq!(app.frontend.bots, 63);
        app.frontend.bots = 0;
        app.apply_frontend_command(FrontendCommand::AdjustBots(-1));
        assert_eq!(app.frontend.bots, 0);
        app.apply_frontend_command(FrontendCommand::SetBots(64));
        assert_eq!(app.frontend.bots, 63);
        app.apply_frontend_command(FrontendCommand::SetBots(7));
        assert_eq!(app.frontend.bots, 7);
    }
}
