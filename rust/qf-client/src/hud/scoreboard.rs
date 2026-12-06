//! Hold-to-view roster and match-score overlay.

use qf_render::canvas::{Canvas, FontSpec, FontStyle, HAnchor, HudAlign, Screen, VAnchor};
use qf_sim::combat::Team;

use crate::session::{BombHud, SessionRosterEntry};
use crate::ui::style::{ACCENT, BACKGROUND, HIGHLIGHT, MUTED, PANEL, TEXT, fit_label};

const ALPHA_COLOR: [f32; 4] = [0.42, 0.68, 1.0, 1.0];
const BETA_COLOR: [f32; 4] = [1.0, 0.49, 0.43, 1.0];

struct TeamGroup<'a> {
    name: &'static str,
    color: [f32; 4],
    players: Vec<&'a SessionRosterEntry>,
}

fn team_groups(roster: &[SessionRosterEntry]) -> Vec<TeamGroup<'_>> {
    [
        (Team::Alpha, "ALPHA", ALPHA_COLOR),
        (Team::Beta, "BETA", BETA_COLOR),
        (Team::Spectator, "SPECTATORS", MUTED),
    ]
    .into_iter()
    .filter_map(|(team, name, color)| {
        let mut players = roster
            .iter()
            .filter(|player| player.team == team)
            .collect::<Vec<_>>();
        players.sort_by_key(|player| player.slot);
        (!players.is_empty()).then_some(TeamGroup {
            name,
            color,
            players,
        })
    })
    .collect()
}

fn player_status(player: &SessionRosterEntry) -> String {
    let mut parts = Vec::with_capacity(4);
    if player.is_bot {
        parts.push("BOT");
    }
    if player.team == Team::Spectator {
        parts.push("SPECTATING");
    } else {
        if player.ready {
            parts.push("READY");
        }
        if player.is_carrier {
            parts.push("CARRYING");
        }
        parts.push(if player.alive { "ALIVE" } else { "DEAD" });
    }
    parts.join(" / ")
}

fn draw_text(
    canvas: &mut Canvas,
    text: impl Into<String>,
    position: [f32; 2],
    max_width: f32,
    size: f32,
    color: [f32; 4],
    bold: bool,
    horizontal: HAnchor,
) {
    canvas.draw_styled_text(
        FontSpec {
            family: qf_render::canvas::font::UI_FONT_FAMILY.into(),
            style: if bold {
                FontStyle::Bold
            } else {
                FontStyle::Normal
            },
            size_px: size,
        },
        HudAlign::new(horizontal, VAnchor::Middle),
        position,
        color,
        false,
        Some(max_width.max(1.0)),
        text,
    );
}

/// Appends a centered scoreboard using the latest authoritative roster and optional Bomb score.
pub fn draw(
    screen: &Screen,
    roster: &[SessionRosterEntry],
    bomb_hud: Option<&BombHud>,
    canvas: &mut Canvas,
) {
    if !screen.width.is_finite()
        || !screen.height.is_finite()
        || screen.width <= 0.0
        || screen.height <= 0.0
    {
        return;
    }

    let groups = team_groups(roster);
    let row_count = roster.len().max(1);
    let logical_height =
        24.0 + 28.0 + 23.0 + 20.0 + groups.len() as f32 * 21.0 + row_count as f32 * 24.0 + 12.0;
    let base_scale = if screen.scale.is_finite() {
        screen.scale.max(0.1)
    } else {
        1.0
    };
    let max_height = (screen.height - 24.0 * base_scale).max(1.0);
    let scale = base_scale.min((max_height / logical_height).max(0.1));
    let padding = 12.0 * scale;
    let title_height = 28.0 * scale;
    let summary_height = 23.0 * scale;
    let column_height = 20.0 * scale;
    let section_height = 21.0 * scale;
    let row_height = 24.0 * scale;
    let footer_height = 12.0 * scale;
    let panel_height = logical_height * scale;
    let horizontal_margin = (12.0 * scale).min(screen.width * 0.05);
    let panel_width = (screen.width - 2.0 * horizontal_margin)
        .min(760.0 * scale)
        .max(1.0);
    let x = (screen.width - panel_width) * 0.5;
    let y = (screen.height - panel_height) * 0.5;
    let panel_color = [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2], 0.97];
    let header_color = [PANEL[0], PANEL[1], PANEL[2], 0.98];
    let text_size = 12.0 * scale;
    let inset_width = (panel_width - 2.0 * padding).max(1.0);

    canvas.draw_solid_rect(0.0, 0.0, screen.width, screen.height, [0.0, 0.0, 0.0, 0.48]);
    canvas.draw_solid_rect(x, y, panel_width, panel_height, panel_color);
    canvas.draw_solid_rect(
        x,
        y,
        panel_width,
        title_height + summary_height,
        header_color,
    );
    canvas.draw_solid_rect(
        x,
        y + title_height + summary_height - scale,
        panel_width,
        scale,
        ACCENT,
    );

    let mut cursor_y = y + padding;
    draw_text(
        canvas,
        "SCOREBOARD",
        [x + padding, cursor_y + title_height * 0.5],
        inset_width * 0.6,
        18.0 * scale,
        TEXT,
        true,
        HAnchor::Left,
    );
    let player_count = format!(
        "{} PLAYER{}",
        roster.len(),
        if roster.len() == 1 { "" } else { "S" }
    );
    draw_text(
        canvas,
        player_count,
        [x + panel_width - padding, cursor_y + title_height * 0.5],
        inset_width * 0.4,
        text_size,
        MUTED,
        false,
        HAnchor::Right,
    );
    cursor_y += title_height;

    let summary = bomb_hud.map_or_else(
        || "AUTHORITATIVE PLAYER ROSTER".to_owned(),
        |hud| format!("ALPHA {}  -  {} BETA", hud.score[0], hud.score[1]),
    );
    draw_text(
        canvas,
        summary,
        [x + panel_width * 0.5, cursor_y + summary_height * 0.5],
        inset_width,
        13.0 * scale,
        if bomb_hud.is_some() { TEXT } else { MUTED },
        true,
        HAnchor::Center,
    );
    cursor_y += summary_height;

    draw_text(
        canvas,
        "PLAYER",
        [x + padding, cursor_y + column_height * 0.5],
        inset_width * 0.65,
        10.0 * scale,
        MUTED,
        true,
        HAnchor::Left,
    );
    draw_text(
        canvas,
        "STATUS",
        [x + panel_width - padding, cursor_y + column_height * 0.5],
        inset_width * 0.35,
        10.0 * scale,
        MUTED,
        true,
        HAnchor::Right,
    );
    cursor_y += column_height;

    if groups.is_empty() {
        draw_text(
            canvas,
            "WAITING FOR PLAYER DATA",
            [x + padding, cursor_y + row_height * 0.5],
            inset_width,
            text_size,
            MUTED,
            false,
            HAnchor::Left,
        );
    } else {
        for group in groups {
            canvas.draw_solid_rect(
                x + padding,
                cursor_y,
                inset_width,
                section_height,
                [PANEL[0], PANEL[1], PANEL[2], 0.82],
            );
            draw_text(
                canvas,
                group.name,
                [x + padding + 8.0 * scale, cursor_y + section_height * 0.5],
                inset_width * 0.65,
                11.0 * scale,
                group.color,
                true,
                HAnchor::Left,
            );
            draw_text(
                canvas,
                format!(
                    "{} PLAYER{}",
                    group.players.len(),
                    if group.players.len() == 1 { "" } else { "S" }
                ),
                [
                    x + panel_width - padding - 8.0 * scale,
                    cursor_y + section_height * 0.5,
                ],
                inset_width * 0.3,
                10.0 * scale,
                MUTED,
                false,
                HAnchor::Right,
            );
            cursor_y += section_height;

            for player in group.players {
                if player.is_local {
                    canvas.draw_solid_rect(
                        x + padding,
                        cursor_y,
                        inset_width,
                        row_height,
                        [HIGHLIGHT[0], HIGHLIGHT[1], HIGHLIGHT[2], 0.92],
                    );
                    canvas.draw_solid_rect(x + padding, cursor_y, 2.0 * scale, row_height, ACCENT);
                }
                let marker_size = 6.0 * scale;
                canvas.draw_solid_rect(
                    x + padding + 8.0 * scale,
                    cursor_y + (row_height - marker_size) * 0.5,
                    marker_size,
                    marker_size,
                    group.color,
                );
                let name_x = x + padding + 20.0 * scale;
                let status_width = (180.0 * scale).min(inset_width * 0.42);
                let name_width = (panel_width - padding - status_width - name_x + x).max(1.0);
                let name = fit_label(&player.name, name_width, text_size);
                draw_text(
                    canvas,
                    name,
                    [name_x, cursor_y + row_height * 0.5],
                    name_width,
                    text_size,
                    if player.is_local { ACCENT } else { TEXT },
                    player.is_local,
                    HAnchor::Left,
                );
                let status = fit_label(&player_status(player), status_width, 10.0 * scale);
                draw_text(
                    canvas,
                    status,
                    [
                        x + panel_width - padding - status_width,
                        cursor_y + row_height * 0.5,
                    ],
                    status_width,
                    10.0 * scale,
                    if player.team == Team::Spectator || !player.alive {
                        MUTED
                    } else if player.is_carrier {
                        ACCENT
                    } else {
                        TEXT
                    },
                    false,
                    HAnchor::Left,
                );
                canvas.draw_solid_rect(
                    x + padding,
                    cursor_y + row_height - scale,
                    inset_width,
                    scale,
                    [1.0, 1.0, 1.0, 0.035],
                );
                cursor_y += row_height;
            }
        }
    }

    let footer_y = y + panel_height - footer_height * 0.5;
    draw_text(
        canvas,
        "HOLD SCOREBOARD KEY TO CLOSE",
        [x + panel_width * 0.5, footer_y],
        inset_width,
        9.0 * scale,
        MUTED,
        false,
        HAnchor::Center,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use qf_render::canvas::HudDrawCmd;

    const SCREEN: Screen = Screen {
        width: 1280.0,
        height: 720.0,
        scale: 1.0,
    };

    fn roster_entry(
        slot: usize,
        name: &str,
        team: Team,
        alive: bool,
        is_local: bool,
    ) -> SessionRosterEntry {
        SessionRosterEntry {
            slot,
            name: name.to_owned(),
            team,
            alive,
            ready: false,
            is_bot: false,
            is_carrier: false,
            is_local,
        }
    }

    fn texts(canvas: &Canvas) -> Vec<&str> {
        canvas
            .commands
            .iter()
            .filter_map(|command| match command {
                HudDrawCmd::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn displays_team_score_and_authoritative_player_states() {
        let roster = vec![
            SessionRosterEntry {
                is_carrier: true,
                ..roster_entry(0, "LOCAL", Team::Alpha, true, true)
            },
            SessionRosterEntry {
                is_bot: true,
                ..roster_entry(1, "BOT", Team::Beta, false, false)
            },
            roster_entry(2, "SPECTATOR", Team::Spectator, false, false),
        ];
        let bomb_hud = BombHud {
            score: [4, 2],
            ..BombHud::default()
        };
        let mut canvas = Canvas::default();

        draw(&SCREEN, &roster, Some(&bomb_hud), &mut canvas);

        let texts = texts(&canvas);
        assert!(texts.contains(&"ALPHA 4  -  2 BETA"));
        assert!(texts.contains(&"LOCAL"));
        assert!(texts.contains(&"CARRYING / ALIVE"));
        assert!(texts.contains(&"BOT / DEAD"));
        assert!(texts.contains(&"SPECTATING"));
    }

    #[test]
    fn empty_roster_shows_waiting_message() {
        let mut canvas = Canvas::default();

        draw(&SCREEN, &[], None, &mut canvas);

        assert!(texts(&canvas).contains(&"WAITING FOR PLAYER DATA"));
    }
}
