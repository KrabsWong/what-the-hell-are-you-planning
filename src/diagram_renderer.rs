//! Shared native diagram rendering for the reader and published reports.
use beautiful_mermaid_rs::{RenderOptions, theme};

fn diagram_options(dark: bool) -> RenderOptions {
    let mut colors = theme::theme("github-light").expect("bundled diagram palette");
    if dark {
        // Match the app's neutral surfaces and warm accent, including glass mode.
        colors.bg = "#303234".into();
        colors.fg = "#f0f0f1".into();
        colors.muted = Some("#c2c3c5".into());
        colors.surface = Some("#3c3e42".into());
        colors.border = Some("#7e7a70".into());
        colors.line = Some("#9ea2a8".into());
        colors.accent = Some("#d4b072".into());
    } else {
        // Warm parchment node tint + crisp contrast against the light card panel.
        colors.bg = "#ffffff".into();
        colors.fg = "#252724".into();
        colors.muted = Some("#5b615a".into());
        colors.surface = Some("#f5f0e6".into());
        colors.border = Some("#c4b496".into());
        colors.line = Some("#6f746d".into());
        colors.accent = Some("#795822".into());
    }
    RenderOptions {
        colors,
        transparent: true,
        ..RenderOptions::default()
    }
}

pub fn render_pair(source: &str) -> Result<(String, String), String> {
    if source.len() > 16_384 || source.lines().count() > 256 {
        return Err("Diagram exceeds rendering limits".into());
    }
    let options = diagram_options(false);
    let dark = diagram_options(true);
    // Prefer the new renderer. Preserve existing syntax/type support while the
    // independent library expands; a failed render never changes report source.
    if let (Ok(light), Ok(dark)) = (
        beautiful_mermaid_rs::render(source, &options),
        beautiful_mermaid_rs::render(source, &dark),
    ) {
        return Ok((light, dark));
    }
    let parsed = mermaid_rs_renderer::parse_mermaid_strict(source).map_err(|e| e.to_string())?;
    let options = mermaid_rs_renderer::RenderOptions::default();
    let layout =
        mermaid_rs_renderer::compute_layout(&parsed.graph, &options.theme, &options.layout);
    let dark = mermaid_rs_renderer::Theme {
        font_family: options.theme.font_family.clone(),
        font_size: options.theme.font_size,
        ..mermaid_rs_renderer::Theme::dark()
    };
    Ok((
        mermaid_rs_renderer::render_svg(&layout, &options.theme, &options.layout),
        mermaid_rs_renderer::render_svg(&layout, &dark, &options.layout),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reader_uses_native_diagram_theme_and_keeps_legacy_types() {
        for source in [
            include_str!("../experiments/rust-mermaid/fixtures/gates.mmd"),
            include_str!("../experiments/rust-mermaid/fixtures/state.mmd"),
            include_str!("../experiments/rust-mermaid/fixtures/sequence.mmd"),
            include_str!("../experiments/rust-mermaid/fixtures/class.mmd"),
            include_str!("../experiments/rust-mermaid/fixtures/er.mmd"),
            include_str!("../experiments/rust-mermaid/fixtures/xychart.mmd"),
        ] {
            let (light, dark) = render_pair(source).unwrap();
            let expected = beautiful_mermaid_rs::render(source, &diagram_options(true)).unwrap();
            assert_eq!(dark, expected);
            assert!(light.contains("<svg"));
        }
        assert!(render_pair("pie\n\"Complete\" : 2\n\"Pending\" : 1").is_ok());
        let dotted_compact = "flowchart TD\nA[FOMC] -.确认而非改变预期.-> B[Target]";
        let (_, dark_dotted) = render_pair(dotted_compact).unwrap();
        assert_eq!(
            dark_dotted,
            beautiful_mermaid_rs::render(dotted_compact, &diagram_options(true)).unwrap()
        );
        assert!(render_pair("invalid diagram").is_err());
    }
}
