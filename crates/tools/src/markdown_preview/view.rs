use std::collections::{HashMap, HashSet};
use std::sync::{
    mpsc::{channel, Receiver, Sender},
    Arc,
};

use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::helper::{
    load_preview_image_with, parse_markdown, preview_click_dest, Block, ImageFetcher, Inline,
    ListItem, MarkdownDocument, PreviewClickNode, TableAlignment, UreqFetcher,
};
use super::markdown_to_html;

/// Settings JSON `preview_dark`. Unknown / missing → `true`. Editor/HTML are not persisted.
const DEFAULT_PREVIEW_DARK: bool = true;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct MarkdownPreviewOptions {
    preview_dark: bool,
}

impl Default for MarkdownPreviewOptions {
    fn default() -> Self {
        Self {
            preview_dark: DEFAULT_PREVIEW_DARK,
        }
    }
}

impl ToolOptions for MarkdownPreviewOptions {}

const HEADING_SIZES: [f32; 6] = [22.0, 18.0, 16.0, 15.0, 14.0, 13.0];
const LIST_INDENT: f32 = 16.0;

pub struct MarkdownPreviewView {
    editor: String,
    html: String,
    document: MarkdownDocument,
    options: PersistedOptions<MarkdownPreviewOptions>,
    doc_generation: u64,
    images: HashMap<String, CachedImage>,
    image_tx: Sender<ImageLoadResult>,
    image_rx: Receiver<ImageLoadResult>,
    fetcher: Arc<dyn ImageFetcher>,
}

#[derive(Clone)]
pub enum CachedImage {
    Loading { generation: u64 },
    Ready(egui::TextureHandle),
    Failed(String),
}

impl std::fmt::Debug for CachedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Loading { generation } => f
                .debug_struct("Loading")
                .field("generation", generation)
                .finish(),
            Self::Ready(tex) => f
                .debug_struct("Ready")
                .field("name", &tex.name())
                .field("size", &tex.size())
                .finish(),
            Self::Failed(err) => f.debug_tuple("Failed").field(err).finish(),
        }
    }
}

#[allow(dead_code)]
impl CachedImage {
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }
}

pub struct ImageLoadResult {
    pub url: String,
    pub generation: u64,
    pub result: Result<(u32, u32, Vec<u8>), String>,
}

impl MarkdownPreviewView {
    pub fn new() -> Self {
        Self::with_fetcher(Arc::new(UreqFetcher))
    }

    pub fn with_fetcher(fetcher: Arc<dyn ImageFetcher>) -> Self {
        let (image_tx, image_rx) = channel();
        Self {
            editor: String::new(),
            html: String::new(),
            document: MarkdownDocument::default(),
            options: PersistedOptions::new(),
            doc_generation: 0,
            images: HashMap::new(),
            image_tx,
            image_rx,
            fetcher,
        }
    }

    #[allow(dead_code)]
    pub fn images(&self) -> &HashMap<String, CachedImage> {
        &self.images
    }

    #[allow(dead_code)]
    pub fn doc_generation(&self) -> u64 {
        self.doc_generation
    }

    #[allow(dead_code)]
    pub fn image_tx(&self) -> Sender<ImageLoadResult> {
        self.image_tx.clone()
    }

    fn refresh(&mut self) {
        self.doc_generation += 1;
        self.html = markdown_to_html(&self.editor);
        self.document = parse_markdown(&self.editor);
        prune_images(&self.document, &mut self.images);
    }

    pub fn poll_image_results(&mut self, ctx: &egui::Context) {
        let mut repainted = false;
        while let Ok(msg) = self.image_rx.try_recv() {
            if msg.generation != self.doc_generation {
                continue;
            }
            match self.images.get(&msg.url) {
                Some(CachedImage::Loading { generation }) if *generation == msg.generation => {
                    match msg.result {
                        Ok((width, height, rgba)) => {
                            let color = egui::ColorImage::from_rgba_unmultiplied(
                                [width as usize, height as usize],
                                &rgba,
                            );
                            let tex = ctx.load_texture(
                                format!("md-preview-image:{}", msg.url),
                                color,
                                Default::default(),
                            );
                            self.images.insert(msg.url, CachedImage::Ready(tex));
                            if !repainted {
                                ctx.request_repaint();
                                repainted = true;
                            }
                        }
                        Err(err) => {
                            self.images.insert(msg.url, CachedImage::Failed(err));
                            if !repainted {
                                ctx.request_repaint();
                                repainted = true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl Default for MarkdownPreviewView {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Default)]
struct Style {
    strong: bool,
    emphasis: bool,
    strike: bool,
    code: bool,
    size: Option<f32>,
}

struct RenderCtx<'a> {
    images: &'a mut HashMap<String, CachedImage>,
    table_seq: u32,
    dark: bool,
    fetcher: &'a Arc<dyn ImageFetcher>,
    image_tx: &'a Sender<ImageLoadResult>,
    generation: u64,
}

fn styled(text: impl Into<String>, style: Style) -> egui::RichText {
    let mut rt = egui::RichText::new(text.into());
    if style.strong {
        rt = rt.strong();
    }
    if style.emphasis {
        rt = rt.italics();
    }
    if style.strike {
        rt = rt.strikethrough();
    }
    if style.code {
        rt = rt.monospace();
    }
    if let Some(size) = style.size {
        rt = rt.size(size);
    }
    rt
}

fn render_document(ui: &mut egui::Ui, document: &MarkdownDocument, ctx: &mut RenderCtx<'_>) {
    for (index, block) in document.blocks.iter().enumerate() {
        if index > 0 {
            ui.add_space(6.0);
        }
        render_block(ui, block, ctx, 0);
    }
}

fn render_block(ui: &mut egui::Ui, block: &Block, ctx: &mut RenderCtx<'_>, list_depth: u32) {
    match block {
        Block::Heading { level, children } => {
            let size = HEADING_SIZES[(*level as usize).clamp(1, 6) - 1];
            let style = Style {
                strong: true,
                size: Some(size),
                ..Style::default()
            };
            ui.horizontal_wrapped(|ui| render_inlines(ui, children, style, ctx));
        }
        Block::Paragraph { children } => {
            ui.horizontal_wrapped(|ui| render_inlines(ui, children, Style::default(), ctx));
        }
        Block::List {
            ordered,
            start,
            items,
        } => {
            render_list(ui, *ordered, start.unwrap_or(1), items, ctx, list_depth);
        }
        Block::Table {
            alignments,
            header,
            rows,
        } => {
            render_table(ui, alignments, header, rows, ctx);
        }
        Block::CodeBlock { language, content } => {
            render_code_block(ui, language.as_deref(), content, ctx.dark);
        }
        Block::BlockQuote { children } => {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    for child in children {
                        render_block(ui, child, ctx, list_depth);
                    }
                });
            });
        }
        Block::ThematicBreak => {
            ui.separator();
        }
        Block::Html { content } => {
            ui.label(content);
        }
        Block::FootnoteDefinition { label, children } => {
            ui.label(format!("[^{label}]:"));
            for child in children {
                render_block(ui, child, ctx, list_depth);
            }
        }
    }
}

fn render_list(
    ui: &mut egui::Ui,
    ordered: bool,
    start: u64,
    items: &[ListItem],
    ctx: &mut RenderCtx<'_>,
    depth: u32,
) {
    for (index, item) in items.iter().enumerate() {
        ui.horizontal(|ui| {
            if depth > 0 {
                ui.add_space(LIST_INDENT * depth as f32);
            }
            match item.checked {
                Some(checked) => {
                    let mut checked = checked;
                    ui.add_enabled(false, egui::Checkbox::without_text(&mut checked));
                }
                None if ordered => {
                    ui.label(format!("{}.", start + index as u64));
                }
                None => {
                    ui.label("•");
                }
            }
            ui.vertical(|ui| {
                for child in &item.children {
                    render_block(ui, child, ctx, depth + 1);
                }
            });
        });
    }
}

fn render_table(
    ui: &mut egui::Ui,
    alignments: &[TableAlignment],
    header: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
    ctx: &mut RenderCtx<'_>,
) {
    ctx.table_seq += 1;
    let id = ui.id().with("md-table").with(ctx.table_seq);
    let columns = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0))
        .max(alignments.len())
        .max(1);
    egui::Grid::new(id)
        .num_columns(columns)
        .striped(true)
        .min_col_width(48.0)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            if !header.is_empty() {
                let header_style = Style {
                    strong: true,
                    ..Style::default()
                };
                for (index, cell) in header.iter().enumerate() {
                    render_table_cell(ui, cell, header_style, alignment_at(alignments, index), ctx);
                }
                ui.end_row();
            }
            for row in rows {
                for (index, cell) in row.iter().enumerate() {
                    render_table_cell(
                        ui,
                        cell,
                        Style::default(),
                        alignment_at(alignments, index),
                        ctx,
                    );
                }
                ui.end_row();
            }
        });
}

fn alignment_at(alignments: &[TableAlignment], index: usize) -> TableAlignment {
    alignments
        .get(index)
        .copied()
        .unwrap_or(TableAlignment::None)
}

fn render_table_cell(
    ui: &mut egui::Ui,
    cell: &[Inline],
    style: Style,
    alignment: TableAlignment,
    ctx: &mut RenderCtx<'_>,
) {
    let align = match alignment {
        TableAlignment::Right => egui::Align::RIGHT,
        TableAlignment::Center => egui::Align::Center,
        TableAlignment::None | TableAlignment::Left => egui::Align::LEFT,
    };
    ui.with_layout(
        egui::Layout::left_to_right(egui::Align::Center).with_main_align(align),
        |ui| {
            ui.horizontal(|ui| render_inlines(ui, cell, style, ctx));
        },
    );
}

fn render_code_block(ui: &mut egui::Ui, language: Option<&str>, content: &str, dark: bool) {
    ui::code_block(ui, content.trim_end(), language, dark);
}

fn render_inlines(ui: &mut egui::Ui, inlines: &[Inline], style: Style, ctx: &mut RenderCtx<'_>) {
    for inline in inlines {
        match inline {
            Inline::Text(text) => {
                if !text.is_empty() {
                    ui.label(styled(text.clone(), style));
                }
            }
            Inline::Strong(children) => render_inlines(
                ui,
                children,
                Style {
                    strong: true,
                    ..style
                },
                ctx,
            ),
            Inline::Emphasis(children) => render_inlines(
                ui,
                children,
                Style {
                    emphasis: true,
                    ..style
                },
                ctx,
            ),
            Inline::Strikethrough(children) => render_inlines(
                ui,
                children,
                Style {
                    strike: true,
                    ..style
                },
                ctx,
            ),
            Inline::Code(code) => {
                ui.label(styled(
                    code.clone(),
                    Style {
                        code: true,
                        ..style
                    },
                ));
            }
            Inline::Link { dest, children, .. } => render_link(ui, dest, children, style, ctx),
            Inline::Image { dest, alt, .. } => {
                render_image(ui, dest, alt, style, ctx);
            }
            Inline::SoftBreak => {
                ui.label(" ");
            }
            Inline::HardBreak => {
                ui.label("\n");
            }
            Inline::Html(html) => {
                ui.label(styled(html.clone(), style));
            }
            Inline::FootnoteReference(label) => {
                ui.label(styled(format!("[{label}]"), style));
            }
        }
    }
}

fn render_link(
    ui: &mut egui::Ui,
    dest: &str,
    children: &[Inline],
    style: Style,
    ctx: &mut RenderCtx<'_>,
) {
    if children.is_empty() {
        add_hyperlink(ui, dest, dest, style);
        return;
    }
    render_link_inlines(ui, dest, children, style, ctx);
}

fn render_link_inlines(
    ui: &mut egui::Ui,
    dest: &str,
    inlines: &[Inline],
    style: Style,
    ctx: &mut RenderCtx<'_>,
) {
    for inline in inlines {
        match inline {
            Inline::Text(text) => add_hyperlink(ui, dest, text, style),
            Inline::Code(code) => add_hyperlink(
                ui,
                dest,
                code,
                Style {
                    code: true,
                    ..style
                },
            ),
            Inline::Strong(children) => render_link_inlines(
                ui,
                dest,
                children,
                Style {
                    strong: true,
                    ..style
                },
                ctx,
            ),
            Inline::Emphasis(children) => render_link_inlines(
                ui,
                dest,
                children,
                Style {
                    emphasis: true,
                    ..style
                },
                ctx,
            ),
            Inline::Strikethrough(children) => render_link_inlines(
                ui,
                dest,
                children,
                Style {
                    strike: true,
                    ..style
                },
                ctx,
            ),
            Inline::Link { children, .. } => render_link_inlines(ui, dest, children, style, ctx),
            Inline::Image {
                dest: image, alt, ..
            } => {
                let click = preview_click_dest(PreviewClickNode::LinkedImage {
                    loaded: true,
                    link_dest: dest,
                });
                if !show_cached_image(ui, image, ctx, click, style) {
                    let label = if alt.is_empty() {
                        image.as_str()
                    } else {
                        alt.as_str()
                    };
                    let click = preview_click_dest(PreviewClickNode::LinkedImage {
                        loaded: false,
                        link_dest: dest,
                    });
                    add_hyperlink(ui, click.unwrap_or(dest), label, style);
                }
            }
            Inline::SoftBreak => add_hyperlink(ui, dest, " ", style),
            Inline::HardBreak => {
                ui.label("\n");
            }
            Inline::Html(html) => add_hyperlink(ui, dest, html, style),
            Inline::FootnoteReference(label) => {
                add_hyperlink(ui, dest, &format!("[{label}]"), style)
            }
        }
    }
}

fn add_hyperlink(ui: &mut egui::Ui, dest: &str, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    let dest = preview_click_dest(PreviewClickNode::TextLink { dest }).unwrap_or(dest);
    let color = ui.visuals().hyperlink_color;
    ui.add(egui::Hyperlink::from_label_and_url(
        styled(text.to_string(), style).underline().color(color),
        dest.to_string(),
    ));
}

fn open_link_on_click(ui: &mut egui::Ui, response: egui::Response, dest: &str) {
    if dest.is_empty() {
        return;
    }
    if response.clicked_with_open_in_background() {
        ui.open_url(egui::OpenUrl {
            url: dest.to_string(),
            new_tab: true,
        });
    } else if response.clicked() {
        ui.open_url(egui::OpenUrl {
            url: dest.to_string(),
            new_tab: false,
        });
    }
    if response.hovered() {
        ui.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.style().url_in_tooltip {
        response.on_hover_text(dest);
    }
}

fn render_image(ui: &mut egui::Ui, dest: &str, alt: &str, style: Style, ctx: &mut RenderCtx<'_>) {
    let click = preview_click_dest(PreviewClickNode::PlainImage { loaded: true });
    if show_cached_image(ui, dest, ctx, click, style) {
        return;
    }
    let hint = if alt.is_empty() { dest } else { alt };
    let text = if hint.is_empty() {
        "无法加载图片".to_string()
    } else {
        format!("无法加载图片 {hint}")
    };
    ui.label(styled(text, style));
}

fn show_cached_image(
    ui: &mut egui::Ui,
    dest: &str,
    ctx: &mut RenderCtx<'_>,
    click_dest: Option<&str>,
    style: Style,
) -> bool {
    let should_spawn = match ctx.images.get(dest) {
        None => true,
        Some(CachedImage::Loading { generation }) if *generation < ctx.generation => true,
        _ => false,
    };

    if should_spawn {
        ctx.images.insert(
            dest.to_string(),
            CachedImage::Loading {
                generation: ctx.generation,
            },
        );
        let tx = ctx.image_tx.clone();
        let url = dest.to_string();
        let generation = ctx.generation;
        let fetcher = Arc::clone(ctx.fetcher);
        let egui_ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            let res = load_preview_image_with(&url, Some(&*fetcher)).map_err(|e| e.to_string());
            let _ = tx.send(ImageLoadResult {
                url,
                generation,
                result: res,
            });
            egui_ctx.request_repaint();
        });
    }

    match ctx.images.get(dest) {
        Some(CachedImage::Ready(tex)) => {
            let size = tex.size_vec2();
            let mut image = egui::Image::new(tex)
                .fit_to_exact_size(size)
                .maintain_aspect_ratio(true);
            if click_dest.is_some() {
                image = image.sense(egui::Sense::click());
            }
            let response = ui.add(image);
            if let Some(url) = click_dest {
                open_link_on_click(ui, response, url);
            }
            true
        }
        Some(CachedImage::Loading { .. }) => {
            let response = ui
                .horizontal(|ui| {
                    ui.spinner();
                    ui.label(styled(format!("加载图片中: {dest}..."), style));
                })
                .response;
            if let Some(url) = click_dest {
                open_link_on_click(ui, response, url);
            }
            true
        }
        Some(CachedImage::Failed(_)) => false,
        None => false,
    }
}

fn prune_images(document: &MarkdownDocument, cache: &mut HashMap<String, CachedImage>) {
    let mut used = HashSet::new();
    collect_image_dests(&document.blocks, &mut used);
    cache.retain(|dest, _| used.contains(dest));
}

fn collect_image_dests(blocks: &[Block], out: &mut HashSet<String>) {
    for block in blocks {
        match block {
            Block::Heading { children, .. } | Block::Paragraph { children } => {
                collect_inline_images(children, out);
            }
            Block::List { items, .. } => {
                for item in items {
                    collect_image_dests(&item.children, out);
                }
            }
            Block::Table { header, rows, .. } => {
                for cell in header.iter().chain(rows.iter().flatten()) {
                    collect_inline_images(cell, out);
                }
            }
            Block::BlockQuote { children } | Block::FootnoteDefinition { children, .. } => {
                collect_image_dests(children, out);
            }
            Block::CodeBlock { .. } | Block::ThematicBreak | Block::Html { .. } => {}
        }
    }
}

fn collect_inline_images(inlines: &[Inline], out: &mut HashSet<String>) {
    for inline in inlines {
        match inline {
            Inline::Image { dest, .. } => {
                out.insert(dest.clone());
            }
            Inline::Strong(children)
            | Inline::Emphasis(children)
            | Inline::Strikethrough(children)
            | Inline::Link { children, .. } => collect_inline_images(children, out),
            Inline::Text(_)
            | Inline::Code(_)
            | Inline::SoftBreak
            | Inline::HardBreak
            | Inline::Html(_)
            | Inline::FootnoteReference(_) => {}
        }
    }
}

impl ToolView for MarkdownPreviewView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        self.poll_image_results(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            self.options.update(|opts| {
                if ui::toggle(ui, opts.preview_dark, "深色").clicked() {
                    opts.preview_dark = true;
                }
                if ui::toggle(ui, !opts.preview_dark, "浅色").clicked() {
                    opts.preview_dark = false;
                }
            });
        });
        let spacing = 12.0;
        let total = ui.available_size();
        let w = ((total.x - spacing) / 2.0).max(80.0);
        ui.horizontal(|ui| {
            ui.set_min_height(total.y);
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                if ui::labeled_code(
                    ui,
                    ui::LABEL_INPUT,
                    "md-editor",
                    &mut self.editor,
                    "Markdown",
                    true,
                ) {
                    self.refresh();
                }
            });
            ui.add_space(spacing);
            let preview_dark = self.options.preview_dark;
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                ui.vertical(|ui| {
                    ui.label("预览");
                    let html_reserve = 120.0;
                    let preview_h = (ui.available_height() - html_reserve).max(80.0);
                    ui.allocate_ui(egui::vec2(ui.available_width(), preview_h), |ui| {
                        let fill = if preview_dark {
                            egui::Color32::from_rgb(0x1e, 0x1e, 0x1e)
                        } else {
                            egui::Color32::from_rgb(0xf7, 0xf7, 0xf7)
                        };
                        let text = if preview_dark {
                            egui::Color32::from_rgb(0xe8, 0xe8, 0xe8)
                        } else {
                            egui::Color32::from_rgb(0x22, 0x22, 0x22)
                        };
                        let link = if preview_dark {
                            egui::Color32::from_rgb(0x6e, 0xb6, 0xff)
                        } else {
                            egui::Color32::from_rgb(0x0b, 0x57, 0xd0)
                        };
                        egui::Frame::new()
                            .fill(fill)
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_min_size(ui.available_size());
                                ui.style_mut().visuals.override_text_color = Some(text);
                                ui.style_mut().visuals.hyperlink_color = link;
                                egui::ScrollArea::both()
                                    .id_salt("md-preview-scroll")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        let mut ctx = RenderCtx {
                                            images: &mut self.images,
                                            table_seq: 0,
                                            dark: preview_dark,
                                            fetcher: &self.fetcher,
                                            image_tx: &self.image_tx,
                                            generation: self.doc_generation,
                                        };
                                        render_document(ui, &self.document, &mut ctx);
                                    });
                            });
                    });
                    ui::labeled_code(ui, "HTML", "md-html", &mut self.html, "HTML", false);
                });
            });
        });
    }

    fn on_data_received(&mut self, payload: &str) {
        self.editor = payload.to_string();
        self.refresh();
    }

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn dirty_options_emit_preview_dark_only() {
        let mut view = MarkdownPreviewView::new();
        assert!(view.take_dirty_options().is_none());
        view.editor = "# secret".into();
        view.html = "<h1>secret</h1>".into();
        assert!(view.options.update(|opts| {
            opts.preview_dark = false;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(value, serde_json::json!({ "preview_dark": false }));
        assert!(!value.to_string().contains("secret"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_light_preview_then_html_still_follows_editor() {
        let mut view = MarkdownPreviewView::new();
        view.restore_options(&serde_json::json!({ "preview_dark": false }));
        assert!(view.take_dirty_options().is_none());
        assert!(!view.options.preview_dark);
        view.on_data_received("[pic](https://example.com/a.png)");
        assert!(!view.options.preview_dark);
        assert!(
            view.html.contains("https://example.com/a.png"),
            "{}",
            view.html
        );
        assert!(view.document.blocks.iter().any(|block| matches!(
            block,
            Block::Paragraph { children } if children.iter().any(|inline| {
                matches!(inline, Inline::Link { dest, .. } if dest == "https://example.com/a.png")
            })
        )));
    }

    #[test]
    fn missing_or_invalid_preview_dark_defaults_true() {
        let mut view = MarkdownPreviewView::new();
        view.options.update(|opts| {
            opts.preview_dark = false;
        });
        view.restore_options(&serde_json::json!({ "preview_dark": "light" }));
        assert!(view.take_dirty_options().is_none());
        assert!(view.options.preview_dark);

        view.options.update(|opts| {
            opts.preview_dark = false;
        });
        view.restore_options(&serde_json::json!({}));
        assert!(view.take_dirty_options().is_none());
        assert!(view.options.preview_dark);
    }

    fn test_png_bytes() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([12, 34, 56, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        cursor.into_inner()
    }

    struct MockFetcher {
        responses: HashMap<String, Result<Vec<u8>, String>>,
    }

    impl ImageFetcher for MockFetcher {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
            match self.responses.get(url) {
                Some(Ok(bytes)) => Ok(bytes.clone()),
                Some(Err(err)) => Err(err.clone()),
                None => Err(format!("unexpected url: {url}")),
            }
        }
    }

    fn run_frame(view: &mut MarkdownPreviewView, ctx: &egui::Context) {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            view.ui(ui);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn test_async_image_loader_transitions_to_ready() {
        let url = "https://example.com/ok.png";
        let fetcher = Arc::new(MockFetcher {
            responses: HashMap::from([(url.to_string(), Ok(test_png_bytes()))]),
        });
        let mut view = MarkdownPreviewView::with_fetcher(fetcher);
        view.on_data_received(&format!("![ok]({url})"));

        let ctx = egui::Context::default();

        // Frame 1: triggers background load; image becomes Loading
        run_frame(&mut view, &ctx);
        assert!(view.images().contains_key(url));
        assert!(view.images()[url].is_loading());

        // Wait for background worker to complete
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            view.poll_image_results(&ctx);
            if view.images()[url].is_ready() {
                break;
            }
        }

        // Frame 2: should be Ready with valid texture
        assert!(
            view.images()[url].is_ready(),
            "Image status should transition to Ready"
        );

        // Run another frame, ensuring it renders without panic or re-triggering load
        run_frame(&mut view, &ctx);
        assert!(view.images()[url].is_ready());
    }

    #[test]
    fn test_async_image_loader_transitions_to_failed() {
        let url = "https://example.com/fail.png";
        let fetcher = Arc::new(MockFetcher {
            responses: HashMap::from([(url.to_string(), Err("404 Not Found".to_string()))]),
        });
        let mut view = MarkdownPreviewView::with_fetcher(fetcher);
        view.on_data_received(&format!("![fail]({url})"));

        let ctx = egui::Context::default();

        // Frame 1: triggers load; image becomes Loading
        run_frame(&mut view, &ctx);
        assert!(view.images().contains_key(url));
        assert!(view.images()[url].is_loading());

        // Wait for background worker
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            view.poll_image_results(&ctx);
            if view.images()[url].is_failed() {
                break;
            }
        }

        assert!(
            view.images()[url].is_failed(),
            "Image status should transition to Failed"
        );
        match &view.images()[url] {
            CachedImage::Failed(err) => assert_eq!(err, "无法读取图片"),
            _ => panic!("Expected Failed status"),
        }
    }

    #[test]
    fn test_stale_image_results_ignored_when_generation_advances() {
        let url = "https://example.com/stale.png";
        let mut view = MarkdownPreviewView::new();
        view.on_data_received(&format!("![stale]({url})"));
        let gen0 = view.doc_generation();

        let ctx = egui::Context::default();

        // Simulate document edit/change advancing generation
        view.on_data_received("# Edited content without image");
        let gen1 = view.doc_generation();
        assert!(gen1 > gen0);

        // A stale result from gen0 arrives via channel
        let tx = view.image_tx();
        tx.send(ImageLoadResult {
            url: url.to_string(),
            generation: gen0,
            result: Ok((1, 1, vec![255, 255, 255, 255])),
        })
        .unwrap();

        view.poll_image_results(&ctx);

        // Stale result should NOT be inserted into images
        assert!(!view.images().contains_key(url));
    }

    #[test]
    fn test_prune_images_removes_unreferenced_images() {
        let url_a = "https://example.com/a.png";
        let url_b = "https://example.com/b.png";
        let fetcher = Arc::new(MockFetcher {
            responses: HashMap::from([
                (url_a.to_string(), Ok(test_png_bytes())),
                (url_b.to_string(), Ok(test_png_bytes())),
            ]),
        });
        let mut view = MarkdownPreviewView::with_fetcher(fetcher);
        view.on_data_received(&format!("![a]({url_a})"));

        let ctx = egui::Context::default();
        run_frame(&mut view, &ctx);
        assert!(view.images().contains_key(url_a));

        // Switch to document referencing only b
        view.on_data_received(&format!("![b]({url_b})"));
        assert!(!view.images().contains_key(url_a));
    }

    struct CountingFetcher {
        call_count: std::sync::atomic::AtomicUsize,
        response: Result<Vec<u8>, String>,
    }

    impl ImageFetcher for CountingFetcher {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, String> {
            self.call_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.response.clone()
        }
    }

    #[test]
    fn test_duplicate_requests_not_spawned_while_loading() {
        let fetcher = Arc::new(CountingFetcher {
            call_count: std::sync::atomic::AtomicUsize::new(0),
            response: Ok(test_png_bytes()),
        });
        let mut view = MarkdownPreviewView::with_fetcher(fetcher.clone());
        view.on_data_received("![pic](https://example.com/pic.png)");

        let ctx = egui::Context::default();
        run_frame(&mut view, &ctx);
        assert_eq!(
            fetcher.call_count.load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // Subsequent frames before result is polled should NOT spawn new fetches
        run_frame(&mut view, &ctx);
        run_frame(&mut view, &ctx);
        assert_eq!(
            fetcher.call_count.load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // Wait for background worker
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            view.poll_image_results(&ctx);
            if view.images()["https://example.com/pic.png"].is_ready() {
                break;
            }
        }
        assert!(view.images()["https://example.com/pic.png"].is_ready());

        // Further frames after Ready should NOT spawn new fetches
        run_frame(&mut view, &ctx);
        assert_eq!(
            fetcher.call_count.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[test]
    fn test_stale_result_ignored_when_image_still_in_doc_but_generation_advanced() {
        let url = "https://example.com/keep.png";
        let mut view = MarkdownPreviewView::new();
        view.on_data_received(&format!("![keep]({url})"));
        let gen0 = view.doc_generation();

        let ctx = egui::Context::default();
        run_frame(&mut view, &ctx);
        assert!(view.images()[url].is_loading());

        // Advance document generation (e.g. text edit while image is still in doc)
        view.on_data_received(&format!("Updated text\n\n![keep]({url})"));
        let gen1 = view.doc_generation();
        assert_eq!(gen1, gen0 + 1);

        // Old worker sends result with gen0
        let tx = view.image_tx();
        tx.send(ImageLoadResult {
            url: url.to_string(),
            generation: gen0,
            result: Ok((1, 1, vec![1, 2, 3, 255])),
        })
        .unwrap();

        view.poll_image_results(&ctx);

        // Result with gen0 was discarded! Image should still be Loading from gen0
        assert!(matches!(
            view.images()[url],
            CachedImage::Loading { generation } if generation == gen0
        ));

        // Run frame for gen1: updates image to Loading with gen1
        run_frame(&mut view, &ctx);
        assert!(matches!(
            view.images()[url],
            CachedImage::Loading { generation } if generation == gen1
        ));

        // Now send gen1 result and poll
        tx.send(ImageLoadResult {
            url: url.to_string(),
            generation: gen1,
            result: Ok((1, 1, vec![1, 2, 3, 255])),
        })
        .unwrap();

        view.poll_image_results(&ctx);
        assert!(view.images()[url].is_ready());
    }

    fn collect_shapes_recursive<'a>(
        shapes: &'a [egui::epaint::ClippedShape],
        out: &mut Vec<&'a egui::Shape>,
    ) {
        for clipped in shapes {
            collect_shape(&clipped.shape, out);
        }
    }

    fn collect_shape<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
        match shape {
            egui::Shape::Vec(children) => {
                for child in children {
                    collect_shape(child, out);
                }
            }
            other => out.push(other),
        }
    }

    fn run_frame_with_input(
        view: &mut MarkdownPreviewView,
        ctx: &egui::Context,
        input: egui::RawInput,
    ) -> egui::FullOutput {
        let mut output = ctx.run_ui(input, |ui| {
            view.ui(ui);
        });
        output.textures_delta.clear();
        output
    }

    fn preview_raw_input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 700.0),
            )),
            events,
            ..Default::default()
        }
    }

    fn find_code_text_shape<'a>(
        shapes: &[&'a egui::Shape],
        expected_text: &str,
    ) -> Option<&'a egui::epaint::TextShape> {
        shapes.iter().find_map(|shape| match shape {
            egui::Shape::Text(text) if text.galley.text() == expected_text => Some(text),
            _ => None,
        })
    }

    fn enclosing_code_frame<'a>(
        shapes: &[&'a egui::Shape],
        text_rect: egui::Rect,
    ) -> Option<&'a egui::epaint::RectShape> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                egui::Shape::Rect(rect)
                    if rect.fill != egui::Color32::TRANSPARENT
                        && rect.rect.contains_rect(text_rect) =>
                {
                    Some(rect)
                }
                _ => None,
            })
            .min_by(|a, b| a.rect.area().total_cmp(&b.rect.area()))
    }

    fn luminance(color: egui::Color32) -> f32 {
        0.299 * color.r() as f32 + 0.587 * color.g() as f32 + 0.114 * color.b() as f32
    }

    fn copied_text(out: &egui::FullOutput) -> Option<String> {
        out.platform_output
            .commands
            .iter()
            .find_map(|cmd| match cmd {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
    }

    fn assert_code_block_selectable_and_copyable(markdown: &str, expected_code: &str, dark: bool) {
        let ctx = egui::Context::default();
        // Match host/src/theme.rs where global selectable_labels is disabled.
        ctx.global_style_mut(|s| s.interaction.selectable_labels = false);
        ctx.set_visuals(if dark {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        });

        let mut view = MarkdownPreviewView::new();
        view.restore_options(&serde_json::json!({ "preview_dark": dark }));
        view.on_data_received(markdown);

        let out1 = run_frame_with_input(&mut view, &ctx, preview_raw_input(vec![]));
        let mut shapes = Vec::new();
        collect_shapes_recursive(&out1.shapes, &mut shapes);

        let text_shape = find_code_text_shape(&shapes, expected_code).unwrap_or_else(|| {
            panic!("expected single LayoutJob text shape for code block: {expected_code:?}")
        });
        let text_rect = text_shape.galley.rect.translate(text_shape.pos.to_vec2());
        let start = egui::pos2(text_rect.min.x + 1.0, text_rect.center().y);
        let end = egui::pos2(text_rect.max.x - 1.0, text_rect.center().y);

        // Drag across the code block text to select it, then trigger Copy.
        let _ = run_frame_with_input(
            &mut view,
            &ctx,
            preview_raw_input(vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
                egui::Event::PointerMoved(end),
                egui::Event::PointerButton {
                    pos: end,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::default(),
                },
            ]),
        );

        let out3 =
            run_frame_with_input(&mut view, &ctx, preview_raw_input(vec![egui::Event::Copy]));
        let copied = copied_text(&out3)
            .unwrap_or_else(|| panic!("expected CopyText for code block {expected_code:?}"));
        assert!(
            !copied.is_empty() && expected_code.contains(&copied),
            "copied={copied:?} should come from {expected_code:?}"
        );
    }

    #[test]
    fn code_block_adapts_background_border_and_syntax_colors_to_preview_theme() {
        let code = r#"{"name": "DevToys", "count": 42}"#;
        let markdown = format!("```json\n{code}\n```");

        // Dark preview inside a LIGHT host theme: must stay dark (no #fbfbfb leak).
        let ctx_dark = egui::Context::default();
        ctx_dark.set_visuals(egui::Visuals::light());
        let mut dark_view = MarkdownPreviewView::new();
        dark_view.restore_options(&serde_json::json!({ "preview_dark": true }));
        dark_view.on_data_received(&markdown);
        let out_dark = run_frame_with_input(&mut dark_view, &ctx_dark, preview_raw_input(vec![]));
        let mut dark_shapes = Vec::new();
        collect_shapes_recursive(&out_dark.shapes, &mut dark_shapes);

        let dark_text = find_code_text_shape(&dark_shapes, code)
            .expect("dark preview code block should render as a single LayoutJob");
        assert_eq!(
            dark_text.override_text_color, None,
            "code block text must not be overwritten by preview override_text_color"
        );
        let dark_colors: HashSet<_> = dark_text
            .galley
            .job
            .sections
            .iter()
            .map(|s| s.format.color)
            .collect();
        assert!(
            dark_colors.len() > 1,
            "dark JSON code block should have multiple highlight colors"
        );
        let dark_frame = enclosing_code_frame(
            &dark_shapes,
            dark_text.galley.rect.translate(dark_text.pos.to_vec2()),
        )
        .expect("dark code block should have enclosing frame");
        assert!(
            luminance(dark_frame.fill) < 80.0,
            "dark preview code block must use a dark fill, got {:?}",
            dark_frame.fill
        );
        assert!(
            dark_frame.stroke.width > 0.0,
            "dark preview code block should render an adaptive border"
        );

        // Light preview inside a DARK host theme: must stay light with light syntax colors.
        let ctx_light = egui::Context::default();
        ctx_light.set_visuals(egui::Visuals::dark());
        let mut light_view = MarkdownPreviewView::new();
        light_view.restore_options(&serde_json::json!({ "preview_dark": false }));
        light_view.on_data_received(&markdown);
        let out_light =
            run_frame_with_input(&mut light_view, &ctx_light, preview_raw_input(vec![]));
        let mut light_shapes = Vec::new();
        collect_shapes_recursive(&out_light.shapes, &mut light_shapes);

        let light_text = find_code_text_shape(&light_shapes, code)
            .expect("light preview code block should render as a single LayoutJob");
        assert_eq!(
            light_text.override_text_color, None,
            "code block text must not be overwritten by preview override_text_color"
        );
        let light_colors: HashSet<_> = light_text
            .galley
            .job
            .sections
            .iter()
            .map(|s| s.format.color)
            .collect();
        assert!(
            light_colors.len() > 1,
            "light JSON code block should have multiple highlight colors"
        );
        let light_frame = enclosing_code_frame(
            &light_shapes,
            light_text.galley.rect.translate(light_text.pos.to_vec2()),
        )
        .expect("light code block should have enclosing frame");
        assert!(
            luminance(light_frame.fill) > 180.0,
            "light preview code block must use a light fill, got {:?}",
            light_frame.fill
        );
        assert!(
            light_frame.stroke.width > 0.0,
            "light preview code block should render an adaptive border"
        );
        assert_ne!(
            dark_colors, light_colors,
            "dark and light preview code blocks should use distinct syntax themes"
        );
    }

    #[test]
    fn code_blocks_with_and_without_language_are_selectable_and_copyable() {
        let json_code = r#"{"msg": "hello"}"#;
        let plain_code = "plain_unlabeled_code_snippet";

        assert_code_block_selectable_and_copyable(
            &format!("```json\n{json_code}\n```"),
            json_code,
            true,
        );
        assert_code_block_selectable_and_copyable(
            &format!("```json\n{json_code}\n```"),
            json_code,
            false,
        );
        assert_code_block_selectable_and_copyable(
            &format!("```\n{plain_code}\n```"),
            plain_code,
            true,
        );
        assert_code_block_selectable_and_copyable(
            &format!("```\n{plain_code}\n```"),
            plain_code,
            false,
        );

        // Unlabeled and empty code blocks also adapt their fill/text contrast without panicking.
        let ctx = egui::Context::default();
        ctx.set_visuals(egui::Visuals::light());
        let mut view = MarkdownPreviewView::new();
        view.restore_options(&serde_json::json!({ "preview_dark": true }));
        view.on_data_received(&format!("```\n{plain_code}\n```\n\n```json\n```"));
        let out = run_frame_with_input(&mut view, &ctx, preview_raw_input(vec![]));
        let mut shapes = Vec::new();
        collect_shapes_recursive(&out.shapes, &mut shapes);
        let plain_text = find_code_text_shape(&shapes, plain_code)
            .expect("unlabeled code block should render as LayoutJob");
        let plain_frame = enclosing_code_frame(
            &shapes,
            plain_text.galley.rect.translate(plain_text.pos.to_vec2()),
        )
        .expect("unlabeled dark code block should have enclosing frame");
        assert!(
            luminance(plain_frame.fill) < 80.0,
            "unlabeled dark preview code block must use dark fill even in light host"
        );
        assert!(
            luminance(plain_text.galley.job.sections[0].format.color) > 180.0,
            "unlabeled dark preview code block must use bright fallback text"
        );
    }
}
