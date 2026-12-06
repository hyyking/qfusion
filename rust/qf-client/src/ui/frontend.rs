use std::path::{Path, PathBuf};

use crate::cli::CliOptions;
use crate::command::{ClientCommand, FrontendCommand, FrontendField, FrontendPage};
use crate::session::GametypeKind;
use qf_content::assets::{AssetManager, paths::models as player_model_paths};

use super::catalog::{CatalogWorker, MapCatalog, MapChoice};
use super::menu::{Menu, MenuItem, MenuPreview};

struct TextEdit {
    field: FrontendField,
    cursor: usize,
    original: String,
}

#[derive(Clone, Debug)]
pub(crate) struct PlayerModelChoice {
    pub name: String,
    pub model: String,
    pub skin: Option<String>,
    pub animation_config: String,
}

impl PlayerModelChoice {
    fn preview(&self) -> MenuPreview {
        MenuPreview::Model {
            model: self.model.clone(),
            skin: self.skin.clone(),
            animation_config: self.animation_config.clone(),
        }
    }
}

pub(crate) struct Frontend {
    pub page: FrontendPage,
    pub address: String,
    pub name: String,
    pub password: String,
    pub content_directory: String,
    pub gametype: GametypeKind,
    pub bots: u8,
    pub no_downloads: bool,
    pub selected_map: Option<MapChoice>,
    pub catalog: Option<MapCatalog>,
    pub player_models: Vec<PlayerModelChoice>,
    pub selected_player_model: Option<PlayerModelChoice>,
    pub error: Option<String>,
    pub quit_from_game: bool,
    pub settings_from_game: bool,
    game_dirs: Vec<PathBuf>,
    catalog_worker: Option<CatalogWorker>,
    rescan_requested: bool,
    editing: Option<TextEdit>,
    preedit: String,
}

impl Frontend {
    pub fn new(options: &CliOptions) -> Self {
        Self {
            page: FrontendPage::Main,
            address: options
                .connect
                .clone()
                .unwrap_or_else(|| "127.0.0.1:27960".into()),
            name: options.name.clone(),
            password: String::new(),
            content_directory: String::new(),
            gametype: match &options.gametype {
                GametypeKind::Freeplay => GametypeKind::Freeplay,
                _ => GametypeKind::Bomb,
            },
            bots: options.bots,
            no_downloads: options.no_downloads,
            selected_map: None,
            catalog: None,
            player_models: Vec::new(),
            selected_player_model: None,
            error: None,
            quit_from_game: false,
            settings_from_game: false,
            game_dirs: options.game_dirs.clone(),
            catalog_worker: None,
            rescan_requested: false,
            editing: None,
            preedit: String::new(),
        }
    }

    pub fn game_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = self.game_dirs.clone();
        let extra = self.content_directory.trim();
        if !extra.is_empty() {
            dirs.push(PathBuf::from(extra));
        }
        dirs
    }

    pub fn refresh_player_models(&mut self, assets: &AssetManager) {
        let previous = self
            .selected_player_model
            .as_ref()
            .map(|choice| choice.model.clone());
        let mut choices = Vec::new();
        for model_path in assets
            .list("models/players/")
            .into_iter()
            .filter(|path| path.ends_with("/tris.iqm"))
        {
            let directory = Path::new(&model_path)
                .parent()
                .map(|path| path.to_string_lossy().into_owned());
            let Some(directory) = directory else {
                continue;
            };
            let animation_config = format!("{directory}/animation.cfg");
            let default_skin = format!("{directory}/default.skin");
            let skin = assets.exists(&default_skin).then_some(default_skin);
            let name = Path::new(&directory)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&directory)
                .to_uppercase();
            choices.push(PlayerModelChoice {
                name,
                model: model_path,
                skin,
                animation_config,
            });
        }
        choices.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.model.cmp(&right.model))
        });
        let selected = previous
            .as_deref()
            .and_then(|path| choices.iter().find(|choice| choice.model == path))
            .cloned()
            .or_else(|| {
                choices
                    .iter()
                    .find(|choice| {
                        choice
                            .model
                            .eq_ignore_ascii_case(player_model_paths::DEFAULT_PLAYER_MODEL)
                    })
                    .cloned()
            })
            .or_else(|| choices.first().cloned());
        self.player_models = choices;
        self.selected_player_model = selected;
    }

    pub fn local_options(&self, base: &CliOptions) -> Result<CliOptions, String> {
        let map = self
            .selected_map
            .as_ref()
            .ok_or("Choose a map before starting")?;
        let mut options = base.clone();
        options.input = Some(map.input.clone());
        options.entry = map.entry.clone();
        options.connect = None;
        options.name = crate::cli::parse_name(&self.name)?;
        options.password = None;
        options.game_dirs = self.game_dirs();
        options.gametype = self.gametype.clone();
        options.freeplay = options.gametype == GametypeKind::Freeplay;
        options.bots = self.bots;
        options.enemy = options.bots > 0;
        options.screenshot = None;
        Ok(options)
    }

    pub fn remote_options(&self, base: &CliOptions) -> Result<CliOptions, String> {
        let mut options = base.clone();
        options.input = None;
        options.entry = None;
        options.connect = Some(crate::cli::parse_connect(self.address.trim())?);
        options.name = crate::cli::parse_name(&self.name)?;
        options.password = (!self.password.is_empty()).then(|| self.password.clone());
        options.bots = 0;
        options.enemy = false;
        options.no_downloads = self.no_downloads;
        options.game_dirs = self.game_dirs();
        options.screenshot = None;
        Ok(options)
    }

    pub fn start_catalog(&mut self) {
        self.catalog = None;
        self.selected_map = None;
        self.error = None;
        if self.catalog_worker.is_some() {
            self.rescan_requested = true;
            return;
        }
        match CatalogWorker::start(crate::content::default_game_dirs(), self.game_dirs()) {
            Ok(worker) => self.catalog_worker = Some(worker),
            Err(error) => {
                self.catalog_worker = None;
                self.error = Some(error);
            }
        }
    }

    pub fn poll_catalog(&mut self) -> bool {
        let Some(result) = self
            .catalog_worker
            .as_ref()
            .and_then(CatalogWorker::try_take)
        else {
            return false;
        };
        self.catalog_worker = None;
        if self.rescan_requested {
            self.rescan_requested = false;
            self.start_catalog();
            return true;
        }
        match result {
            Ok(catalog) => {
                for error in &catalog.errors {
                    tracing::warn!(%error, "map catalog");
                }
                if let Some(error) = catalog.errors.first() {
                    self.error = Some(error.clone());
                }
                self.catalog = Some(catalog);
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    pub fn catalog_pending(&self) -> bool {
        self.catalog_worker.is_some()
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    fn field(&self, field: FrontendField) -> &String {
        match field {
            FrontendField::Address => &self.address,
            FrontendField::Name => &self.name,
            FrontendField::Password => &self.password,
            FrontendField::ContentDirectory => &self.content_directory,
        }
    }

    fn field_mut(&mut self, field: FrontendField) -> &mut String {
        match field {
            FrontendField::Address => &mut self.address,
            FrontendField::Name => &mut self.name,
            FrontendField::Password => &mut self.password,
            FrontendField::ContentDirectory => &mut self.content_directory,
        }
    }

    pub fn begin_edit(&mut self, field: FrontendField) {
        let original = self.field(field).clone();
        self.preedit.clear();
        self.editing = Some(TextEdit {
            field,
            cursor: original.len(),
            original,
        });
        self.error = None;
    }

    pub fn end_edit(&mut self, cancel: bool) -> Option<FrontendField> {
        let edit = self.editing.take()?;
        self.preedit.clear();
        if cancel {
            *self.field_mut(edit.field) = edit.original;
        }
        Some(edit.field)
    }

    pub fn insert_text(&mut self, text: &str) {
        let Some(edit) = &self.editing else { return };
        let field = edit.field;
        let cursor = edit.cursor;
        let text = text
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>();
        if self.field(field).len().saturating_add(text.len()) > 4096 {
            self.error = Some("Text is too long".into());
            return;
        }
        self.field_mut(field).insert_str(cursor, &text);
        self.error = None;
        if let Some(edit) = &mut self.editing {
            edit.cursor += text.len();
        }
    }

    pub fn set_preedit(&mut self, text: &str) {
        let Some(edit) = &self.editing else { return };
        if self.field(edit.field).len().saturating_add(text.len()) > 4096 {
            self.error = Some("Text is too long".into());
            return;
        }
        self.preedit = text.chars().filter(|ch| !ch.is_control()).collect();
        self.error = None;
    }

    pub fn backspace(&mut self) {
        let Some(edit) = &self.editing else { return };
        let (field, cursor) = (edit.field, edit.cursor);
        let Some((previous, _)) = self.field(field)[..cursor].char_indices().next_back() else {
            return;
        };
        self.field_mut(field).replace_range(previous..cursor, "");
        self.error = None;
        if let Some(edit) = &mut self.editing {
            edit.cursor = previous;
        }
    }

    pub fn delete(&mut self) {
        let Some(edit) = &self.editing else { return };
        let (field, cursor) = (edit.field, edit.cursor);
        let Some(ch) = self.field(field)[cursor..].chars().next() else {
            return;
        };
        self.field_mut(field)
            .replace_range(cursor..cursor + ch.len_utf8(), "");
        self.error = None;
    }

    pub fn move_cursor(&mut self, direction: i8) {
        let Some(edit) = &self.editing else { return };
        let (field, cursor) = (edit.field, edit.cursor);
        let value = self.field(field);
        let next = if direction < 0 {
            value[..cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index)
        } else {
            value[cursor..]
                .chars()
                .next()
                .map_or(cursor, |ch| cursor + ch.len_utf8())
        };
        if let Some(edit) = &mut self.editing {
            edit.cursor = next;
        }
    }

    pub fn cursor_to_edge(&mut self, end: bool) {
        let Some(edit) = &self.editing else { return };
        let cursor = if end { self.field(edit.field).len() } else { 0 };
        if let Some(edit) = &mut self.editing {
            edit.cursor = cursor;
        }
    }

    fn display_field(&self, field: FrontendField) -> String {
        let value = self.field(field);
        let mut visible = if field == FrontendField::Password {
            "*".repeat(value.chars().count())
        } else {
            value.clone()
        };
        if let Some(edit) = &self.editing
            && edit.field == field
        {
            let cursor = if field == FrontendField::Password {
                value[..edit.cursor].chars().count()
            } else {
                edit.cursor
            };
            let preedit = if field == FrontendField::Password {
                "*".repeat(self.preedit.chars().count())
            } else {
                self.preedit.clone()
            };
            visible.insert_str(cursor, &preedit);
            visible.insert(cursor + preedit.len(), '|');
        }
        visible
    }

    pub fn build_menu(&self, fov: f32, sensitivity: f32, fullscreen: bool, has_hud: bool) -> Menu {
        let button = |label: String, action| MenuItem { label, action };
        let open = |page| ClientCommand::Frontend(FrontendCommand::Open(page));
        let field = |label: &str, id| {
            button(
                format!("{label}: {}", self.display_field(id)),
                ClientCommand::Frontend(FrontendCommand::Edit(id)),
            )
        };
        let unavailable =
            |label: &str| button(label.into(), ClientCommand::Unavailable(label.into()));
        let back = |page| button("BACK".into(), open(page));
        let (title, items, back_action) = match self.page {
            FrontendPage::Main => (
                "QFUSION",
                vec![
                    button("PLAY ONLINE".into(), open(FrontendPage::Online)),
                    button("LOCAL GAME".into(), open(FrontendPage::LocalMode)),
                    unavailable("DEMOS - NO PLAYBACK"),
                    button("SETTINGS".into(), open(FrontendPage::Settings)),
                    button("QUIT".into(), open(FrontendPage::Quit)),
                ],
                open(FrontendPage::Quit),
            ),
            FrontendPage::Online => (
                "PLAY ONLINE",
                vec![
                    unavailable("BROWSER - NO DISCOVERY"),
                    field("SERVER", FrontendField::Address),
                    field("PLAYER", FrontendField::Name),
                    field("PASSWORD", FrontendField::Password),
                    field("CONTENT DIR", FrontendField::ContentDirectory),
                    button(
                        format!(
                            "DOWNLOADS: {}",
                            if self.no_downloads { "OFF" } else { "ON" }
                        ),
                        ClientCommand::Frontend(FrontendCommand::ToggleDownloads),
                    ),
                    button(
                        "CONNECT".into(),
                        ClientCommand::Frontend(FrontendCommand::Connect),
                    ),
                    back(FrontendPage::Main),
                ],
                open(FrontendPage::Main),
            ),
            FrontendPage::LocalMode => (
                "LOCAL GAME - GAMETYPE",
                vec![
                    button(
                        "BOMB".into(),
                        ClientCommand::Frontend(FrontendCommand::ChooseBomb),
                    ),
                    button(
                        "FREEPLAY".into(),
                        ClientCommand::Frontend(FrontendCommand::ChooseFreeplay),
                    ),
                    back(FrontendPage::Main),
                ],
                open(FrontendPage::Main),
            ),
            FrontendPage::LocalMaps => {
                let mut items = vec![
                    field("CONTENT DIR", FrontendField::ContentDirectory),
                    button(
                        "RESCAN MAPS".into(),
                        ClientCommand::Frontend(FrontendCommand::RescanMaps),
                    ),
                ];
                match &self.catalog {
                    None if self.catalog_worker.is_some() => {
                        items.push(unavailable("SCANNING MAPS..."))
                    }
                    None => items.push(unavailable("MAP SCAN UNAVAILABLE")),
                    Some(catalog) if catalog.maps.is_empty() => {
                        items.push(unavailable("NO MAPS FOUND - SET CONTENT DIR"))
                    }
                    Some(catalog) => {
                        for (index, map) in catalog.maps.iter().enumerate() {
                            let source = map.input.file_name().map_or_else(
                                || map.input.display().to_string(),
                                |name| name.to_string_lossy().into_owned(),
                            );
                            let detail = map.entry.as_deref().unwrap_or(&map.name);
                            items.push(button(
                                format!("{}  [{source}: {detail}]", map.name),
                                ClientCommand::Frontend(FrontendCommand::SelectMap(index)),
                            ));
                        }
                    }
                }
                items.push(back(FrontendPage::LocalMode));
                ("LOCAL GAME - MAP", items, open(FrontendPage::LocalMode))
            }
            FrontendPage::LocalRules => (
                "LOCAL GAME - RULES",
                vec![
                    unavailable(&format!(
                        "MAP: {}",
                        self.selected_map
                            .as_ref()
                            .map_or("(none)", |map| map.name.as_str())
                    )),
                    unavailable(&format!(
                        "SOURCE: {}",
                        self.selected_map
                            .as_ref()
                            .and_then(|map| map.input.file_name())
                            .map_or_else(|| "(none)".into(), |name| name.to_string_lossy())
                    )),
                    unavailable(&format!(
                        "ENTRY: {}",
                        self.selected_map
                            .as_ref()
                            .and_then(|map| map.entry.as_deref())
                            .unwrap_or("(loose BSP)")
                    )),
                    field("PLAYER", FrontendField::Name),
                    button(
                        "BOTS".into(),
                        ClientCommand::Frontend(FrontendCommand::SetBots(self.bots)),
                    ),
                    unavailable("PUBLIC / SKILL - UNAVAILABLE"),
                    button(
                        "START".into(),
                        ClientCommand::Frontend(FrontendCommand::StartLocal),
                    ),
                    back(FrontendPage::LocalMaps),
                ],
                open(FrontendPage::LocalMaps),
            ),
            FrontendPage::Settings => {
                let back_action = if self.settings_from_game {
                    ClientCommand::OpenPauseMenu
                } else {
                    open(FrontendPage::Main)
                };
                (
                    "SETTINGS",
                    vec![
                        button("SOUND".into(), ClientCommand::OpenSoundSettings),
                        if has_hud {
                            button("HUD".into(), ClientCommand::OpenHudSettings)
                        } else {
                            unavailable("HUD - AVAILABLE IN A GAME")
                        },
                        button(
                            format!("FULLSCREEN: {}", if fullscreen { "ON" } else { "OFF" }),
                            ClientCommand::ToggleFullscreen,
                        ),
                        button("FIELD OF VIEW".into(), ClientCommand::SetFov(fov)),
                        button(
                            "SENSITIVITY".into(),
                            ClientCommand::SetSensitivity(sensitivity),
                        ),
                        button("KEY BINDINGS".into(), ClientCommand::OpenKeybindings),
                        if let Some(choice) = &self.selected_player_model {
                            button(
                                format!("PLAYER MODEL: {}", choice.name),
                                open(FrontendPage::PlayerModels),
                            )
                        } else if !self.player_models.is_empty() {
                            button("PLAYER MODEL".into(), open(FrontendPage::PlayerModels))
                        } else {
                            unavailable("PLAYER MODEL - UNAVAILABLE")
                        },
                        button("BACK".into(), back_action.clone()),
                    ],
                    back_action,
                )
            }
            FrontendPage::PlayerModels => {
                let mut items = self
                    .player_models
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| MenuItem {
                        label: if self
                            .selected_player_model
                            .as_ref()
                            .is_some_and(|selected| selected.model == choice.model)
                        {
                            format!("> {}", choice.name)
                        } else {
                            choice.name.clone()
                        },
                        action: ClientCommand::Frontend(FrontendCommand::ChoosePlayerModel(index)),
                    })
                    .collect::<Vec<_>>();
                let mut previews = self
                    .player_models
                    .iter()
                    .map(|choice| Some(choice.preview()))
                    .collect::<Vec<_>>();
                if items.is_empty() {
                    items.push(unavailable("NO PLAYER MODELS FOUND"));
                    previews.push(None);
                }
                items.push(back(FrontendPage::Settings));
                previews.push(None);
                let mut menu =
                    Menu::new("PLAYER MODEL", items).set_back_action(open(FrontendPage::Settings));
                menu.set_row_previews(previews);
                return menu;
            }
            FrontendPage::Quit => {
                let back_action = if self.quit_from_game {
                    ClientCommand::OpenPauseMenu
                } else {
                    open(FrontendPage::Main)
                };
                (
                    "QUIT QFUSION?",
                    vec![
                        button("QUIT".into(), ClientCommand::Quit),
                        button("CANCEL".into(), back_action.clone()),
                    ],
                    back_action,
                )
            }
        };
        Menu::new(title, items).set_back_action(back_action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{CliAction, parse_args_from};
    use crate::ui::MenuKey;

    fn frontend() -> Frontend {
        let CliAction::Run(options) = parse_args_from(Vec::new()).unwrap() else {
            panic!("expected run");
        };
        Frontend::new(&options)
    }

    #[test]
    fn main_menu_routes_to_online_and_local_flows() {
        let state = frontend();
        let mut menu = state.build_menu(100.0, 3.0, false, false);
        menu.open();
        assert_eq!(
            menu.key(MenuKey::Activate),
            Some(ClientCommand::Frontend(FrontendCommand::Open(
                FrontendPage::Online
            )))
        );
        let _ = menu.key(MenuKey::Down);
        assert_eq!(
            menu.key(MenuKey::Activate),
            Some(ClientCommand::Frontend(FrontendCommand::Open(
                FrontendPage::LocalMode
            )))
        );
    }

    #[test]
    fn text_editing_preserves_unicode_and_cancel_restores_value() {
        let mut state = frontend();
        state.page = FrontendPage::Online;
        state.begin_edit(FrontendField::Name);
        state.set_preedit("é");
        let menu = state.build_menu(100.0, 3.0, false, false);
        assert!(
            menu.items()
                .iter()
                .any(|item| item.label == "PLAYER: Playeré|")
        );
        assert_eq!(state.name, "Player");
        state.set_preedit("");
        state.insert_text("é");
        state.move_cursor(-1);
        state.backspace();
        assert_eq!(state.name, "Playeé");
        state.end_edit(true);
        assert_eq!(state.name, "Player");
    }

    #[test]
    fn password_is_masked_in_menu_labels() {
        let mut state = frontend();
        state.page = FrontendPage::Online;
        state.password = "sëcret".into();
        let menu = state.build_menu(100.0, 3.0, false, false);
        assert!(
            menu.items()
                .iter()
                .any(|item| item.label == "PASSWORD: ******")
        );
        assert!(
            !menu
                .items()
                .iter()
                .any(|item| item.label.contains("sëcret"))
        );
        state.begin_edit(FrontendField::Password);
        state.set_preedit("秘密");
        let menu = state.build_menu(100.0, 3.0, false, false);
        assert!(
            menu.items()
                .iter()
                .any(|item| item.label == "PASSWORD: ********|")
        );
        assert!(!menu.items().iter().any(|item| item.label.contains("秘密")));
    }

    #[test]
    fn settings_and_local_rules_build_sliders_with_current_values() {
        let mut state = frontend();
        state.page = FrontendPage::Settings;
        let menu = state.build_menu(99.5, 3.25, false, false);
        let fov = menu
            .items()
            .iter()
            .find(|item| item.label == "FIELD OF VIEW")
            .unwrap();
        assert_eq!(fov.action, ClientCommand::SetFov(99.5));
        let sensitivity = menu
            .items()
            .iter()
            .find(|item| item.label == "SENSITIVITY")
            .unwrap();
        assert_eq!(sensitivity.action, ClientCommand::SetSensitivity(3.25));

        state.page = FrontendPage::LocalRules;
        state.bots = 7;
        let menu = state.build_menu(100.0, 3.0, false, false);
        let bots = menu
            .items()
            .iter()
            .find(|item| item.label == "BOTS")
            .unwrap();
        assert_eq!(
            bots.action,
            ClientCommand::Frontend(FrontendCommand::SetBots(7))
        );
    }

    #[test]
    fn player_model_page_lists_choices_with_preview_actions() {
        let mut state = frontend();
        let choice = PlayerModelChoice {
            name: "VICIIOUS".into(),
            model: "models/players/viciious/tris.iqm".into(),
            skin: Some("models/players/viciious/default.skin".into()),
            animation_config: "models/players/viciious/animation.cfg".into(),
        };
        state.player_models = vec![choice.clone()];
        state.selected_player_model = Some(choice);

        state.page = FrontendPage::Settings;
        let menu = state.build_menu(100.0, 3.0, false, false);
        assert!(menu.items().iter().any(|item| {
            item.label == "PLAYER MODEL: VICIIOUS"
                && item.action
                    == ClientCommand::Frontend(FrontendCommand::Open(FrontendPage::PlayerModels))
        }));

        state.page = FrontendPage::PlayerModels;
        let menu = state.build_menu(100.0, 3.0, false, false);
        assert_eq!(menu.title(), "PLAYER MODEL");
        assert_eq!(menu.items()[0].label, "> VICIIOUS");
        assert_eq!(
            menu.items()[0].action,
            ClientCommand::Frontend(FrontendCommand::ChoosePlayerModel(0))
        );
    }

    #[test]
    fn launch_options_preserve_map_provenance_and_validate_remote_fields() {
        let CliAction::Run(base) = parse_args_from(Vec::new()).unwrap() else {
            panic!("expected run");
        };
        let mut state = Frontend::new(&base);
        state.selected_map = Some(MapChoice {
            input: PathBuf::from("pack.pk3"),
            entry: Some("Maps/Arena.BSP".into()),
            name: "Arena".into(),
        });
        state.gametype = GametypeKind::Freeplay;
        state.bots = 63;
        state.name = " Ada ".into();
        let local = state.local_options(&base).unwrap();
        assert_eq!(local.input, Some(PathBuf::from("pack.pk3")));
        assert_eq!(local.entry.as_deref(), Some("Maps/Arena.BSP"));
        assert_eq!(local.name, "Ada");
        assert!(local.freeplay);
        assert_eq!(local.bots, 63);

        state.address = "[::1]:27960".into();
        state.password = "secret".into();
        let remote = state.remote_options(&base).unwrap();
        assert_eq!(remote.connect.as_deref(), Some("[::1]:27960"));
        assert_eq!(remote.password.as_deref(), Some("secret"));
        assert!(remote.input.is_none());
        state.address = "missing-port".into();
        assert!(state.remote_options(&base).is_err());
    }
}
