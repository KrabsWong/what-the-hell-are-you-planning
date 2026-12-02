//! Native, offline diagrams and math. Preparation happens in TextView's parser,
//! not in its per-frame renderer; the original Markdown stays authoritative.
use gpui_kit::{
    base::text::{
        InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin, markdown_ast::Node,
    },
    component::{Theme, button::ButtonVariants},
    prelude::FluentBuilder,
    *,
};
use std::sync::{Arc, LazyLock};

pub fn extensions() -> MarkdownExtensions {
    static EXTENSIONS: LazyLock<MarkdownExtensions> = LazyLock::new(|| {
        MarkdownExtensions::default()
            .plugin(RichBlock)
            .plugin(InlineMath)
    });
    EXTENSIONS.clone()
}

struct Graphic {
    light: Arc<Image>,
    dark: Arc<Image>,
    width: f32,
    height: f32,
    baseline: f32,
    diagram_svg: Option<(Arc<str>, Arc<str>)>,
}

impl Graphic {
    fn image(&self, cx: &App) -> Arc<Image> {
        if Theme::global(cx).is_dark() {
            self.dark.clone()
        } else {
            self.light.clone()
        }
    }
}

fn estimate_text_width_pt(text: &str, font_size_pt: f64) -> f64 {
    let mut units = 0.0;
    for ch in text.chars() {
        units += if !ch.is_ascii() {
            1.02
        } else if ch.is_ascii_uppercase() || matches!(ch, 'M' | 'W' | 'm' | 'w') {
            0.66
        } else if ch.is_ascii_alphanumeric() {
            0.52
        } else if matches!(ch, ' ' | ':' | '.' | ',' | '/' | '-') {
            0.34
        } else {
            0.55
        };
    }
    (units * font_size_pt + 1.5).max(font_size_pt * 0.4)
}

fn needs_text_fallback(text: &str) -> bool {
    text.chars().any(|ch| !ch.is_ascii() || ch == ':')
}

fn rewrite_latex_text_blocks(source: &str, font_size_pt: f64) -> Option<(String, Vec<String>)> {
    let mut out = String::with_capacity(source.len());
    let mut replacements = Vec::new();
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if source[i..].starts_with(r"\text{") {
            let content_start = i + r"\text{".len();
            let mut depth = 1usize;
            let mut j = content_start;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if depth == 0 {
                let content = &source[content_start..j - 1];
                if needs_text_fallback(content) {
                    let width_pt = estimate_text_width_pt(content, font_size_pt);
                    // Reserve horizontal advance using upright ASCII sentinel glyphs (`q` + `i`s)
                    // that are guaranteed to exist in STIX Two Math, then swap them for <text>.
                    let i_count = ((width_pt / (font_size_pt * 0.28)).round() as usize).max(2);
                    out.push_str(r"\text{q");
                    for _ in 0..i_count {
                        out.push('i');
                    }
                    out.push('q');
                    out.push('}');
                    replacements.push(content.to_string());
                    i = j;
                    continue;
                }
            }
        }
        let ch = source[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    (!replacements.is_empty()).then_some((out, replacements))
}

fn escape_svg_text(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn parse_translate(tag: &str) -> Option<(f64, f64)> {
    let needle = "transform=\"translate(";
    let start = tag.find(needle)? + needle.len();
    let end = tag[start..].find(')')? + start;
    let mut parts = tag[start..end].split_whitespace();
    let x = parts.next()?.parse::<f64>().ok()?;
    let y = parts.next()?.parse::<f64>().ok()?;
    Some((x, y))
}

fn inject_text_placeholders(
    svg: &str,
    replacements: &[String],
    font_size_pt: f64,
    fill: &str,
) -> String {
    let mut result = svg.to_string();
    // Each placeholder was emitted as `q` + `i`s + `q`. Locate consecutive runs where
    // the first and last <path> share the same `d` (upright `q`) and all inner <path>s
    // share the same `d` (upright `i`), remove those <path> tags, and insert <text>.
    for content in replacements {
        let width_pt = estimate_text_width_pt(content, font_size_pt);
        let i_count = ((width_pt / (font_size_pt * 0.28)).round() as usize).max(2);
        let run_len = i_count + 2;

        let mut paths: Vec<(usize, usize, String, f64, f64)> = Vec::new();
        let mut cursor = 0;
        while let Some(rel) = result[cursor..].find("<path ") {
            let start = cursor + rel;
            let Some(end_rel) = result[start..].find("/>") else {
                break;
            };
            let end = start + end_rel + 2;
            let tag = &result[start..end];
            if let (Some(d_start), Some((x, y))) = (tag.find("d=\""), parse_translate(tag)) {
                let d_val_start = d_start + 3;
                if let Some(d_end) = tag[d_val_start..].find('"') {
                    paths.push((start, end, tag[d_val_start..d_val_start + d_end].to_string(), x, y));
                }
            }
            cursor = end;
        }

        if let Some(window) = paths.windows(run_len).find(|w| {
            let q_d = &w[0].2;
            let i_d = &w[1].2;
            q_d != i_d
                && &w[run_len - 1].2 == q_d
                && w[1..run_len - 1].iter().all(|p| &p.2 == i_d)
        }) {
            let remove_start = window[0].0;
            let remove_end = window[run_len - 1].1;
            let x = window[0].3;
            let y = window[0].4;
            let text_el = format!(
                r#"<text x="{x:.3}" y="{y:.3}" font-family=".AppleSystemUIFont, sans-serif" font-size="{font_size_pt:.2}pt" fill="{fill}">{}</text>"#,
                escape_svg_text(content)
            );
            result.replace_range(remove_start..remove_end, &text_el);
        }
    }
    result
}

fn render_latex_pair(
    source: &str,
    font: &latex_rust::MathFont,
    options: &mut latex_rust::SvgOptions,
) -> Result<(String, String, f32), String> {
    let style = if options.display {
        latex_rust::MathStyle::Display
    } else {
        latex_rust::MathStyle::Text
    };
    let ast = latex_rust::parse(source).map_err(|e| e.to_string())?;
    match latex_rust::layout_with_em_size_pt(&ast, font, style, &options.font_size_pt) {
        Ok(math_box) => {
            let baseline = f32::from_bits(math_box.height.to_ieee32_bits()) * 16.;
            let light =
                latex_rust::render_svg(&math_box, font, options).map_err(|e| e.to_string())?;
            options.color = latex_rust::Color::rgb(235, 235, 235);
            let dark =
                latex_rust::render_svg(&math_box, font, options).map_err(|e| e.to_string())?;
            Ok((light, dark, baseline))
        }
        Err(err) => {
            let font_size_pt = f32::from_bits(options.font_size_pt.to_ieee32_bits()) as f64;
            let Some((rewritten, replacements)) =
                rewrite_latex_text_blocks(source, font_size_pt)
            else {
                return Err(err.to_string());
            };
            let ast = latex_rust::parse(&rewritten).map_err(|e| e.to_string())?;
            let math_box = latex_rust::layout_with_em_size_pt(&ast, font, style, &options.font_size_pt)
                .map_err(|e| e.to_string())?;
            let baseline = f32::from_bits(math_box.height.to_ieee32_bits()) * 16.;
            let light_raw =
                latex_rust::render_svg(&math_box, font, options).map_err(|e| e.to_string())?;
            options.color = latex_rust::Color::rgb(235, 235, 235);
            let dark_raw =
                latex_rust::render_svg(&math_box, font, options).map_err(|e| e.to_string())?;
            let light = inject_text_placeholders(
                &light_raw,
                &replacements,
                font_size_pt,
                "#111111",
            );
            let dark = inject_text_placeholders(
                &dark_raw,
                &replacements,
                font_size_pt,
                "#ebebeb",
            );
            Ok((light, dark, baseline))
        }
    }
}

fn prepare(source: &str, diagram: bool, display: bool) -> Result<Graphic, String> {
    let limit = if diagram { 16_384 } else { 4_096 };
    if source.len() > limit || (diagram && source.lines().count() > 256) {
        return Err("This expression is too large to preview.".into());
    }
    let (light, dark, baseline) = if diagram {
        let (light, dark) = crate::diagram_renderer::render_pair(source)?;
        (light, dark, 0.)
    } else {
        let font = latex_rust::MathFont::stix_two_math().map_err(|e| e.to_string())?;
        let mut options = latex_rust::SvgOptions {
            display,
            ..Default::default()
        };
        render_latex_pair(source, &font, &mut options)?
    };
    let tree =
        usvg::Tree::from_str(&light, &usvg::Options::default()).map_err(|e| e.to_string())?;
    let size = tree.size();
    if size.width() > 8192. || size.height() > 8192. || size.width() * size.height() > 16_000_000. {
        return Err("This diagram or formula is too large to preview.".into());
    }
    let diagram_svg = diagram.then(|| (Arc::from(light.as_str()), Arc::from(dark.as_str())));
    Ok(Graphic {
        light: Arc::new(Image::from_bytes(ImageFormat::Svg, light.into_bytes())),
        dark: Arc::new(Image::from_bytes(ImageFormat::Svg, dark.into_bytes())),
        width: size.width(),
        height: size.height(),
        baseline,
        diagram_svg,
    })
}

fn node(
    name: &'static str,
    source: &str,
    original: &str,
    diagram: bool,
    display: bool,
) -> MarkdownNode {
    MarkdownNode::new(name, prepare(source, diagram, display))
        .text(source.to_owned())
        .markdown(original.to_owned())
}

struct RichBlock;
impl MarkdownPlugin for RichBlock {
    fn name(&self) -> &str {
        "rich-block"
    }
    fn is_block(&self) -> bool {
        true
    }
    fn parse(&self, ast: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let (source, diagram) = match ast {
            Node::Code(code) if code.lang.as_deref() == Some("mermaid") => {
                (code.value.as_str(), true)
            }
            Node::Code(code) if matches!(code.lang.as_deref(), Some("math" | "latex")) => {
                (code.value.as_str(), false)
            }
            Node::Math(math) => (math.value.as_str(), false),
            _ => return None,
        };
        Some(node(
            "rich-block",
            source,
            cx.node_source(ast).unwrap_or(source),
            diagram,
            true,
        ))
    }
    fn render(&self, node: &MarkdownNode, _: &mut Window, cx: &mut App) -> impl IntoElement {
        match node
            .data::<Result<Graphic, String>>()
            .expect("rich block data")
        {
            Ok(graphic) => {
                let colors = crate::appearance::palette(cx);
                let is_diagram = graphic.diagram_svg.is_some();
                div()
                    .w_full()
                    .py_2()
                    .child(
                        div()
                            .w_full()
                            .relative()
                            .when(is_diagram, |d| {
                                d.bg(rgb(colors.panel))
                                    .border_1()
                                    .border_color(rgb(colors.line))
                                    .rounded(px(crate::appearance::GROUP_RADIUS))
                                    .p_4()
                                    .overflow_hidden()
                            })
                            .child(
                                div()
                                    .w(px(graphic.width))
                                    .max_w_full()
                                    .when(is_diagram, |d| d.mx_auto())
                                    .rounded_md()
                                    .overflow_hidden()
                                    .child(
                                        img(graphic.image(cx))
                                            .w(px(graphic.width))
                                            .max_w_full()
                                            .aspect_ratio(graphic.width / graphic.height)
                                            .object_fit(ObjectFit::Contain),
                                    ),
                            )
                            .children(graphic.diagram_svg.as_ref().map(|(light, dark)| {
                                let (light, dark) = (light.clone(), dark.clone());
                                let (width, height) = (graphic.width, graphic.height);
                                div()
                                    .absolute()
                                    .top_2()
                                    .right_2()
                                    .child(
                                        crate::controls::tool_icon(
                                            format!("open-diagram-{}", node.as_text()),
                                            assets::IconName::Expand,
                                            "Open diagram",
                                        )
                                        .secondary()
                                        .outline()
                                        .flex_shrink_0()
                                        .tooltip(crate::i18n::tr("Open diagram: zoom and pan"))
                                        .on_click(
                                            move |_, _, cx| {
                                                crate::diagram_viewer::open(
                                                    light.clone(),
                                                    dark.clone(),
                                                    width,
                                                    height,
                                                    cx,
                                                )
                                            },
                                        ),
                                    )
                            })),
                    )
                    .into_any_element()
            }
            Err(error) => div()
                .w_full()
                .p_3()
                .child(crate::i18n::tr(format!(
                    "Preview unavailable: {error}\n\n{}",
                    node.as_text()
                )))
                .into_any_element(),
        }
    }
}

struct InlineMath;
impl MarkdownPlugin for InlineMath {
    fn name(&self) -> &str {
        "inline-math"
    }
    fn parse(&self, ast: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::InlineMath(math) = ast else {
            return None;
        };
        // Avoid claiming ordinary currency pairs such as "$5 and $10".
        if math.value.starts_with(char::is_whitespace) || math.value.ends_with(char::is_whitespace)
        {
            return None;
        }
        Some(node(
            "inline-math",
            &math.value,
            cx.node_source(ast).unwrap_or(&math.value),
            false,
            false,
        ))
    }
    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        match node
            .data::<Result<Graphic, String>>()
            .expect("inline math data")
        {
            Ok(graphic) => {
                let scale = f32::from(context.font_size()) / 16.;
                Some(
                    InlineElement::new(
                        img(graphic.image(cx))
                            .w(px(graphic.width * scale))
                            .h(px(graphic.height * scale)),
                    )
                    .with_baseline(px(graphic.baseline * scale)),
                )
            }
            // Keep delimiters visible when unsupported syntax cannot be rendered.
            Err(_) => Some(InlineElement::new(node.as_markdown().to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::prepare;
    use gpui_kit::SvgRenderer;
    use std::sync::Arc;

    #[test]
    fn renders_diagrams_and_latex_offline() {
        for source in [
            include_str!("../tests/fixtures/mermaid/gates.mmd"),
            include_str!("../tests/fixtures/mermaid/state.mmd"),
            include_str!("../tests/fixtures/mermaid/sequence.mmd"),
            include_str!("../tests/fixtures/mermaid/class.mmd"),
            include_str!("../tests/fixtures/mermaid/er.mmd"),
            include_str!("../tests/fixtures/mermaid/xychart.mmd"),
        ] {
            let g = prepare(source, true, true).unwrap();
            assert!(g.width > 10. && g.height > 10.);
            // Exercise the same SVG decoder used by the application, including labels.
            g.light
                .to_image_data(SvgRenderer::new(Arc::new(())))
                .unwrap();
            g.dark
                .to_image_data(SvgRenderer::new(Arc::new(())))
                .unwrap();
        }
        for source in [
            r"E=mc^2",
            r"\frac{-b\pm\sqrt{b^2-4ac}}{2a}",
            r"\sum_{i=1}^{n} x_i",
        ] {
            let g = prepare(source, false, true).unwrap();
            assert!(g.width > 0. && g.height > 0.);
            g.light
                .to_image_data(SvgRenderer::new(Arc::new(())))
                .unwrap();
            g.dark
                .to_image_data(SvgRenderer::new(Arc::new(())))
                .unwrap();
        }
    }

    #[test]
    fn renders_cjk_and_colon_in_latex_text_blocks() {
        for (formula, expect_fallback_text) in [
            (r"\text{美股: TTM} = Q_1 + Q_2 + Q_3 + Q_4", true),
            (r"\text{A/H: TTM} = L + FY - P", false),
            (r"\text{A/H：TTM} = L + FY - P", true),
            (r"\text{只有半年报: TTM} = H1 + FY - H1_{\text{prior}}", true),
        ] {
            let graphic = prepare(formula, false, true).expect("formula should render");
            let light = std::str::from_utf8(&graphic.light.bytes).unwrap();
            let dark = std::str::from_utf8(&graphic.dark.bytes).unwrap();
            if expect_fallback_text {
                assert!(light.contains("<text "), "expected injected text in {light}");
                assert!(dark.contains("<text "), "expected injected text in {dark}");
            }
        }
    }

    #[test]
    fn invalid_and_oversized_input_has_a_recoverable_error() {
        assert!(prepare("not a diagram", true, true).is_err());
        assert!(prepare(r"\notARealCommand{x}", false, false).is_err());
        assert!(prepare(&"x".repeat(4097), false, true).is_err());
        assert!(prepare(&"A-->B\n".repeat(257), true, true).is_err());
    }
}

#[cfg(feature = "qa")]
pub fn verify_frames() {
    use gpui_kit::test::TestWindowExt;
    const SAMPLE: &str = r#"# Charts and formulas · Rendering acceptance

Architecture:

```mermaid
flowchart LR
    A[User request] --> B[Research engine]
    B --> C[Evidence and conclusions]
```

Inline math: $E=mc^2$ and $\frac{1}{2}$ beside normal text.

$$
\sigma^2 = \frac{1}{n}\sum_{i=1}^{n}(x_i-\bar{x})^2
$$

| Type | Content |
| --- | --- |
| Formula | $x^2+y^2=z^2$ |

Literal code: `$x^2$`. Currency: \$5 and \$10.

```latex
\notARealCommand{x}
```
"#;
    struct Preview(String);
    impl Render for Preview {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .p_4()
                .bg(rgb(crate::appearance::palette(cx).panel))
                .text_color(rgb(crate::appearance::palette(cx).text))
                .child(
                    base::text::TextView::markdown("preview", self.0.clone())
                        .markdown_extensions(extensions())
                        .w_full(),
                )
        }
    }
    std::fs::create_dir_all(".local/rich-markdown-qa").unwrap();
    let mut cases = vec![("markdown", SAMPLE.to_owned())];
    for (name, source) in [
        (
            "flowchart",
            include_str!("../tests/fixtures/mermaid/gates.mmd"),
        ),
        (
            "state",
            include_str!("../tests/fixtures/mermaid/state.mmd"),
        ),
        (
            "sequence",
            include_str!("../tests/fixtures/mermaid/sequence.mmd"),
        ),
        (
            "class",
            include_str!("../tests/fixtures/mermaid/class.mmd"),
        ),
        (
            "er",
            include_str!("../tests/fixtures/mermaid/er.mmd"),
        ),
        (
            "xychart",
            include_str!("../tests/fixtures/mermaid/xychart.mmd"),
        ),
    ] {
        cases.push((
            name,
            format!("# {name} rendering\n\n```mermaid\n{source}\n```"),
        ));
    }
    for (case_name, source) in cases {
        for (name, appearance, width) in [
            ("light", crate::appearance::Appearance::Light, 900.),
            ("dark", crate::appearance::Appearance::Dark, 900.),
            ("dark-glass", crate::appearance::Appearance::Dark, 900.),
            ("narrow", crate::appearance::Appearance::Light, 420.),
        ] {
            let mut cx = HeadlessAppContext::with_platform(
                platform::current_platform(true).text_system(),
                Arc::new(crate::ui_assets::AppAssets),
                platform::current_headless_renderer,
            );
            cx.update(|cx| {
                init(cx);
                #[cfg(target_os = "macos")]
                cx.set_global(crate::native_glass::GlassPalette(name == "dark-glass"));
                crate::appearance::apply(appearance, None, cx);
            });
            let handle: AnyWindowHandle = cx
                .open_window(size(px(width), px(1000.)), |w, cx| {
                    let view = cx.new(|_| Preview(source.clone()));
                    cx.new(|cx| base::Root::new(view, w, cx))
                })
                .unwrap()
                .into();
            for _ in 0..60 {
                cx.update_window(handle, |_, w, cx| w.render_frame(cx))
                    .unwrap();
                cx.run_until_parked();
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            let filename = if case_name == "markdown" {
                name.to_owned()
            } else {
                format!("{case_name}-{name}")
            };
            cx.capture_screenshot(handle)
                .unwrap()
                .save(format!(".local/rich-markdown-qa/{filename}.png"))
                .unwrap();
            cx.update(|cx| cx.quit());
        }
    }
    println!("Rich Markdown frames saved in .local/rich-markdown-qa");
}
