//! Windowed application state and Winit event-loop integration.
//!
//! The window can show a disconnected menu or a network session. Verified map,
//! HUD, audio, and world-scene state attach after the first authoritative snapshot.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use qf_content::assets::AssetManager;
use qf_render::canvas::{Canvas, Screen};
use qf_sim::combat::Team;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{
    DeviceEvent, DeviceId, ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

use crate::audio::GameSound;
use crate::cli::CliOptions;
use crate::client_renderer::ClientRenderer;
use crate::command::{ClientCommand, CommandQueue, FrontendField, FrontendPage};
use crate::config::audio::AudioSettings;
use crate::config::keybinds::{Binding, BindingAction, Keybinds};
use crate::hud::HudController;
use crate::input::MAX_ARROW_LOOK_ELAPSED;
use crate::input::{InputState, route_cursor_moved, route_focused, route_keyboard_input};
use crate::session::{ConnectionUiStatus, LaunchProgress, SessionController, SessionLaunchWorker};
use crate::ui::font::FontWorker;
use crate::ui::frontend::Frontend;
use crate::ui::frontend_assets::FrontendAssetsWorker;
use crate::ui::{Bounds, MenuKey, UiManager};

const FRONTEND_ASSETS_LOADING_NOTICE: &str = "LOADING GAME CONTENT...";

/// Top-level state for one windowed QFusion client run.
pub struct App {
    /// Native window after Winit resume; `None` before window creation.
    pub window: Option<Arc<Window>>,
    /// Surface renderer, created once with its status overlay and no scene.
    pub renderer: Option<ClientRenderer>,
    /// Active map-bound audio system.
    pub audio: Option<GameSound>,
    pub(crate) audio_settings: AudioSettings,
    pub(crate) audio_settings_path: Option<PathBuf>,
    pub(crate) audio_settings_dirty: bool,
    /// Initial or currently verified assets used by world and overlay presentation.
    pub assets: Arc<AssetManager>,
    /// Network-only session and optional local-server child owner.
    pub session: SessionController,
    /// Held keyboard/mouse/weapon input and current view angles.
    pub input: InputState,
    /// Commands emitted by event routing and waiting for frame-boundary handling.
    pub commands: CommandQueue,
    /// Effective keyboard, mouse, and wheel bindings loaded from configuration.
    pub keybinds: Keybinds,
    pub(crate) keybinds_settings_path: Option<PathBuf>,
    pub(crate) keybinds_dirty: bool,
    pub(crate) binding_capture: Option<BindingAction>,
    /// Map-bound HUD; unavailable until a verified active session exists.
    pub hud: Option<HudController>,
    /// Menu state.
    pub ui: UiManager,
    pub(crate) frontend: Frontend,
    pub(crate) frontend_visible: bool,
    font_worker: Option<FontWorker>,
    frontend_assets_worker: Option<FrontendAssetsWorker>,
    frontend_asset_dirs: Option<Vec<PathBuf>>,
    frontend_assets_reload_pending: bool,
    frontend_assets_loading: bool,
    font_refresh_pending: bool,
    ui_font_ready: bool,
    pub(crate) font_warning: Option<String>,
    pub(crate) completed_stages: usize,
    pub(crate) settings_submenu: bool,
    /// Short-lived visual effects.
    pub fx: qf_render::fx::Fx,
    /// Lazily anchored monotonic clock shared with the connection phase.
    /// Previous successful redraw instant for frame elapsed-time calculation.
    pub last_frame: Option<Instant>,
    /// Optional frame count at which a profiling run exits.
    pub trace_frames: Option<u64>,
    /// Number of redraw frames processed since construction.
    pub traced_frames: u64,
    /// Latest fatal pump/step error, kept visible until the user dismisses it.
    pub fatal_error: Option<String>,
    /// CLI values retained for map-bound initialization and settings.
    pub options: CliOptions,
    /// Remote player slots whose previous beam may need clearing after redaction/removal.
    pub remote_beam_slots: std::collections::BTreeSet<usize>,
    pub(crate) player_animator: Option<crate::player_animation_runtime::PlayerAnimator>,
    pub(crate) player_animation_unavailable: bool,
    /// CLI recording path retained until a local walking state becomes available.
    pub(crate) auto_record_path: Option<PathBuf>,
    shutdown_done: bool,
    shutdown_requested: bool,
    cleanup_worker: Option<std::thread::JoinHandle<()>>,
    launch_worker: Option<SessionLaunchWorker>,
    launch_progress: LaunchProgress,
    pub(crate) lobby_menu_open: bool,
    pub(crate) team_menu_open: bool,
    pub(crate) last_lobby_context: Option<crate::ui::LobbyMenuContext>,
    pub(crate) pending_team: Option<(crate::command::TeamChoice, Instant)>,
    pub(crate) pending_ready: Option<(bool, Instant)>,
    pub(crate) command_notice: Option<String>,
    render_paused: bool,
    render_error: Option<String>,
    next_render_retry: Option<Instant>,
}

impl App {
    pub(crate) fn protocol_elapsed_at(&self, instant: Instant) -> Duration {
        self.session.protocol_elapsed_at(instant)
    }

    /// Construct a session-owning app; verified map-bound state waits for activation.
    pub fn new(options: &CliOptions, trace_frames: Option<u64>) -> Self {
        let keybinds_settings_path = crate::config::paths::keybinds_path();
        let (keybinds, warnings) = keybinds_settings_path
            .as_deref()
            .map(Keybinds::load)
            .unwrap_or_else(|| (Keybinds::default(), Vec::new()));
        for warning in warnings {
            tracing::warn!(%warning, "keybind configuration warning");
        }
        let audio_settings_path = crate::config::paths::audio_settings_path();
        let audio_settings = if let Some(path) = &audio_settings_path {
            let (settings, warning) = AudioSettings::load(path);
            if let Some(warning) = warning {
                tracing::warn!(%warning, "audio settings ignored");
            }
            settings
        } else {
            AudioSettings::default()
        };
        let frontend_visible = options.input.is_none() && options.connect.is_none();
        let frontend = Frontend::new(options);
        let mut ui = UiManager::default();
        if frontend_visible {
            ui.menu =
                frontend.build_menu(options.fov, options.sensitivity, options.fullscreen, false);
            ui.menu.set_dim_background(false);
            ui.menu.open();
        }
        let mut input = InputState::new([0.0; 3], options.sensitivity, options.fov);
        if frontend_visible {
            input.on_ui_transition(true);
        }
        Self {
            window: None,
            renderer: None,
            audio: None,
            audio_settings,
            audio_settings_path,
            audio_settings_dirty: false,
            keybinds_settings_path,
            keybinds_dirty: false,
            assets: Arc::new(AssetManager::new()),
            session: SessionController::new(),
            input,
            commands: CommandQueue::default(),
            keybinds,
            binding_capture: None,
            hud: None,
            ui,
            frontend,
            frontend_visible,
            font_worker: None,
            frontend_assets_worker: None,
            frontend_asset_dirs: None,
            frontend_assets_reload_pending: false,
            frontend_assets_loading: false,
            font_refresh_pending: false,
            ui_font_ready: false,
            font_warning: None,
            completed_stages: 0,
            settings_submenu: false,
            fx: qf_render::fx::Fx::default(),
            last_frame: None,
            trace_frames,
            traced_frames: 0,
            fatal_error: None,
            options: options.clone(),
            remote_beam_slots: Default::default(),
            player_animator: None,
            player_animation_unavailable: false,
            auto_record_path: options.record_path.clone(),
            shutdown_done: false,
            shutdown_requested: false,
            cleanup_worker: None,
            launch_worker: None,
            launch_progress: LaunchProgress::Preparing,
            lobby_menu_open: false,
            team_menu_open: false,
            last_lobby_context: None,
            pending_team: None,
            pending_ready: None,
            command_notice: None,
            render_paused: false,
            render_error: None,
            next_render_retry: None,
        }
    }

    /// Attach the verified active generation to the existing surface and initialize map state.
    pub(crate) fn attach_active_generation(&mut self) -> Result<bool, String> {
        self.try_start_auto_recording();
        let Some(active) = self.session.active() else {
            return Ok(false);
        };
        let generation = active.spawn_count();
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(false);
        };
        if !renderer.needs_generation(generation) {
            return Ok(false);
        }

        let snapshot = active.snapshot();
        let assets = Arc::clone(active.assets());
        let visibility = active.visibility();
        renderer
            .attach_scene(
                generation,
                &assets,
                active.loaded_map(),
                &snapshot.entity_assets,
                &active.audio_init_data().static_assets,
                &snapshot.movers,
                visibility,
            )
            .map_err(|error| error.to_string())?;

        self.assets = assets;
        self.frontend_asset_dirs = None;
        self.input.sync_view_after_step(
            snapshot.sim_view_angles,
            snapshot.usercmd_view_angles,
            snapshot.view_delta_active,
            true,
        );
        self.hud = Some(HudController::new(
            &self.assets,
            active.loaded_map(),
            self.options.hud_override.as_deref(),
        ));
        self.audio = None;
        self.fx = qf_render::fx::Fx::default();
        self.remote_beam_slots.clear();
        self.player_animator = None;
        self.player_animation_unavailable = false;
        self.start_audio();
        if snapshot.local_team == Team::Spectator {
            self.open_in_game_menu();
        } else {
            self.ui.close_menu();
            self.set_mouse_grab(true);
        }
        Ok(true)
    }

    /// Return the currently visible status, including fatal runtime errors.
    pub(crate) fn connection_status(&self) -> ConnectionUiStatus {
        self.fatal_error.as_ref().map_or_else(
            || self.session.status(),
            |error| ConnectionUiStatus::Error(error.clone()),
        )
    }

    /// Build the staged connection screen shown before activation or after an error.
    pub(crate) fn status_canvas(&mut self, screen: &Screen) -> Canvas {
        use crate::ui::{progress::ProgressView, style};

        let progress = ProgressView::new(
            self.options.input.is_some(),
            &self.launch_progress,
            &self.connection_status(),
            self.completed_stages,
        );
        self.completed_stages = progress.completed;
        let scale = screen.scale.max(0.1);
        let (panel, action) = status_layout(screen);
        let Bounds {
            x: left,
            y: top,
            w: width,
            h: height,
        } = panel;
        let inset = (24.0 * scale).min(width * 0.1);
        let content_width = (width - inset * 2.0).max(1.0);
        let mut canvas = Canvas::default();
        canvas.draw_solid_rect(0.0, 0.0, screen.width, screen.height, style::BACKGROUND);
        canvas.draw_solid_rect(left, top, width, height, style::PANEL);
        canvas.draw_solid_rect(left, top, width, 3.0 * scale, style::ACCENT);
        let title_size = (24.0 * scale).min(height * 0.13).max(1.0);
        let body_size = (15.0 * scale).min(height * 0.09).max(1.0);
        style::text(
            &mut canvas,
            style::fit_label(&progress.title, content_width, title_size),
            [left + inset, top + height * 0.18],
            title_size,
            if progress.error {
                style::ERROR
            } else {
                style::TEXT
            },
            true,
            Some(content_width),
        );
        style::text(
            &mut canvas,
            style::fit_label(&progress.detail, content_width, body_size),
            [left + inset, top + height * 0.38],
            body_size,
            style::MUTED,
            false,
            Some(content_width),
        );
        let bar_y = top + height * 0.58;
        let bar_height = (8.0 * scale).min(height * 0.08);
        canvas.draw_solid_rect(
            left + inset,
            bar_y,
            content_width,
            bar_height,
            style::HIGHLIGHT,
        );
        canvas.draw_solid_rect(
            left + inset,
            bar_y,
            content_width * progress.completed as f32 / progress.total as f32,
            bar_height,
            if progress.error {
                style::ERROR
            } else {
                style::ACCENT
            },
        );
        if let Some(fraction) = progress.download_fraction {
            let y = bar_y + bar_height + 5.0 * scale;
            canvas.draw_solid_rect(
                left + inset,
                y,
                content_width,
                bar_height * 0.6,
                style::HIGHLIGHT,
            );
            canvas.draw_solid_rect(
                left + inset,
                y,
                content_width * fraction,
                bar_height * 0.6,
                style::TEXT,
            );
        }
        if let Some(label) = &progress.download_label {
            style::text(
                &mut canvas,
                style::fit_label(label, content_width, body_size),
                [left + inset, bar_y + bar_height + 22.0 * scale],
                body_size,
                style::MUTED,
                false,
                Some(content_width),
            );
        }
        let instruction = format!("STAGES {}/{}", progress.completed, progress.total);
        style::text(
            &mut canvas,
            style::fit_label(
                &instruction,
                (action.x - left - inset * 2.0).max(1.0),
                body_size,
            ),
            [left + inset, action.y + action.h * 0.5],
            body_size,
            style::MUTED,
            false,
            Some((action.x - left - inset * 2.0).max(1.0)),
        );
        canvas.draw_solid_rect(
            action.x,
            action.y,
            action.w,
            action.h,
            if action.contains(self.input.cursor) {
                style::HIGHLIGHT
            } else {
                style::BACKGROUND
            },
        );
        canvas.draw_solid_rect(action.x, action.y, 3.0 * scale, action.h, style::ACCENT);
        let action_label = if progress.error {
            "BACK (ESC)"
        } else {
            "CANCEL (ESC)"
        };
        style::text(
            &mut canvas,
            style::fit_label(action_label, (action.w - 20.0 * scale).max(1.0), body_size),
            [action.x + 10.0 * scale, action.y + action.h * 0.5],
            body_size,
            style::TEXT,
            false,
            Some((action.w - 20.0 * scale).max(1.0)),
        );
        self.draw_ui_notice(screen, &mut canvas);
        canvas
    }

    pub(crate) fn frontend_canvas(&self, screen: &Screen) -> Canvas {
        let mut canvas = Canvas::default();
        if let Some(preview) = self.ui.model_preview_bounds(screen) {
            let right = screen.width;
            let bottom = screen.height;
            for (x, y, w, h) in [
                (0.0, 0.0, screen.width, preview.y),
                (
                    0.0,
                    preview.y + preview.h,
                    screen.width,
                    bottom - preview.y - preview.h,
                ),
                (0.0, preview.y, preview.x, preview.h),
                (
                    preview.x + preview.w,
                    preview.y,
                    right - preview.x - preview.w,
                    preview.h,
                ),
            ] {
                if w > 0.0 && h > 0.0 {
                    canvas.draw_solid_rect(x, y, w, h, crate::ui::style::BACKGROUND);
                }
            }
        } else {
            canvas.draw_solid_rect(
                0.0,
                0.0,
                screen.width,
                screen.height,
                crate::ui::style::BACKGROUND,
            );
        }
        self.ui.draw(screen, &mut canvas);
        self.draw_ui_notice(screen, &mut canvas);
        canvas
    }

    fn draw_ui_notice(&self, screen: &Screen, canvas: &mut Canvas) {
        use crate::ui::style;
        let notice = self
            .frontend
            .error
            .as_deref()
            .or(self.command_notice.as_deref())
            .or(self
                .frontend_assets_loading
                .then_some(FRONTEND_ASSETS_LOADING_NOTICE))
            .or(self.font_warning.as_deref());
        let Some(notice) = notice else { return };
        style::notice(
            screen,
            canvas,
            notice,
            self.frontend.error.is_some()
                || notice.contains("FAILED")
                || notice.contains("NOT SAVED"),
        );
    }

    fn teardown_session(&mut self) {
        self.save_keybinds();
        self.binding_capture = None;
        if self.ui.is_dragging_pointer() {
            self.ui.pointer_up();
        }
        self.save_audio_settings();
        self.player_animator = None;
        self.player_animation_unavailable = false;
        if let Some(path) = self.auto_record_path.take() {
            tracing::warn!(path = %path.display(), "recording path remained pending and was not started before shutdown");
        }
        self.stop_recording();
        let launch_worker = self.launch_worker.take();
        let mut session = std::mem::take(&mut self.session);
        if launch_worker.is_some() || session.is_installed() {
            match std::thread::Builder::new()
                .name("qf-client-session-cleanup".into())
                .spawn(move || {
                    if let Some(worker) = launch_worker {
                        worker.cancel();
                    }
                    session.shutdown();
                }) {
                Ok(worker) => self.cleanup_worker = Some(worker),
                Err(error) => {
                    tracing::error!(%error, "cannot start session cleanup worker");
                    self.set_command_notice(format!("SESSION CLEANUP FAILED: {error}"));
                }
            }
        }
        self.audio = None;
        self.hud = None;
        self.fx = qf_render::fx::Fx::default();
        self.remote_beam_slots.clear();
        self.input.clear_gameplay_inputs();
        self.last_frame = None;
        self.lobby_menu_open = false;
        self.team_menu_open = false;
        self.last_lobby_context = None;
        self.pending_team = None;
        self.pending_ready = None;
        self.commands = CommandQueue::default();
        self.settings_submenu = false;
        if self
            .command_notice
            .as_deref()
            .is_some_and(|notice| !notice.contains("FAILED") && !notice.contains("NOT SAVED"))
        {
            self.command_notice = None;
        }
        self.options.password = None;
        self.options.record_path = None;
        self.frontend.password.clear();
        self.assets = Arc::new(AssetManager::new());
        self.frontend_asset_dirs = None;
        if let Some(renderer) = &mut self.renderer
            && renderer.generation().is_some()
            && let Err(error) = renderer.detach_scene(&self.assets)
        {
            tracing::error!(%error, "cannot reset session renderer");
            self.set_command_notice(format!("RENDERER RESET FAILED: {error}"));
        }
    }

    /// Cancel startup and stop the sole network-session owner on application exit.
    pub(crate) fn shutdown_session(&mut self) {
        self.shutdown_requested = true;
        if self.shutdown_done {
            return;
        }
        self.teardown_session();
        if let Some(worker) = self.cleanup_worker.take()
            && worker.join().is_err()
        {
            tracing::error!("session cleanup worker panicked");
        }
        self.shutdown_done = true;
    }

    pub(crate) fn return_to_menu(&mut self) {
        self.teardown_session();
        self.frontend_visible = true;
        self.refresh_frontend_assets();
        self.fatal_error = None;
        self.launch_progress = LaunchProgress::Preparing;
        self.completed_stages = 0;
        self.frontend.page = FrontendPage::Main;
        self.frontend.error = None;
        self.rebuild_frontend(false);
    }

    pub(crate) fn fail_session(&mut self, error: String) {
        self.teardown_session();
        self.frontend_visible = false;
        self.launch_progress = LaunchProgress::Failed(error.clone());
        self.fatal_error = Some(error);
        self.set_mouse_grab(false);
    }

    pub(crate) fn rebuild_frontend(&mut self, preserve_selection: bool) {
        let entering = !self.ui.is_active() || self.input.mouse_grabbed;
        let selected = if preserve_selection {
            self.ui.menu.selected()
        } else {
            0
        };
        let fullscreen = self
            .window
            .as_ref()
            .map_or(self.options.fullscreen, |window| {
                window.fullscreen().is_some()
            });
        if matches!(
            self.frontend.page,
            crate::command::FrontendPage::Settings | crate::command::FrontendPage::PlayerModels
        ) {
            self.frontend.refresh_player_models(&self.assets);
        }
        let mut menu = self.frontend.build_menu(
            self.input.fov,
            self.input.sensitivity,
            fullscreen,
            self.hud.is_some(),
        );
        if self.frontend.page == crate::command::FrontendPage::LocalMaps {
            let previews = menu
                .items()
                .iter()
                .map(|item| match &item.action {
                    crate::command::ClientCommand::Frontend(
                        crate::command::FrontendCommand::SelectMap(index),
                    ) => self
                        .map_preview_path(*index)
                        .map(crate::ui::menu::MenuPreview::Image),
                    _ => None,
                })
                .collect();
            menu.set_row_previews(previews);
        } else if self.frontend.page == crate::command::FrontendPage::LocalRules {
            let preview = self.frontend.selected_map.as_ref().and_then(|map| {
                let path = format!("levelshots/{}", map.name);
                self.assets.has_image(&path).then_some(path)
            });
            if let Some(preview) = preview {
                let mut previews = vec![None; menu.items().len()];
                if let Some(first) = previews.first_mut() {
                    *first = Some(crate::ui::menu::MenuPreview::Image(preview));
                }
                menu.set_row_previews(previews);
            }
        }
        self.ui.close_menu();
        self.ui.menu = menu;
        self.ui.menu.set_dim_background(!self.frontend_visible);
        self.ui.menu.open();
        self.ui.menu.set_selected(selected);
        if entering {
            self.input.on_ui_transition(true);
            self.set_mouse_grab(false);
        }
        self.update_ime_area();
    }

    fn map_preview_path(&self, index: usize) -> Option<String> {
        let map = self.frontend.catalog.as_ref()?.maps.get(index)?;
        let path = format!("levelshots/{}", map.name);
        self.assets.has_image(&path).then_some(path)
    }

    pub(crate) fn refresh_frontend_assets(&mut self) {
        if !self.frontend_visible {
            return;
        }
        let directories = self.frontend.game_dirs();
        if self.frontend_asset_dirs.as_deref() == Some(directories.as_slice()) {
            self.frontend_assets_loading = false;
            return;
        }
        if self.frontend_assets_worker.is_some() {
            return;
        }
        match FrontendAssetsWorker::start(directories) {
            Ok(worker) => {
                self.frontend_assets_worker = Some(worker);
                self.frontend_assets_loading = true;
            }
            Err(error) => {
                tracing::error!(%error, "cannot start frontend content load");
                self.frontend_assets_loading = false;
                self.set_command_notice(format!("CONTENT ASSETS FAILED: {error}"));
            }
        }
    }

    pub(crate) fn reload_frontend_assets(&mut self) {
        if !self.frontend_visible {
            return;
        }
        self.frontend_asset_dirs = None;
        if self.frontend_assets_worker.is_some() {
            self.frontend_assets_reload_pending = true;
            self.frontend_assets_loading = true;
            return;
        }
        self.refresh_frontend_assets();
    }

    fn poll_frontend_assets(&mut self) {
        let Some(worker) = self.frontend_assets_worker.as_ref() else {
            return;
        };
        let Some(result) = worker.try_take() else {
            return;
        };
        let directories = worker.directories().to_vec();
        self.frontend_assets_worker = None;

        if !self.frontend_visible {
            self.frontend_assets_reload_pending = false;
            self.frontend_assets_loading = false;
            return;
        }
        if std::mem::take(&mut self.frontend_assets_reload_pending) {
            self.refresh_frontend_assets();
            return;
        }
        let current_directories = self.frontend.game_dirs();
        if current_directories != directories {
            if self.frontend_asset_dirs.as_deref() == Some(current_directories.as_slice()) {
                self.frontend_assets_loading = false;
            } else {
                self.refresh_frontend_assets();
            }
            return;
        }

        match result {
            Ok(assets) => {
                let assets = Arc::new(assets);
                if let Some(renderer) = &mut self.renderer
                    && let Err(error) = renderer.detach_scene(&assets)
                {
                    tracing::error!(%error, "cannot refresh frontend content assets");
                    self.frontend_assets_loading = false;
                    self.set_command_notice(format!("CONTENT ASSETS FAILED: {error}"));
                    return;
                }
                self.assets = assets;
                self.frontend_asset_dirs = Some(directories);
                self.frontend_assets_loading = false;
                if matches!(
                    self.frontend.page,
                    FrontendPage::LocalMaps
                        | FrontendPage::LocalRules
                        | FrontendPage::Settings
                        | FrontendPage::PlayerModels
                ) {
                    self.rebuild_frontend(true);
                }
            }
            Err(error) => {
                tracing::error!(%error, "frontend asset loading failed");
                self.frontend_assets_loading = false;
                self.set_command_notice(format!("CONTENT ASSETS FAILED: {error}"));
            }
        }
    }

    fn update_ime_area(&self) {
        if !self.frontend.is_editing() {
            return;
        }
        let Some(window) = &self.window else { return };
        let (_, rows) = self.ui.menu.layout(&self.screen());
        if let Some(row) = rows.get(self.ui.menu.selected())
            && row.w > 0.0
            && row.h > 0.0
        {
            window.set_ime_cursor_area(
                PhysicalPosition::new((row.x + row.w * 0.5) as i32, row.y as i32),
                PhysicalSize::new(1_u32, row.h.max(1.0) as u32),
            );
        }
    }

    pub(crate) fn start_font_lookup(&mut self) {
        if self.font_worker.is_some() {
            self.font_refresh_pending = true;
            return;
        }
        match FontWorker::start(self.frontend.game_dirs()) {
            Ok(worker) => self.font_worker = Some(worker),
            Err(error) => {
                tracing::error!(%error, "UI font lookup failed");
                self.font_warning = Some(error);
                if !self.ui_font_ready
                    && let Some(window) = &self.window
                {
                    window.set_fullscreen(None);
                }
                self.refresh_window_title();
            }
        }
    }

    fn poll_font(&mut self) {
        let Some(result) = self.font_worker.as_ref().and_then(FontWorker::try_take) else {
            return;
        };
        self.font_worker = None;
        if self.font_refresh_pending {
            self.font_refresh_pending = false;
            self.start_font_lookup();
            return;
        }
        match result {
            Ok(font) => {
                if let Some(renderer) = &mut self.renderer {
                    if let Err(error) = renderer.set_ui_font(font.bytes, font.bold) {
                        tracing::error!(%error, "UI font could not be installed");
                        self.font_warning = Some(format!("UI font unavailable: {error}"));
                    } else {
                        self.ui_font_ready = true;
                        self.font_warning = font.warning;
                    }
                }
            }
            Err(error) => {
                tracing::error!(%error, "UI font unavailable");
                self.font_warning = Some(error);
            }
        }
        if !self.ui_font_ready
            && let Some(window) = &self.window
        {
            window.set_fullscreen(None);
        }
        self.refresh_window_title();
    }

    pub(crate) fn begin_launch(&mut self, options: CliOptions) {
        self.poll_cleanup();
        if self.cleanup_worker.is_some() {
            self.frontend.error = Some("Finishing the previous session; try again shortly".into());
            self.rebuild_frontend(true);
            return;
        }
        self.options = options;
        self.commands = CommandQueue::default();
        self.auto_record_path = self.options.record_path.clone();
        self.frontend_visible = false;
        self.frontend.error = None;
        self.fatal_error = None;
        self.completed_stages = 0;
        self.launch_progress = LaunchProgress::Preparing;
        self.ui.close_menu();
        self.start_session_launch();
    }

    fn poll_cleanup(&mut self) {
        if self
            .cleanup_worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
            && let Some(worker) = self.cleanup_worker.take()
            && worker.join().is_err()
        {
            tracing::error!("session cleanup worker panicked");
            self.set_command_notice("SESSION CLEANUP FAILED");
        }
    }

    pub(crate) fn request_exit(&mut self, event_loop: &ActiveEventLoop) {
        self.shutdown_session();
        event_loop.exit();
    }

    pub(crate) fn start_session_launch(&mut self) {
        if self.shutdown_requested
            || self.frontend_visible
            || self.fatal_error.is_some()
            || self.launch_worker.is_some()
            || self.session.is_installed()
        {
            return;
        }
        match SessionLaunchWorker::start(self.options.clone(), false) {
            Ok(worker) => self.launch_worker = Some(worker),
            Err(error) => {
                self.launch_progress = LaunchProgress::Failed(error.clone());
                self.fatal_error = Some(error);
            }
        }
    }

    fn poll_session_launch(&mut self) {
        let completion = if let Some(worker) = &mut self.launch_worker {
            self.launch_progress = worker.progress();
            worker.try_take_result()
        } else {
            None
        };
        let Some(result) = completion else { return };
        self.launch_worker = None;
        match result {
            Ok(mut launch) if self.shutdown_requested || self.frontend_visible => {
                launch.session.shutdown();
                self.launch_progress = LaunchProgress::Cancelled;
            }
            Ok(launch) => {
                if let Err(error) = self.session.install(launch) {
                    self.fatal_error = Some(error);
                } else {
                    self.launch_progress = LaunchProgress::Ready;
                }
            }
            Err(_) if self.shutdown_requested => self.launch_progress = LaunchProgress::Cancelled,
            Err(error) => {
                self.launch_progress = LaunchProgress::Failed(error.clone());
                self.fatal_error = Some(error);
            }
        }
    }

    pub(crate) fn observe_surface_outcome(
        &mut self,
        outcome: crate::client_renderer::SurfaceAcquireOutcome,
    ) {
        if outcome.is_acquired() {
            self.render_paused = false;
            self.render_error = None;
            self.next_render_retry = None;
        } else {
            self.render_paused = true;
            self.next_render_retry = Some(Instant::now() + Duration::from_millis(100));
            if outcome.is_unrecoverable() {
                self.render_error =
                    Some("PRESENTATION PAUSED: unrecoverable surface validation error".into());
            }
        }
        self.refresh_window_title();
    }

    pub(crate) fn set_command_notice(&mut self, notice: impl Into<String>) {
        self.command_notice = Some(notice.into());
        self.refresh_window_title();
    }

    pub(crate) fn refresh_window_title(&self) {
        let Some(window) = &self.window else { return };
        let mut title = "qfusion".to_owned();
        if let Some(notice) = self
            .command_notice
            .as_deref()
            .or(self.render_error.as_deref())
            .or(self.font_warning.as_deref())
        {
            title.push_str(" — ");
            title.push_str(&bounded_ascii(notice, 96));
        }
        window.set_title(&title);
    }

    pub(crate) fn refresh_authoritative_ui(&mut self) {
        let Some(context) = self.lobby_menu_context() else {
            return;
        };
        if self.lobby_menu_open && self.last_lobby_context.as_ref() != Some(&context) {
            let selected = self.ui.menu.selected();
            self.ui.open_in_game(&context);
            self.ui.menu.set_selected(selected);
        }
        if self.team_menu_open && self.last_lobby_context.as_ref() != Some(&context) {
            let selected = self.ui.menu.selected();
            self.ui.open_team(context.team_choice);
            self.ui.menu.set_selected(selected);
        }
        if let Some((team, _)) = self.pending_team
            && context.team_choice == team
        {
            self.pending_team = None;
            self.command_notice = None;
            if self.team_menu_open {
                self.team_menu_open = false;
                if team == crate::command::TeamChoice::Spectator {
                    let selected = self.ui.menu.selected();
                    self.ui.open_in_game(&context);
                    self.ui.menu.set_selected(selected);
                    self.lobby_menu_open = true;
                    self.input.on_ui_transition(true);
                    self.set_mouse_grab(false);
                } else {
                    self.lobby_menu_open = false;
                    self.ui.close_menu();
                    self.set_mouse_grab(true);
                }
            }
            self.refresh_window_title();
        }
        if let Some((ready, _)) = self.pending_ready
            && context.is_ready == ready
        {
            self.pending_ready = None;
            self.command_notice = None;
            self.refresh_window_title();
        }
        let now = Instant::now();
        if self.pending_team.is_some_and(|(_, submitted)| {
            now.saturating_duration_since(submitted) > Duration::from_secs(3)
        }) {
            self.pending_team = None;
            self.set_command_notice("TEAM CHANGE NOT CONFIRMED BY SERVER");
        }
        if self.pending_ready.is_some_and(|(_, submitted)| {
            now.saturating_duration_since(submitted) > Duration::from_secs(3)
        }) {
            self.pending_ready = None;
            self.set_command_notice("READY CHANGE NOT CONFIRMED BY SERVER");
        }
        self.last_lobby_context = Some(context);
    }

    /// Create the window and one status-capable renderer on resume.
    fn create_window(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("qfusion - WASD move, Space jump, C crouch, Right mouse dash, Shift zoom, arrows look, B test sound, F11 fullscreen, M team, L options, Esc menu")
            .with_fullscreen(self.options.fullscreen.then_some(Fullscreen::Borderless(None)));
        let window = match event_loop.create_window(attrs) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                self.fatal_error = Some(format!("failed to create window: {error}"));
                self.shutdown_session();
                event_loop.exit();
                return;
            }
        };
        if self.frontend_visible {
            let directories = self.frontend.game_dirs();
            self.assets = Arc::new(crate::content::load_content(&directories, None));
            self.frontend_asset_dirs = Some(directories);
        }
        let size = window.inner_size();
        match ClientRenderer::new(
            f32::from(self.input.fov),
            Arc::clone(&window),
            (size.width, size.height),
            Arc::clone(&self.assets),
        ) {
            Ok(mut renderer) => {
                if let Some(font) = crate::ui::font::quick_system_font() {
                    if let Err(error) = renderer.set_ui_font(font.bytes, font.bold) {
                        tracing::error!(%error, "temporary UI font unavailable");
                        self.font_warning = Some(format!("UI font unavailable: {error}"));
                    } else {
                        self.ui_font_ready = true;
                        self.font_warning = font.warning;
                    }
                } else {
                    self.font_warning = Some("Locating UI font...".into());
                }
                self.renderer = Some(renderer);
            }
            Err(error) => {
                self.fatal_error = Some(format!("failed to initialize renderer: {error}"));
                self.shutdown_session();
                event_loop.exit();
                return;
            }
        }
        self.window = Some(window);
        if self.frontend_visible {
            self.input.on_ui_transition(true);
            self.set_mouse_grab(false);
        }
        self.refresh_window_title();
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn handle_connection_key(&mut self, logical: &Key, state: ElementState, repeat: bool) -> bool {
        if self.frontend_visible || (self.session.active().is_some() && self.fatal_error.is_none())
        {
            return false;
        }
        if state != ElementState::Pressed || repeat {
            return true;
        }
        let is_escape = matches!(logical, Key::Named(NamedKey::Escape));
        let is_enter = matches!(logical, Key::Named(NamedKey::Enter));
        let status = self.connection_status();
        let is_error = matches!(status, ConnectionUiStatus::Error(_));
        if is_error && (is_escape || is_enter) {
            self.return_to_menu();
            return true;
        }
        if self.session.active().is_none() && is_escape {
            self.return_to_menu();
            return true;
        }
        true
    }

    fn finish_frontend_edit(&mut self, cancel: bool) {
        let field = self.frontend.end_edit(cancel);
        if let Some(window) = &self.window {
            window.set_ime_allowed(false);
        }
        if !cancel && field == Some(FrontendField::ContentDirectory) {
            self.frontend.start_catalog();
            self.start_font_lookup();
        }
        self.rebuild_frontend(true);
    }

    fn handle_frontend_edit(
        &mut self,
        logical: &Key,
        text: Option<&str>,
        state: ElementState,
    ) -> bool {
        if !self.frontend.is_editing() {
            return false;
        }
        if matches!(logical, Key::Named(NamedKey::F11 | NamedKey::F9))
            || (matches!(logical, Key::Named(NamedKey::Enter)) && self.input.alt_held())
            || (matches!(logical, Key::Named(NamedKey::Escape)) && self.input.shift_held())
        {
            return false;
        }
        if state != ElementState::Pressed {
            return true;
        }
        let control_held = self.input.pressed_keys.contains(&KeyCode::ControlLeft)
            || self.input.pressed_keys.contains(&KeyCode::ControlRight);
        if control_held && !self.input.alt_held() && matches!(logical, Key::Character(_)) {
            self.frontend.error = Some("Clipboard shortcuts are not available".into());
            self.rebuild_frontend(true);
            return true;
        }
        match logical {
            Key::Named(NamedKey::Escape) => self.finish_frontend_edit(true),
            Key::Named(NamedKey::Enter) => self.finish_frontend_edit(false),
            Key::Named(NamedKey::Tab) => {
                let key = if self.input.shift_held() {
                    MenuKey::Up
                } else {
                    MenuKey::Down
                };
                self.finish_frontend_edit(false);
                let _ = self.ui.key(key);
            }
            Key::Named(NamedKey::Backspace) => self.frontend.backspace(),
            Key::Named(NamedKey::Delete) => self.frontend.delete(),
            Key::Named(NamedKey::ArrowLeft) => self.frontend.move_cursor(-1),
            Key::Named(NamedKey::ArrowRight) => self.frontend.move_cursor(1),
            Key::Named(NamedKey::Home) => self.frontend.cursor_to_edge(false),
            Key::Named(NamedKey::End) => self.frontend.cursor_to_edge(true),
            Key::Character(_) => {
                if let Some(text) = text {
                    self.frontend.insert_text(text);
                }
            }
            _ => {}
        }
        if self.frontend.is_editing() {
            self.rebuild_frontend(true);
        }
        true
    }

    fn assign_captured_binding(&mut self, binding: Binding) {
        let Some(action) = self.binding_capture else {
            return;
        };
        match self.keybinds.bind(action, binding) {
            Ok(_) => {
                self.binding_capture = None;
                self.input.clear_gameplay_inputs();
                self.keybinds_dirty = true;
                self.save_keybinds();
                let selected = self.ui.menu.selected();
                self.ui.refresh_keybindings(selected, &self.keybinds);
                self.ui.menu.set_dim_background(!self.frontend_visible);
                if !self.keybinds_dirty {
                    self.command_notice = None;
                    self.refresh_window_title();
                }
            }
            Err(error) => self.set_command_notice(format!("CANNOT BIND: {error}")),
        }
    }

    fn cancel_binding_capture(&mut self) {
        self.binding_capture = None;
        if self.command_notice.as_deref().is_some_and(|notice| {
            notice.starts_with("PRESS A KEY")
                || notice.starts_with("CANNOT BIND:")
                || notice == "UNSUPPORTED KEY"
        }) {
            self.command_notice = None;
            self.refresh_window_title();
        }
    }

    /// Dispatch Winit input while preserving menu priority.
    fn handle_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _id: WindowId,
        event: WindowEvent,
    ) {
        if self.binding_capture.is_some() {
            match &event {
                WindowEvent::KeyboardInput { event, .. } => {
                    if event.state == ElementState::Pressed && !event.repeat {
                        if matches!(&event.logical_key, Key::Named(NamedKey::Escape)) {
                            self.cancel_binding_capture();
                        } else if let PhysicalKey::Code(code) = event.physical_key {
                            self.assign_captured_binding(Binding::Keyboard(code));
                        } else {
                            self.set_command_notice("UNSUPPORTED KEY");
                        }
                    }
                    return;
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    if *state == ElementState::Pressed {
                        self.assign_captured_binding(Binding::Mouse(*button));
                    }
                    return;
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let vertical = match *delta {
                        MouseScrollDelta::LineDelta(_, y) => y,
                        MouseScrollDelta::PixelDelta(position) => position.y as f32,
                    };
                    let binding = if vertical > 0.0 {
                        Some(Binding::WheelUp)
                    } else if vertical < 0.0 {
                        Some(Binding::WheelDown)
                    } else {
                        None
                    };
                    if let Some(binding) = binding {
                        self.assign_captured_binding(binding);
                    }
                    return;
                }
                _ => {}
            }
        }
        if matches!(
            &event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::RedrawRequested
        ) && let Ok((jump, special)) = self.session.take_pending_action_edges()
        {
            self.input.commit_action_edges(jump, special);
        }
        match event {
            WindowEvent::CloseRequested => self.request_exit(event_loop),
            WindowEvent::KeyboardInput { event, .. } => {
                if self.handle_connection_key(&event.logical_key, event.state, event.repeat) {
                    return;
                }
                let code = match event.physical_key {
                    PhysicalKey::Code(code) => Some(code),
                    _ => None,
                };
                if let Some(code) = code {
                    if self.ui.input_context() == crate::command::InputContext::Game {
                        self.input.update_physical_key_with_keybinds(
                            code,
                            event.state,
                            &self.keybinds,
                        );
                    } else if matches!(
                        code,
                        KeyCode::ShiftLeft
                            | KeyCode::ShiftRight
                            | KeyCode::AltLeft
                            | KeyCode::AltRight
                            | KeyCode::ControlLeft
                            | KeyCode::ControlRight
                    ) {
                        if event.state == ElementState::Pressed {
                            self.input.pressed_keys.insert(code);
                        } else {
                            self.input.pressed_keys.remove(&code);
                        }
                    } else if event.state == ElementState::Released {
                        self.input.pressed_keys.remove(&code);
                    }
                }
                if self.handle_frontend_edit(&event.logical_key, event.text.as_deref(), event.state)
                {
                    return;
                }
                if event.state == ElementState::Pressed
                    && self.ui.menu.is_open()
                    && (!event.repeat
                        || matches!(
                            &event.logical_key,
                            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight)
                        ))
                {
                    if let Some(key) = crate::input::menu_key_for(
                        &event.logical_key,
                        self.input.shift_held(),
                        self.input.alt_held(),
                    ) {
                        let menu_key = match key {
                            crate::input::MenuNavKey::Up => MenuKey::Up,
                            crate::input::MenuNavKey::Down => MenuKey::Down,
                            crate::input::MenuNavKey::Left => MenuKey::Left,
                            crate::input::MenuNavKey::Right => MenuKey::Right,
                            crate::input::MenuNavKey::Activate => MenuKey::Activate,
                            crate::input::MenuNavKey::Back => MenuKey::Back,
                        };
                        if let Some(action) = self.ui.key(menu_key) {
                            self.commands.push(action);
                            self.process_commands(event_loop);
                        }
                        return;
                    }
                    if !matches!(&event.logical_key, Key::Named(_)) {
                        return;
                    }
                }
                route_keyboard_input(
                    &mut self.input,
                    &self.keybinds,
                    self.ui.input_context(),
                    code,
                    &event.logical_key,
                    event.state,
                    event.repeat,
                    &mut self.commands,
                );
                if !self.commands.is_empty() {
                    self.process_commands(event_loop);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                route_cursor_moved(&mut self.input, position.x, position.y);
                let screen = self.screen();
                if !self.frontend.is_editing() {
                    self.ui.pointer_hover(&screen, self.input.cursor);
                }
                if let Some(action) = self.ui.pointer_drag(&screen, self.input.cursor) {
                    self.commands.push(action);
                    self.process_commands(event_loop);
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } if !self.frontend_visible
                && (self.session.active().is_none() || self.fatal_error.is_some()) =>
            {
                let (_, action) = status_layout(&self.screen());
                if action.contains(self.input.cursor) {
                    self.return_to_menu();
                }
            }
            WindowEvent::MouseInput { .. }
                if !self.frontend_visible
                    && (self.session.active().is_none() || self.fatal_error.is_some()) => {}
            WindowEvent::MouseInput { state, button, .. }
                if self.input.mouse_grabbed
                    && !self.ui.is_active()
                    && self
                        .current_snapshot()
                        .is_some_and(|snapshot| snapshot.is_spectating)
                    && state == ElementState::Pressed =>
            {
                match button {
                    MouseButton::Left => {
                        self.commands.push(ClientCommand::SpectateCycleTarget);
                        self.process_commands(event_loop);
                    }
                    MouseButton::Right => {
                        self.commands.push(ClientCommand::SpectateToggleMode);
                        self.process_commands(event_loop);
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } if self.ui.menu.is_open() => {
                if state == ElementState::Pressed {
                    if self.frontend.is_editing() {
                        self.finish_frontend_edit(false);
                    }
                    let screen = self.screen();
                    if let Some(action) = self.ui.pointer_click(&screen, self.input.cursor) {
                        self.commands.push(action);
                    }
                } else {
                    self.ui.pointer_up();
                    self.save_audio_settings();
                }
                self.process_commands(event_loop);
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } if !self.input.mouse_grabbed => self.set_mouse_grab(true),
            WindowEvent::MouseInput { state, button, .. } => {
                crate::input::route_mouse_input_with_bindings(
                    &mut self.input,
                    button,
                    state,
                    self.ui.is_active(),
                    &self.keybinds,
                    &mut self.commands,
                );
                if !self.commands.is_empty() {
                    self.process_commands(event_loop);
                }
            }
            WindowEvent::Ime(Ime::Commit(text)) if self.frontend.is_editing() => {
                self.frontend.set_preedit("");
                self.frontend.insert_text(&text);
                self.rebuild_frontend(true);
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) if self.frontend.is_editing() => {
                self.frontend.set_preedit(&text);
                self.rebuild_frontend(true);
            }
            WindowEvent::Ime(Ime::Disabled) if self.frontend.is_editing() => {
                self.frontend.set_preedit("");
                self.rebuild_frontend(true);
            }
            WindowEvent::MouseWheel { .. }
                if !self.frontend_visible
                    && (self.session.active().is_none() || self.fatal_error.is_some()) => {}
            WindowEvent::MouseWheel { .. } if self.frontend.is_editing() => {}
            WindowEvent::MouseWheel { delta, .. } if self.ui.menu.is_open() => {
                let vertical = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(position) => position.y as f32,
                };
                if vertical != 0.0 {
                    let steps = if vertical > 0.0 { -1 } else { 1 };
                    let screen = self.screen();
                    self.ui.scroll_by(&screen, steps);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                crate::input::route_mouse_wheel_with_bindings(
                    &mut self.input,
                    delta,
                    self.ui.is_active(),
                    &self.keybinds,
                    &mut self.commands,
                );
                if !self.commands.is_empty() {
                    self.process_commands(event_loop);
                }
            }
            WindowEvent::Focused(focused) => {
                if !focused && self.ui.is_dragging_pointer() {
                    self.ui.pointer_up();
                    self.save_audio_settings();
                }
                route_focused(&mut self.input, focused, self.ui.is_active());
                self.set_mouse_grab(focused && !self.ui.is_active());
            }
            WindowEvent::Resized(size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(size.width, size.height);
                }
                self.update_ime_area();
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let (Some(renderer), Some(window)) = (&mut self.renderer, &self.window) {
                    let size = window.inner_size();
                    renderer.resize(size.width, size.height);
                }
                self.update_ime_area();
            }
            WindowEvent::RedrawRequested => {
                if self.last_frame.is_some_and(|last| {
                    Instant::now().saturating_duration_since(last) > MAX_ARROW_LOOK_ELAPSED
                }) {
                    self.input.clear_gameplay_inputs();
                }
                let retry = self
                    .next_render_retry
                    .is_some_and(|deadline| Instant::now() >= deadline);
                if retry {
                    self.render_paused = false;
                }
                if !self.render_paused
                    && self
                        .renderer
                        .as_ref()
                        .is_some_and(ClientRenderer::is_drawable)
                {
                    self.redraw(event_loop);
                }
            }
            _ => {}
        }
    }
}

fn bounded_ascii(text: &str, max_chars: usize) -> String {
    let mut output = String::new();
    for (index, ch) in text.chars().enumerate() {
        if index >= max_chars {
            output.push_str("...");
            break;
        }
        output.push(if ch.is_ascii() && !ch.is_ascii_control() {
            ch
        } else {
            '?'
        });
    }
    output
}

fn status_layout(screen: &Screen) -> (Bounds, Bounds) {
    let scale = screen.scale.max(0.1);
    let margin = (16.0 * scale).min(screen.width.min(screen.height) * 0.1);
    let width = (680.0 * scale).min((screen.width - margin * 2.0).max(1.0));
    let height = (220.0 * scale).min((screen.height - margin * 2.0).max(1.0));
    let panel = Bounds {
        x: (screen.width - width) * 0.5,
        y: (screen.height - height) * 0.5,
        w: width,
        h: height,
    };
    let inset = (24.0 * scale).min(width * 0.1);
    let action_width = (210.0 * scale).min((width - inset * 2.0) * 0.48);
    let action_height = (36.0 * scale).min(height * 0.2);
    let action = Bounds {
        x: panel.x + width - inset - action_width,
        y: panel.y + height - (inset * 0.5).min(height * 0.1) - action_height,
        w: action_width,
        h: action_height,
    };
    (panel, action)
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.create_window(event_loop);
        if self.window.is_some() && self.font_worker.is_none() {
            self.start_font_lookup();
        }
        self.start_session_launch();
    }

    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event {
            self.input.on_mouse_motion(delta);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        self.handle_window_event(event_loop, id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.poll_cleanup();
        self.poll_font();
        self.poll_frontend_assets();
        if self.frontend.poll_catalog()
            && self.frontend_visible
            && self.frontend.page == FrontendPage::LocalMaps
        {
            self.rebuild_frontend(true);
        }
        self.poll_session_launch();
        self.refresh_authoritative_ui();
        if self.shutdown_requested && self.launch_worker.is_none() {
            event_loop.exit();
            return;
        }
        let drawable = self
            .renderer
            .as_ref()
            .is_some_and(ClientRenderer::is_drawable);
        let retry = self
            .next_render_retry
            .is_some_and(|deadline| Instant::now() >= deadline);
        if retry {
            self.render_paused = false;
            self.next_render_retry = Some(Instant::now() + Duration::from_millis(100));
        }
        if drawable
            && (!self.render_paused || retry)
            && let Some(window) = &self.window
        {
            window.request_redraw();
        }
        let interval = if drawable && !self.render_paused {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(100)
        };
        event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + interval));
    }
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.shutdown_session();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.shutdown_session();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_clock_is_zero_until_the_session_origin_is_installed() {
        let session = SessionController::new();
        let now = Instant::now();
        assert_eq!(session.protocol_time_at(now), qf_protocol::MonoTime::ZERO);
        assert_eq!(session.protocol_elapsed_at(now), Duration::ZERO);
    }

    #[test]
    fn frontend_asset_refresh_reuses_the_current_content_roots() {
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(Vec::new()).unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        app.frontend_asset_dirs = Some(app.frontend.game_dirs());

        app.refresh_frontend_assets();

        assert!(app.frontend_assets_worker.is_none());
        assert!(!app.frontend_assets_loading);
    }

    #[test]
    fn frontend_background_leaves_the_player_model_preview_visible() {
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(Vec::new()).unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        let mut menu = crate::ui::Menu::new(
            "PLAYER MODEL",
            vec![
                crate::ui::MenuItem {
                    label: "VICIIOUS".into(),
                    action: ClientCommand::ResumeGame,
                },
                crate::ui::MenuItem {
                    label: "BACK".into(),
                    action: ClientCommand::BackToPause,
                },
            ],
        );
        menu.set_dim_background(false);
        menu.set_row_previews(vec![
            Some(crate::ui::menu::MenuPreview::Model {
                model: "models/players/viciious/tris.iqm".into(),
                skin: None,
                animation_config: "models/players/viciious/animation.cfg".into(),
            }),
            None,
        ]);
        menu.open();
        app.ui.menu = menu;

        let screen = qf_render::canvas::Screen {
            width: 640.0,
            height: 480.0,
            scale: 1.0,
        };
        let canvas = app.frontend_canvas(&screen);
        let preview = app.ui.model_preview_bounds(&screen).unwrap();
        let point = [preview.x + preview.w * 0.5, preview.y + preview.h * 0.5];
        let covered = canvas.commands.iter().any(|command| {
            let qf_render::canvas::HudDrawCmd::Pic(pic) = command else {
                return false;
            };
            pic.color[3] >= 1.0
                && point[0] >= pic.x
                && point[0] < pic.x + pic.w
                && point[1] >= pic.y
                && point[1] < pic.y + pic.h
        });
        assert!(!covered);
        assert_eq!(canvas.models_3d.len(), 1);
    }

    #[test]
    fn error_dismissal_returns_to_reusable_menu_and_clears_passwords() {
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(Vec::new()).unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        assert!(app.frontend_visible);
        assert_eq!(app.ui.menu.title(), "QFUSION");
        app.frontend.password = "secret".into();
        app.options.password = Some("secret".into());
        app.commands.push(ClientCommand::ToggleReady);
        app.fail_session("connection failed".into());
        assert_eq!(
            app.connection_status(),
            ConnectionUiStatus::Error("connection failed".into())
        );
        assert!(!app.shutdown_requested);
        assert!(app.handle_connection_key(
            &Key::Named(NamedKey::Enter),
            ElementState::Pressed,
            false,
        ));
        assert!(app.frontend_visible);
        assert_eq!(app.ui.menu.title(), "QFUSION");
        assert!(app.frontend.password.is_empty());
        assert!(app.options.password.is_none());
        assert!(app.commands.is_empty());
        assert!(!app.shutdown_requested);
        assert!(!app.session.is_installed());
        app.frontend_visible = false;
        assert!(app.handle_connection_key(
            &Key::Named(NamedKey::Escape),
            ElementState::Pressed,
            false,
        ));
        assert!(app.frontend_visible);
    }

    #[test]
    fn status_action_stays_within_panel_at_small_and_high_dpi_sizes() {
        for screen in [
            Screen {
                width: 320.0,
                height: 180.0,
                scale: 1.0,
            },
            Screen {
                width: 1280.0,
                height: 720.0,
                scale: 2.0,
            },
        ] {
            let (panel, action) = status_layout(&screen);
            assert!(panel.contains([action.x, action.y]));
            assert!(panel.contains([action.x + action.w - 0.1, action.y + action.h - 0.1]));
        }
    }

    #[test]
    fn connection_screen_contains_stages_and_a_cancel_action() {
        let crate::cli::CliAction::Run(options) =
            crate::cli::parse_args_from(["--connect".to_owned(), "127.0.0.1:27960".to_owned()])
                .unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        app.completed_stages = 2;
        let canvas = app.status_canvas(&Screen {
            width: 800.0,
            height: 600.0,
            scale: 1.0,
        });
        let texts = canvas.commands.iter().filter_map(|command| {
            if let qf_render::canvas::HudDrawCmd::Text(text) = command {
                Some(text.text.as_str())
            } else {
                None
            }
        });
        let texts = texts.collect::<Vec<_>>();
        assert!(texts.iter().any(|text| text.starts_with("STAGES 2/4")));
        assert!(texts.contains(&"CANCEL (ESC)"));
        assert!(canvas.commands.iter().any(|command| {
            matches!(
                command,
                qf_render::canvas::HudDrawCmd::Pic(quad)
                    if quad.color == crate::ui::style::ACCENT && quad.w > 10.0 && quad.w < 680.0
            )
        }));
    }

    #[test]
    fn frontend_displays_font_fallback_warning_with_styled_text() {
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(Vec::new()).unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        app.font_warning = Some("SYSTEM FONT FALLBACK".into());
        let canvas = app.frontend_canvas(&Screen {
            width: 800.0,
            height: 600.0,
            scale: 1.0,
        });
        assert!(canvas.commands.iter().any(|command| {
            matches!(
                command,
                qf_render::canvas::HudDrawCmd::Text(text)
                    if text.text == "SYSTEM FONT FALLBACK"
                        && text.font.family == qf_render::canvas::font::UI_FONT_FAMILY
            )
        }));
        assert!(canvas.rects.is_empty());
    }

    #[test]
    fn refreshing_an_open_menu_preserves_held_modifiers() {
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(Vec::new()).unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        app.input.pressed_keys.insert(KeyCode::ShiftLeft);
        app.rebuild_frontend(true);
        assert!(app.input.shift_held());
    }

    #[test]
    fn editing_a_field_with_keyboard_commits_and_advances_focus() {
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(Vec::new()).unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        app.frontend.page = FrontendPage::Online;
        app.rebuild_frontend(false);
        app.ui.menu.set_selected(2);
        app.frontend.begin_edit(FrontendField::Name);
        app.input.pressed_keys.insert(KeyCode::ControlLeft);
        assert!(app.handle_frontend_edit(
            &Key::Character("v".into()),
            Some("v"),
            ElementState::Pressed,
        ));
        assert_eq!(app.frontend.name, "Player");
        assert!(app.frontend.error.is_some());
        app.input.pressed_keys.insert(KeyCode::AltRight);
        assert!(app.handle_frontend_edit(
            &Key::Character("@".into()),
            Some("@"),
            ElementState::Pressed,
        ));
        assert_eq!(app.frontend.name, "Player@");
        app.frontend.backspace();
        app.input.pressed_keys.remove(&KeyCode::AltRight);
        app.input.pressed_keys.remove(&KeyCode::ControlLeft);
        assert!(app.handle_frontend_edit(
            &Key::Character("é".into()),
            Some("é"),
            ElementState::Pressed,
        ));
        assert!(app.handle_frontend_edit(&Key::Named(NamedKey::Tab), None, ElementState::Pressed,));
        assert_eq!(app.frontend.name, "Playeré");
        assert!(!app.frontend.is_editing());
        assert_eq!(app.ui.menu.selected(), 3);
    }

    #[test]
    fn a_new_launch_waits_for_previous_session_cleanup() {
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(Vec::new()).unwrap()
        else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        let (sender, receiver) = std::sync::mpsc::channel();
        app.cleanup_worker = Some(std::thread::spawn(move || {
            receiver.recv().unwrap();
        }));
        let mut launch = options;
        launch.connect = Some("127.0.0.1:27960".into());
        app.begin_launch(launch);
        assert!(app.frontend_visible);
        assert!(app.launch_worker.is_none());
        assert!(
            app.frontend
                .error
                .as_deref()
                .is_some_and(|error| error.contains("previous session"))
        );
        sender.send(()).unwrap();
        app.cleanup_worker.take().unwrap().join().unwrap();
    }

    #[test]
    fn real_menu_local_remote_and_cancel_lifecycle() {
        if std::env::var("QF_UI_SESSION_E2E").as_deref() != Ok("1") {
            eprintln!("SKIPPED: set QF_UI_SESSION_E2E=1 for the real UI session lifecycle");
            return;
        }
        use crate::command::FrontendCommand;
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};
        use std::sync::mpsc;

        struct ServerGuard {
            child: Child,
            reader: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for ServerGuard {
            fn drop(&mut self) {
                let _ = self.child.kill();
                let _ = self.child.wait();
                if let Some(reader) = self.reader.take() {
                    let _ = reader.join();
                }
            }
        }
        fn wait_for_active(app: &mut App) {
            let deadline = Instant::now() + Duration::from_secs(300);
            let mut last_status = String::new();
            while Instant::now() < deadline {
                app.poll_session_launch();
                if let Some(error) = &app.fatal_error {
                    panic!("session launch failed: {error}");
                }
                let status = app.session.status();
                let detail = format!("{:?} / {status:?}", app.launch_progress);
                if detail != last_status {
                    eprintln!("UI session: {detail}");
                    last_status = detail;
                }
                if let ConnectionUiStatus::Error(error) = status {
                    panic!("session failed: {error}");
                }
                if app.session.active().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("session did not become active: {last_status}");
        }
        fn wait_for_cleanup(app: &mut App) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while app.cleanup_worker.is_some() && Instant::now() < deadline {
                app.poll_cleanup();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                app.cleanup_worker.is_none(),
                "session cleanup did not finish"
            );
            assert!(!app.session.is_installed());
        }

        let base = std::env::var_os("WARSOW_BASEWSW")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Warsow 2.1\basewsw"));
        let map = std::env::var_os("QF_TEST_MAP")
            .map(PathBuf::from)
            .unwrap_or_else(|| base.join("map_wbomb1.pk3"));
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .expect("CARGO_TARGET_DIR is required for UI session E2E");
        let server = std::env::var_os("QF_SERVER_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                target
                    .join("debug")
                    .join(format!("qf-server{}", std::env::consts::EXE_SUFFIX))
            });
        assert!(map.is_file(), "map fixture is missing: {}", map.display());
        assert!(
            server.is_file(),
            "server binary is missing: {}",
            server.display()
        );

        let defaults = crate::content::default_game_dirs();
        let mut extra_dirs = Vec::new();
        for dir in [Some(base.as_path()), map.parent()].into_iter().flatten() {
            if !defaults.iter().any(|default| default == dir)
                && !extra_dirs.iter().any(|existing| existing == dir)
            {
                extra_dirs.push(dir.to_path_buf());
            }
        }
        let mut args = vec!["--server-bin".to_owned(), server.display().to_string()];
        for dir in &extra_dirs {
            args.extend(["--game-dir".to_owned(), dir.display().to_string()]);
        }
        let crate::cli::CliAction::Run(options) = crate::cli::parse_args_from(args).unwrap() else {
            panic!("expected run");
        };
        let mut app = App::new(&options, None);
        app.apply_frontend_command(FrontendCommand::Open(FrontendPage::LocalMode));
        app.apply_frontend_command(FrontendCommand::ChooseFreeplay);
        let deadline = Instant::now() + Duration::from_secs(60);
        while app.frontend.catalog_pending() && Instant::now() < deadline {
            app.frontend.poll_catalog();
            std::thread::sleep(Duration::from_millis(10));
        }
        let requested_entry = std::env::var("QF_TEST_MAP_ENTRY").ok();
        let map_path = map.canonicalize().unwrap();
        let index = app
            .frontend
            .catalog
            .as_ref()
            .expect("map catalog did not finish")
            .maps
            .iter()
            .position(|choice| {
                choice.input.canonicalize().ok().as_ref() == Some(&map_path)
                    && requested_entry
                        .as_ref()
                        .is_none_or(|entry| choice.entry.as_ref() == Some(entry))
            })
            .expect("fixture was not listed in the map catalog");
        app.apply_frontend_command(FrontendCommand::SelectMap(index));
        let selected = app.frontend.selected_map.clone().unwrap();
        app.apply_frontend_command(FrontendCommand::StartLocal);
        wait_for_active(&mut app);
        app.open_in_game_menu();
        assert_eq!(app.ui.menu.title(), "FREEPLAY");
        app.apply_frontend_command(FrontendCommand::Open(FrontendPage::Settings));
        assert_eq!(app.ui.menu.title(), "SETTINGS");
        app.return_to_menu();
        wait_for_cleanup(&mut app);
        assert_eq!(app.ui.menu.title(), "QFUSION");

        let mut command = Command::new(&server);
        command
            .arg(&selected.input)
            .args([
                "--bind",
                "127.0.0.1:0",
                "--gametype",
                "freeplay",
                "--no-pure",
                "--no-http-content",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for dir in &extra_dirs {
            command.arg("--game-dir").arg(dir);
        }
        if let Some(entry) = &selected.entry {
            command.arg("--entry").arg(entry);
        }
        let mut child = command.spawn().expect("start dedicated server");
        let stdout = child.stdout.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.starts_with("READY ") {
                    let _ = sender.send(line);
                }
            }
        });
        let server_guard = ServerGuard {
            child,
            reader: Some(reader),
        };
        let ready = receiver
            .recv_timeout(Duration::from_secs(300))
            .expect("server READY");
        let address = ready.split_whitespace().nth(1).expect("READY address");
        app.frontend.address = address.into();
        app.apply_frontend_command(FrontendCommand::Open(FrontendPage::Online));
        app.apply_frontend_command(FrontendCommand::Connect);
        wait_for_active(&mut app);
        app.return_to_menu();
        wait_for_cleanup(&mut app);
        app.frontend.address = "127.0.0.1:1".into();
        app.apply_frontend_command(FrontendCommand::Connect);
        app.return_to_menu();
        wait_for_cleanup(&mut app);
        assert!(app.frontend_visible);
        drop(server_guard);
    }
}
