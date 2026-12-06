use qf_render::canvas::{Canvas, FontSpec, FontStyle, HAnchor, HudAlign, Screen, VAnchor};

pub(crate) const BACKGROUND: [f32; 4] = [17.0 / 255.0, 21.0 / 255.0, 28.0 / 255.0, 1.0];
pub(crate) const PANEL: [f32; 4] = [28.0 / 255.0, 34.0 / 255.0, 44.0 / 255.0, 1.0];
pub(crate) const TEXT: [f32; 4] = [244.0 / 255.0, 246.0 / 255.0, 248.0 / 255.0, 1.0];
pub(crate) const MUTED: [f32; 4] = [174.0 / 255.0, 185.0 / 255.0, 199.0 / 255.0, 1.0];
pub(crate) const ACCENT: [f32; 4] = [1.0, 157.0 / 255.0, 51.0 / 255.0, 1.0];
pub(crate) const ERROR: [f32; 4] = [1.0, 107.0 / 255.0, 107.0 / 255.0, 1.0];
pub(crate) const HIGHLIGHT: [f32; 4] = [0.20, 0.24, 0.30, 1.0];

pub(crate) fn text(
    canvas: &mut Canvas,
    text: impl Into<String>,
    position: [f32; 2],
    size: f32,
    color: [f32; 4],
    bold: bool,
    max_width: Option<f32>,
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
        HudAlign::new(HAnchor::Left, VAnchor::Middle),
        position,
        color,
        false,
        max_width,
        text,
    );
}

pub(crate) fn fit_label(text: &str, width: f32, font_size: f32) -> String {
    let max = (width / font_size.max(1.0)).floor().max(1.0) as usize;
    let chars = text.chars().collect::<Vec<_>>();
    if chars.len() <= max {
        return text.to_owned();
    }
    if max <= 3 {
        return ".".repeat(max);
    }
    if let Some(cursor) = chars.iter().position(|ch| *ch == '|')
        && max > 8
    {
        let visible = max - 6;
        let start = cursor
            .saturating_sub(visible / 2)
            .min(chars.len() - visible);
        let mut result = if start > 0 {
            "...".to_owned()
        } else {
            String::new()
        };
        result.extend(chars[start..start + visible].iter());
        if start + visible < chars.len() {
            result.push_str("...");
        }
        return result;
    }
    let visible = max - 3;
    let first = visible.div_ceil(2);
    let last = visible - first;
    let mut result = chars[..first].iter().collect::<String>();
    result.push_str("...");
    result.extend(chars[chars.len() - last..].iter());
    result
}

pub(crate) fn notice(screen: &Screen, canvas: &mut Canvas, message: &str, error: bool) {
    let scale = screen.scale.max(0.1);
    let height = (30.0 * scale).min(screen.height);
    let width = screen.width.max(1.0);
    let size = (13.0 * scale).min(height * 0.5).max(1.0);
    canvas.draw_solid_rect(0.0, 0.0, width, height, PANEL);
    text(
        canvas,
        fit_label(message, (width - 24.0 * scale).max(1.0), size),
        [12.0 * scale, height * 0.5],
        size,
        if error { ERROR } else { MUTED },
        false,
        Some((width - 24.0 * scale).max(1.0)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_editable_values_keep_the_caret_visible() {
        let value = "SERVER: a-very-long-hostname-with-the-caret-here|and-more-text";
        let visible = fit_label(value, 20.0 * 16.0, 16.0);
        assert!(visible.contains('|'));
        assert!(visible.chars().count() <= 20);
        assert!(visible.starts_with("..."));
        assert!(visible.ends_with("..."));
    }
}
