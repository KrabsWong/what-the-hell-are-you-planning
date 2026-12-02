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

struct TypstEnv {
    library: typst::utils::LazyHash<typst::Library>,
    fonts: typst_kit::fonts::FontStore,
}

static TYPST_ENV: LazyLock<TypstEnv> = LazyLock::new(|| {
    use typst::LibraryExt;
    let mut fonts = typst_kit::fonts::FontStore::new();
    fonts.extend(typst_kit::fonts::embedded());
    fonts.extend(typst_kit::fonts::system());
    TypstEnv {
        library: typst::utils::LazyHash::new(typst::Library::default()),
        fonts,
    }
});

struct MathWorld {
    source: typst::syntax::Source,
}

impl MathWorld {
    fn new(markup: String) -> Self {
        Self {
            source: typst::syntax::Source::detached(markup),
        }
    }
}

impl typst::World for MathWorld {
    fn library(&self) -> &typst::utils::LazyHash<typst::Library> {
        &TYPST_ENV.library
    }

    fn book(&self) -> &typst::utils::LazyHash<typst::text::FontBook> {
        TYPST_ENV.fonts.book()
    }

    fn main(&self) -> typst::syntax::FileId {
        self.source.id()
    }

    fn source(&self, id: typst::syntax::FileId) -> typst::diag::FileResult<typst::syntax::Source> {
        if id == self.source.id() {
            Ok(self.source.clone())
        } else {
            Err(typst::diag::FileError::NotFound(
                id.vpath().get_without_slash().into(),
            ))
        }
    }

    fn file(
        &self,
        id: typst::syntax::FileId,
    ) -> typst::diag::FileResult<typst::foundations::Bytes> {
        Err(typst::diag::FileError::NotFound(
            id.vpath().get_without_slash().into(),
        ))
    }

    fn font(&self, index: usize) -> Option<typst::text::Font> {
        TYPST_ENV.fonts.font(index)
    }

    fn today(&self, _offset: Option<typst::foundations::Duration>) -> Option<typst::foundations::Datetime> {
        None
    }
}

fn compile_typst_svg(typst_math: &str, display: bool, hex_color: &str) -> Result<String, String> {
    let math_expr = if display {
        format!("$ {typst_math} $")
    } else {
        format!("${typst_math}$")
    };
    let markup = format!(
        "#set page(width: auto, height: auto, margin: (top: 2pt, bottom: 3.5pt, left: 1pt, right: 1pt), fill: none)\n\
         #set text(size: 11.5pt, fill: rgb(\"{hex_color}\"), font: (\"New Computer Modern\", \"PingFang SC\", \"Hiragino Sans GB\", \"Arial Unicode MS\"))\n\
         #let textmath(it) = text(it)\n\
         #let mitexdisplay(it) = math.display(it)\n\
         #let mitexinline(it) = math.inline(it)\n\
         #let mitexsqrt(..args) = {{\n\
           let pos = args.pos()\n\
           if pos.len() == 1 {{ math.sqrt(pos.at(0)) }} else {{ math.root(pos.at(0), pos.at(1)) }}\n\
         }}\n\
         #let mitexoverbrace(body) = math.overbrace(body)\n\
         #let mitexunderbrace(body) = math.underbrace(body)\n\
         #let mitexcolor(c, body) = text(fill: c, body)\n\
         #let zws = \"\"\n\
         {math_expr}\n"
    );
    let world = MathWorld::new(markup);
    let doc: typst_layout::PagedDocument = typst::compile(&world)
        .output
        .map_err(|errors| {
            errors
                .iter()
                .map(|e| e.message.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        })?;
    let page = doc
        .pages()
        .first()
        .ok_or_else(|| "Typst produced no pages".to_string())?;
    Ok(typst_svg::svg(page, &typst_svg::SvgOptions::default()))
}

fn render_latex_pair(source: &str, display: bool) -> Result<(String, String, f32), String> {
    let typst_math = mitex::convert_math(source, None).map_err(|e| e.to_string())?;
    let light = compile_typst_svg(&typst_math, display, "#111111")?;
    let dark = compile_typst_svg(&typst_math, display, "#ebebeb")?;
    // Typst renders tight SVG with margin 1pt; estimate baseline near bottom for inline math.
    Ok((light, dark, 0.))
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
        render_latex_pair(source, display)?
    };
    let tree =
        usvg::Tree::from_str(&light, &usvg::Options::default()).map_err(|e| e.to_string())?;
    let size = tree.size();
    if size.width() > 8192. || size.height() > 8192. || size.width() * size.height() > 16_000_000. {
        return Err("This diagram or formula is too large to preview.".into());
    }
    let baseline = if !diagram && !display {
        // Align Typst inline math baseline with surrounding text, accounting for the
        // 3.5pt (~4.7px) bottom page margin and typical subscript/descender depth.
        (size.height() - 5.0).max(size.height() * 0.68)
    } else {
        baseline
    };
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
        for formula in [
            r"\text{美股: TTM} = Q_1 + Q_2 + Q_3 + Q_4",
            r"\text{A/H: TTM} = L + FY - P",
            r"\text{A/H：TTM} = L + FY - P",
            r"\text{只有半年报: TTM} = H1 + FY - H1_{\text{prior}}",
            r"EV = MCAP + \text{有息负债} + \text{少数股东权益} + \text{优先股} - \text{现金} - \text{短期投资}",
        ] {
            let graphic = prepare(formula, false, true).expect("formula should render");
            let light = std::str::from_utf8(&graphic.light.bytes).unwrap();
            let dark = std::str::from_utf8(&graphic.dark.bytes).unwrap();
            assert!(light.contains("<svg"), "expected svg in {light}");
            assert!(dark.contains("<svg"), "expected svg in {dark}");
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
