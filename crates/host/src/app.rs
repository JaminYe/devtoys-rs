use std::collections::HashMap;
use std::sync::Arc;

use devtoys_api::{GroupId, ThemePreference, ToolMetadata, SETTINGS_ID};
use devtoys_core::{
    AppState, CoreError, DetectionCoordinator, DetectionEngine, Recommendation, SearchOutcome,
    SettingsStore,
};
use devtoys_tools::{ToolCatalog, ToolHandle};
use egui::{vec2, Align, CornerRadius, Frame, Layout, Margin, Stroke, Vec2};

use crate::theme::{self, Icon, Palette, SIDEBAR_WIDTH};
use crate::widgets;

#[derive(Clone, PartialEq, Eq)]
enum Page {
    AllTools,
    Favorites,
    Group(GroupId),
    Tool(String),
    Settings,
}

pub struct Workspace {
    state: AppState,
    coordinator: DetectionCoordinator,
    page: Page,
    search: String,
    sessions: HashMap<String, ToolHandle>,
    recommendations: Vec<Recommendation>,
    palette: Palette,
    applied_dark: Option<bool>,
    settings_error: Option<String>,
    catalog: ToolCatalog,
    updater: crate::updater::UpdateManager,
}

impl Workspace {
    pub fn new(on_repaint: crate::updater::RepaintCallback) -> Self {
        Self::with_updater(crate::updater::UpdateManager::new(Some(on_repaint)))
    }

    fn with_updater(updater: crate::updater::UpdateManager) -> Self {
        let catalog = ToolCatalog::default();
        let tools = catalog.all_metadata();
        let mut detectors = devtoys_core::all_detectors();
        detectors.extend(catalog.all_detectors());
        let engine = Arc::new(DetectionEngine::new(detectors, &tools));
        let state = AppState::bootstrap(tools, SettingsStore::user());
        let coordinator = DetectionCoordinator::system(engine);
        Self {
            state,
            coordinator,
            page: Page::AllTools,
            search: String::new(),
            sessions: HashMap::new(),
            recommendations: Vec::new(),
            palette: Palette::dark(),
            applied_dark: None,
            settings_error: None,
            catalog,
            updater,
        }
    }

    fn system_dark(ctx: &egui::Context) -> bool {
        match ctx.system_theme() {
            Some(egui::Theme::Light) => false,
            Some(egui::Theme::Dark) => true,
            None => true,
        }
    }

    fn desired_dark(&self, ctx: &egui::Context) -> bool {
        match self.state.settings().theme {
            ThemePreference::Light => false,
            ThemePreference::Dark => true,
            ThemePreference::System => Self::system_dark(ctx),
        }
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let dark = self.desired_dark(ctx);
        if self.applied_dark == Some(dark) {
            return;
        }
        self.palette = if dark {
            Palette::dark()
        } else {
            Palette::light()
        };
        theme::apply(ctx, &self.palette);
        self.applied_dark = Some(dark);
    }

    fn tick_detect(&mut self, ctx: &egui::Context) {
        let enabled = self.state.settings().smart_detection_enabled;
        let active = match &self.page {
            Page::Tool(id) => Some(id.as_str()),
            _ => None,
        };
        if let Some(hits) = self.coordinator.poll(active, enabled) {
            if self.recommendations != hits {
                self.recommendations = hits.to_vec();
                ctx.request_repaint();
            }
        } else if !self.recommendations.is_empty() {
            self.recommendations.clear();
            ctx.request_repaint();
        }
        if let Some(delay) = self.coordinator.next_poll_after() {
            ctx.request_repaint_after(delay);
        }
    }

    fn tool_by_id(&self, id: &str) -> Option<&ToolMetadata> {
        self.state.registry().get(id)
    }

    fn is_recommended(&self, id: &str) -> bool {
        self.recommendations.iter().any(|item| item.tool_id == id)
    }

    fn navigate_to_tool(&mut self, id: &str) {
        // Ordinary navigation resumes the session. Only a deliberate banner
        // click can replace its input with a new clipboard suggestion.
        let hit = if self.sessions.contains_key(id) {
            None
        } else {
            self.recommendations
                .iter()
                .find(|item| item.tool_id == id)
                .cloned()
        };
        self.open_tool(id, hit);
    }

    fn page_is_tool(&self, id: &str) -> bool {
        matches!(&self.page, Page::Tool(open) if open == id)
    }

    fn page_is_group(&self, group: GroupId) -> bool {
        match &self.page {
            Page::Group(open) => *open == group,
            Page::Tool(id) => self.tool_by_id(id).is_some_and(|tool| tool.group == group),
            _ => false,
        }
    }

    fn go(&mut self, page: Page) {
        self.page = page;
    }

    fn open_tool(&mut self, id: &str, hit: Option<Recommendation>) {
        if id == SETTINGS_ID {
            self.go(Page::Settings);
            return;
        }

        let _ = self.state.open_tool(id);
        self.page = Page::Tool(id.to_string());

        self.ensure_session(id);

        if let Some(hit) = hit {
            if self.state.settings().paste_enabled() {
                if let Some(handle) = self.sessions.get_mut(id) {
                    let clipboard = self.coordinator.last_clipboard();
                    handle.on_detected_data(&hit.paste_payload(clipboard));
                }
            }
        }
    }

    fn apply_setting(&mut self, result: Result<(), CoreError>) {
        match result {
            Ok(()) => self.settings_error = None,
            Err(e) => self.settings_error = Some(e.to_string()),
        }
    }

    fn ensure_session(&mut self, id: &str) {
        if self.sessions.contains_key(id) {
            return;
        }
        let Some(mut handle) = self.catalog.open_view(id) else {
            return;
        };
        if let Some(value) = self.state.settings().tool_options(id) {
            handle.restore_options(value);
        }
        self.sessions.insert(id.to_string(), handle);
    }

    fn persist_session_options(&mut self, id: &str) {
        let Some(handle) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(value) = handle.take_dirty_options() else {
            return;
        };
        let result = self.state.set_tool_options(id.to_string(), value);
        self.apply_setting(result);
    }

    fn render_settings_error(&self, ui: &mut egui::Ui, palette: Palette) {
        if let Some(msg) = &self.settings_error {
            ui.colored_label(
                palette.danger,
                format!("设置保存失败，本次更改未写入磁盘：{msg}"),
            );
        }
    }

    fn group_icon(group: GroupId) -> Icon {
        match group {
            GroupId::Converters => Icon::Replace,
            GroupId::EncodersDecoders => Icon::SquareTerminal,
            GroupId::Formatters => Icon::CaseSensitive,
            GroupId::Generators => Icon::Plus,
            GroupId::Graphic => Icon::Palette,
            GroupId::Testers => Icon::Inspector,
            GroupId::Text => Icon::ALargeSmall,
        }
    }

    fn show_sidebar(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        let panel = egui::Panel::left("sidebar")
            .resizable(false)
            .default_size(SIDEBAR_WIDTH)
            .show_separator_line(false)
            .frame(Frame::new().fill(palette.panel).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 14,
                bottom: 10,
            }));
        panel.show(ui, |ui| {
            ui.horizontal(|ui| {
                let (badge, _) = ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(badge, CornerRadius::same(8), palette.accent);
                theme::paint_icon(ui, Icon::SquareTerminal, badge, 16.0, palette.on_accent);
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("DevToys")
                        .font(theme::semibold(17.0))
                        .color(palette.text),
                );
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("键入以搜索工具...")
                        .desired_width(f32::INFINITY),
                );
            });
            ui.add_space(8.0);

            egui::ScrollArea::vertical()
                .id_salt("sidebar-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.sidebar_nav(ui);
                });

            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                if widgets::nav_row(
                    ui,
                    &palette,
                    Icon::Settings,
                    "设置",
                    self.page == Page::Settings,
                    4.0,
                )
                .clicked()
                {
                    self.go(Page::Settings);
                }
            });
        });
    }

    fn sidebar_nav(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        match self.state.registry().search(&self.search) {
            SearchOutcome::Empty => {
                widgets::nav_row(ui, &palette, Icon::Search, "未找到相关工具", false, 4.0);
                return;
            }
            SearchOutcome::Hits(hits) => {
                let items: Vec<(String, String)> = hits
                    .into_iter()
                    .map(|tool| (tool.id.as_str().to_string(), tool.display_name.to_string()))
                    .collect();
                for (id, name) in items {
                    let active = self.page_is_tool(&id);
                    if widgets::nav_row(ui, &palette, Icon::ChevronRight, &name, active, 12.0)
                        .clicked()
                    {
                        self.navigate_to_tool(&id);
                    }
                }
                return;
            }
            SearchOutcome::Idle => {}
        }

        if widgets::nav_row(
            ui,
            &palette,
            Icon::LayoutDashboard,
            "全部工具",
            self.page == Page::AllTools,
            4.0,
        )
        .clicked()
        {
            self.go(Page::AllTools);
        }

        let favorites: Vec<(String, String)> = self
            .state
            .favorite_tools()
            .into_iter()
            .map(|tool| (tool.id.as_str().to_string(), tool.display_name.to_string()))
            .collect();
        if widgets::nav_row(
            ui,
            &palette,
            Icon::Star,
            "收藏",
            self.page == Page::Favorites,
            4.0,
        )
        .clicked()
        {
            self.go(Page::Favorites);
        }
        for (id, name) in favorites {
            let active = self.page_is_tool(&id);
            if widgets::nav_row(ui, &palette, Icon::ChevronRight, &name, active, 18.0).clicked() {
                self.navigate_to_tool(&id);
            }
        }

        for group in GroupId::ALL {
            let tools: Vec<(String, String)> = self
                .state
                .registry()
                .in_group(group)
                .into_iter()
                .map(|tool| (tool.id.as_str().to_string(), tool.display_name.to_string()))
                .collect();
            let group_page = Page::Group(group);
            let open = self.page_is_group(group);
            if widgets::nav_row(
                ui,
                &palette,
                Self::group_icon(group),
                group.display_name(),
                self.page == group_page,
                4.0,
            )
            .clicked()
            {
                self.go(Page::Group(group));
            }
            if open {
                for (id, name) in tools {
                    let active = self.page_is_tool(&id);
                    if widgets::nav_row(ui, &palette, Icon::ChevronRight, &name, active, 18.0)
                        .clicked()
                    {
                        self.navigate_to_tool(&id);
                    }
                }
            }
        }
    }

    fn show_banner(&mut self, ui: &mut egui::Ui) {
        if self.recommendations.is_empty() || !self.state.settings().smart_detection_enabled {
            return;
        }
        let palette = self.palette;
        let recs: Vec<(usize, String, String)> = self
            .recommendations
            .iter()
            .enumerate()
            .map(|(index, hit)| {
                let name = self
                    .tool_by_id(&hit.tool_id)
                    .map(|tool| tool.display_name.to_string())
                    .unwrap_or_else(|| hit.tool_id.clone());
                (index, hit.tool_id.clone(), name)
            })
            .collect();

        egui::Frame::new()
            .fill(palette.accent.gamma_multiply(0.12))
            .inner_margin(Margin::symmetric(16, 8))
            .stroke(Stroke::new(0.0, palette.outline))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    theme::icon_button(
                        ui,
                        Icon::Bot,
                        16.0,
                        palette.accent,
                        palette.accent_hover,
                        "",
                    );
                    ui.label(
                        egui::RichText::new("剪贴板建议")
                            .font(theme::semibold(12.5))
                            .color(palette.text),
                    );
                    for (index, _, name) in recs {
                        if ui
                            .add(
                                egui::Button::new(egui::RichText::new(name).color(palette.accent))
                                    .fill(egui::Color32::TRANSPARENT),
                            )
                            .clicked()
                        {
                            if let Some(hit) = self.recommendations.get(index).cloned() {
                                let id = hit.tool_id.clone();
                                self.open_tool(&id, Some(hit));
                            }
                        }
                    }
                });
            });
    }

    fn tool_cards(&self, tools: Vec<&ToolMetadata>) -> Vec<(String, String, String, Icon, bool)> {
        tools
            .into_iter()
            .map(|tool| {
                let id = tool.id.as_str().to_string();
                (
                    id.clone(),
                    tool.display_name.to_string(),
                    tool.group.display_name().to_string(),
                    Self::group_icon(tool.group),
                    self.is_recommended(&id),
                )
            })
            .collect()
    }

    fn show_tool_list(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        cards: Vec<(String, String, String, Icon, bool)>,
        empty: &str,
    ) {
        let palette = self.palette;
        let count = cards.len();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new(title)
                        .font(theme::semibold(22.0))
                        .color(palette.text),
                );
                ui.label(
                    egui::RichText::new("选择一个工具开始处理内容")
                        .font(theme::regular(13.0))
                        .color(palette.dim),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let chip = format!("{count} 个工具");
                let galley = ui.fonts_mut(|fonts| {
                    fonts.layout(chip, theme::regular(12.0), palette.accent, 120.0)
                });
                let size = vec2(galley.size().x + 16.0, 24.0);
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::same(12),
                    palette.accent.gamma_multiply(0.12),
                );
                ui.painter().galley(
                    egui::pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0),
                    galley,
                    palette.accent,
                );
            });
        });
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(8.0);

        if cards.is_empty() {
            widgets::empty_state(
                ui,
                &palette,
                empty,
                "可从左侧浏览其他分组，或使用搜索快速定位",
            );
            return;
        }

        egui::ScrollArea::vertical()
            .id_salt("tool-list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                for (id, name, group, icon, recommended) in cards {
                    if widgets::tool_card(ui, &palette, icon, &name, &group, recommended).clicked()
                    {
                        self.navigate_to_tool(&id);
                    }
                }
            });
    }

    fn show_settings(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        let theme = self.state.settings().theme;
        let detection = self.state.settings().smart_detection_enabled;
        let paste = self.state.settings().smart_detection_paste;
        egui::ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let max_w = ui.available_width().min(880.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(max_w, ui.available_height()),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(max_w);
                        ui.label(
                            egui::RichText::new("设置")
                                .font(theme::semibold(20.0))
                                .color(palette.text),
                        );
                        ui.add_space(16.0);
                        self.render_settings_error(ui, palette);
                // 卡片 1：外观
                widgets::section_card(ui, &palette, |ui| {
                    widgets::setting_card_header(
                        ui,
                        &palette,
                        Icon::Palette,
                        "外观",
                    );
                    widgets::setting_row(
                        ui,
                        &palette,
                        "应用主题",
                        Some("选择要在 DevToys 中显示的主题"),
                        |ui| {
                            for (label, value) in [
                                ("跟随系统", ThemePreference::System),
                                ("深色", ThemePreference::Dark),
                                ("浅色", ThemePreference::Light),
                            ] {
                                let selected = theme == value;
                                if crate_toggle(ui, selected, label).clicked() {
                                    let result = self.state.set_theme(value);
                                    self.apply_setting(result);
                                    self.applied_dark = None;
                                }
                            }
                        },
                    );
                });

                ui.add_space(16.0);

                // 卡片 2：行为
                widgets::section_card(ui, &palette, |ui| {
                    widgets::setting_card_header(
                        ui,
                        &palette,
                        Icon::Settings2,
                        "行为",
                    );
                    let mut detection = detection;
                    widgets::setting_row(
                        ui,
                        &palette,
                        "智能检测",
                        Some("根据剪贴板内容自动推荐工具"),
                        |ui| {
                            if ui.checkbox(&mut detection, "").changed() {
                                let result = self.state.set_smart_detection_enabled(detection);
                                self.apply_setting(result);
                            }
                        },
                    );
                    ui.add_space(12.0);
                    widgets::setting_row(
                        ui,
                        &palette,
                        "自动粘贴",
                        Some("首次打开推荐工具时自动粘贴。再次粘贴请点击顶部推荐的工具。"),
                        |ui| {
                            ui.add_enabled_ui(detection, |ui| {
                                let mut paste = paste;
                                if ui.checkbox(&mut paste, "").changed() {
                                    let result = self.state.set_smart_detection_paste(paste);
                                    self.apply_setting(result);
                                }
                            });
                        },
                    );
                });

                ui.add_space(16.0);

                // 卡片 3：关于与更新
                widgets::section_card(ui, &palette, |ui| {
                    widgets::setting_card_header(
                        ui,
                        &palette,
                        Icon::Inspector,
                        "关于与更新",
                    );
                    widgets::setting_row(
                        ui,
                        &palette,
                        "当前版本",
                        Some("DevToys-RS 跨平台开发者工具箱"),
                        |ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "v{}",
                                    crate::version::CURRENT_VERSION
                                ))
                                .font(theme::semibold(14.0))
                                .color(palette.secondary),
                            );
                        },
                    );

                    ui.add_space(12.0);

                    // 启动自动检查开关
                    let mut auto_check = self.state.settings().auto_check_updates;
                    widgets::setting_row(
                        ui,
                        &palette,
                        "启动时自动检查更新",
                        Some("应用启动后在后台自动查询最新正式版本"),
                        |ui| {
                            if ui.checkbox(&mut auto_check, "").changed() {
                                let result = self.state.set_auto_check_updates(auto_check);
                                self.apply_setting(result);
                            }
                        },
                    );

                    // 包含测试版开关
                    let mut include_pre = self.state.settings().include_prerelease;
                    widgets::setting_row(
                        ui,
                        &palette,
                        "包含测试版本",
                        Some("允许检查并接收预发布（Pre-release）测试版本更新"),
                        |ui| {
                            if ui.checkbox(&mut include_pre, "").changed() {
                                let result = self.state.set_include_prerelease(include_pre);
                                self.apply_setting(result);
                            }
                        },
                    );

                    ui.add_space(12.0);
                    ui.add_space(12.0);

                    // 软件更新状态与操作行
                    let status = self.updater.status().clone();
                    match status {
                        crate::updater::UpdateStatus::Idle => {
                            widgets::setting_row(
                                ui,
                                &palette,
                                "软件更新",
                                Some("检查是否有可用的新版本"),
                                |ui| {
                                    if ui.button("检查更新").clicked() {
                                        let pre = self.state.settings().include_prerelease;
                                        self.updater.check_now(pre);
                                    }
                                },
                            );
                        }
                        crate::updater::UpdateStatus::Checking => {
                            widgets::setting_row(
                                ui,
                                &palette,
                                "正在检查更新…",
                                Some("正在连接 GitHub 查询最新正式版本…"),
                                |ui| {
                                    ui.add_enabled(false, egui::Button::new("检查中…"));
                                },
                            );
                        }
                        crate::updater::UpdateStatus::Latest { .. } => {
                            widgets::setting_row(
                                ui,
                                &palette,
                                "DevToys 已是最新版本",
                                Some("当前运行的是最新正式版本"),
                                |ui| {
                                    if ui.button("检查更新").clicked() {
                                        let pre = self.state.settings().include_prerelease;
                                        self.updater.check_now(pre);
                                    }
                                },
                            );
                        }
                        crate::updater::UpdateStatus::UpdateAvailable(pkg) => {
                            let title = format!("发现新版本：v{}", pkg.latest_version);
                            widgets::setting_row(
                                ui,
                                &palette,
                                &title,
                                Some("可立即下载 Windows x64 安装包并校验"),
                                |ui| {
                                    if ui.button("发布说明").clicked() {
                                        let _ = self.updater.open_release_page();
                                    }
                                    if ui.button("下载更新").clicked() {
                                        self.updater.start_download();
                                    }
                                },
                            );
                        }
                        crate::updater::UpdateStatus::Downloading {
                            downloaded_bytes,
                            total_bytes,
                            ..
                        } => {
                            let progress_desc = match total_bytes {
                                Some(total) => format!(
                                    "已下载 {:.1} MB / {:.1} MB ({:.0}%)",
                                    downloaded_bytes as f64 / 1_048_576.0,
                                    total as f64 / 1_048_576.0,
                                    (downloaded_bytes as f64 / total as f64 * 100.0).clamp(0.0, 100.0)
                                ),
                                None => format!(
                                    "已下载 {:.1} MB",
                                    downloaded_bytes as f64 / 1_048_576.0
                                ),
                            };
                            widgets::setting_row(
                                ui,
                                &palette,
                                "正在下载更新…",
                                Some(&progress_desc),
                                |ui| {
                                    if ui.button("取消").clicked() {
                                        self.updater.cancel_download();
                                    }
                                },
                            );
                        }
                        crate::updater::UpdateStatus::Cancelling { .. } => {
                            widgets::setting_row(
                                ui,
                                &palette,
                                "正在取消下载…",
                                Some("正在取消下载并清理临时文件，请稍候…"),
                                |ui| {
                                    ui.add_enabled(
                                        false,
                                        egui::Button::new("取消中…"),
                                    );
                                },
                            );
                        }
                        crate::updater::UpdateStatus::CleanupFailed {
                            ref reason,
                            ..
                        } => {
                            widgets::setting_row(
                                ui,
                                &palette,
                                "清理临时文件失败",
                                Some(reason),
                                |ui| {
                                    if ui.button("重试清理").clicked() {
                                        self.updater.retry_cleanup();
                                    }
                                },
                            );
                        }
                        crate::updater::UpdateStatus::Verifying { .. } => {
                            widgets::setting_row(
                                ui,
                                &palette,
                                "正在校验安装包…",
                                Some("正在校验安装包 SHA-256 完整性摘要…"),
                                |ui| {
                                    ui.add_enabled(false, egui::Button::new("校验中…"));
                                },
                            );
                        }
                        crate::updater::UpdateStatus::ReadyToInstall { target_version, .. } => {
                            let title = format!("v{target_version} 已就绪");
                            let can_auto_install = matches!(
                                self.updater.install_type(),
                                crate::updater::InstallType::Installed { .. }
                            );
                            if can_auto_install {
                                widgets::setting_row(
                                    ui,
                                    &palette,
                                    &title,
                                    Some("安装包已下载且校验通过，可立即重启更新应用"),
                                    |ui| {
                                        if ui.button("重启并更新").clicked() {
                                            self.updater.request_install_confirmation();
                                        }
                                    },
                                );
                            } else {
                                widgets::setting_row(
                                    ui,
                                    &palette,
                                    &title,
                                    Some("当前为便携版或开发构建，无法就地自动更新。可直接运行已下载的安装包或前往发布页"),
                                    |ui| {
                                        if ui.button("前往发布页").clicked() {
                                            let _ = self.updater.open_release_page();
                                        }
                                        if ui.button("打开所在文件夹").clicked() {
                                            let _ = self.updater.open_installer_folder();
                                        }
                                        if ui.button("运行安装包").clicked() {
                                            let _ = self.updater.run_downloaded_installer();
                                        }
                                    },
                                );
                            }
                        }
                        crate::updater::UpdateStatus::PreparingInstall { target_version } => {
                            let title = format!("v{target_version} 正在准备更新…");
                            widgets::setting_row(
                                ui,
                                &palette,
                                &title,
                                Some("正在启动安装程序并等待就绪握手，保存设置后将自动退出"),
                                |ui| {
                                    ui.add_enabled(false, egui::Button::new("准备中…"));
                                },
                            );
                        }
                        crate::updater::UpdateStatus::NoRelease => {
                            widgets::setting_row(
                                ui,
                                &palette,
                                "暂无正式发布版本",
                                Some("仓库尚未发布任何正式版本"),
                                |ui| {
                                    if ui.button("检查更新").clicked() {
                                        let pre = self.state.settings().include_prerelease;
                                        self.updater.check_now(pre);
                                    }
                                },
                            );
                        }
                        crate::updater::UpdateStatus::Failed {
                            reason,
                            can_retry,
                        } => {
                            widgets::setting_row(
                                ui,
                                &palette,
                                "检查更新失败",
                                Some(&reason),
                                |ui| {
                                    if can_retry && ui.button("重试").clicked() {
                                        let pre = self.state.settings().include_prerelease;
                                        self.updater.check_now(pre);
                                    }
                                },
                            );
                        }
                    }
                });
            });
            });
    }

    fn show_tool_page(&mut self, ui: &mut egui::Ui, id: &str) {
        let palette = self.palette;
        let meta = self.tool_by_id(id);
        let title = meta.map(|tool| tool.display_name).unwrap_or(id).to_string();
        let favorable = meta.map(|tool| tool.favorable).unwrap_or(false);
        let group = meta.map(|tool| tool.group.display_name());
        let favorited = self.state.is_favorite(id);
        let tool_id = id.to_string();

        self.render_settings_error(ui, palette);

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(title)
                    .font(theme::semibold(16.0))
                    .color(palette.text),
            );
            if let Some(group) = group {
                ui.label(
                    egui::RichText::new(group)
                        .font(theme::regular(12.0))
                        .color(palette.dim),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if favorable {
                    let (icon, label) = if favorited {
                        (Icon::StarOff, "取消收藏")
                    } else {
                        (Icon::Star, "收藏")
                    };
                    if theme::icon_button(ui, icon, 16.0, palette.secondary, palette.accent, label)
                        .clicked()
                    {
                        let result = self.state.toggle_favorite(&tool_id);
                        self.apply_setting(result);
                    }
                }
            });
        });
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);

        if let Some(handle) = self.sessions.get_mut(id) {
            handle.ui(ui);
        } else {
            ui.colored_label(palette.dim, "此工具暂不可打开");
        }
        self.persist_session_options(id);
    }

    fn show_content(&mut self, ui: &mut egui::Ui) {
        match self.page.clone() {
            Page::AllTools => {
                let cards = self.tool_cards(self.state.registry().all().iter().collect());
                self.show_tool_list(ui, "全部工具", cards, "暂无工具");
            }
            Page::Favorites => {
                let cards = self.tool_cards(self.state.favorite_tools());
                self.show_tool_list(ui, "收藏", cards, "暂无收藏");
            }
            Page::Group(group) => {
                let cards = self.tool_cards(self.state.registry().in_group(group));
                self.show_tool_list(ui, group.display_name(), cards, "暂无工具");
            }
            Page::Tool(id) => self.show_tool_page(ui, &id),
            Page::Settings => self.show_settings(ui),
        }
    }

    fn tick_updater(&mut self) {
        let settings = self.state.settings();
        self.updater
            .trigger_startup_check(settings.auto_check_updates, settings.include_prerelease);
        self.updater.tick();
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        ui.painter().rect_filled(ui.max_rect(), 0.0, palette.window);

        self.show_sidebar(ui);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(palette.window).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    self.show_banner(ui);
                    Frame::new()
                        .inner_margin(Margin::symmetric(24, 20))
                        .show(ui, |ui| {
                            self.show_content(ui);
                        });
                });
            });

        self.show_toast(ui);
        self.show_confirm_update_modal(ui.ctx());
    }

    fn show_toast(&mut self, ui: &mut egui::Ui) {
        let Some(latest_version) = self
            .updater
            .visible_toast_version(self.page == Page::Settings)
            .map(str::to_owned)
        else {
            return;
        };
        let palette = self.palette;
        let mut goto_settings = false;
        let mut dismiss = false;

        let screen_rect = ui
            .ctx()
            .input(|i| i.raw.screen_rect)
            .unwrap_or_else(|| ui.max_rect());
        let toast_width = 320.0;
        let toast_pos = egui::pos2(
            (screen_rect.right() - toast_width - 20.0).max(screen_rect.left() + 10.0),
            screen_rect.top() + 20.0,
        );

        egui::Area::new(egui::Id::new("update_toast_area"))
            .fixed_pos(toast_pos)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(egui::Stroke::new(1.0, palette.outline))
                    .corner_radius(crate::theme::RADIUS)
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 4],
                        blur: 16,
                        spread: 0,
                        color: palette.shadow,
                    })
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_max_width(toast_width - 28.0);
                        ui.horizontal(|ui| {
                            let (icon_rect, _) = ui
                                .allocate_exact_size(egui::Vec2::splat(18.0), egui::Sense::hover());
                            crate::theme::paint_icon(
                                ui,
                                crate::theme::Icon::Inspector,
                                icon_rect,
                                16.0,
                                palette.accent,
                            );
                            ui.label(
                                egui::RichText::new("发现新版本")
                                    .font(crate::theme::semibold(14.0))
                                    .color(palette.text),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if crate::theme::icon_button(
                                        ui,
                                        crate::theme::Icon::Close,
                                        12.0,
                                        palette.dim,
                                        palette.text,
                                        "",
                                    )
                                    .clicked()
                                    {
                                        dismiss = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "DevToys 新版本 v{latest_version} 已发布！"
                            ))
                            .font(crate::theme::regular(13.0))
                            .color(palette.secondary),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("前往设置查看").clicked() {
                                goto_settings = true;
                            }
                        });
                    });
            });

        if goto_settings {
            self.page = Page::Settings;
            self.updater.dismiss_toast();
        } else if dismiss {
            self.updater.dismiss_toast();
        }
    }

    fn show_confirm_update_modal(&mut self, ctx: &egui::Context) {
        if !self.updater.is_install_confirmation_open() {
            return;
        }

        let mut confirmed = false;
        let mut cancelled = false;

        egui::Window::new("确认更新并重启")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_max_width(360.0);
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "DevToys 即将关闭并执行更新。未保存的工具输入内容不会保留。",
                    )
                    .font(crate::theme::regular(14.0))
                    .color(self.palette.text),
                );
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("应用设置将在退出前自动保存。更新完成后将自动重新启动。")
                        .font(crate::theme::regular(12.0))
                        .color(self.palette.dim),
                );
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("确定并重启更新").clicked() {
                            confirmed = true;
                        }
                        if ui.button("取消").clicked() {
                            cancelled = true;
                        }
                    });
                });
            });

        if cancelled {
            self.updater.cancel_install_confirmation();
        } else if confirmed {
            let state = self.state.clone();
            self.updater
                .confirm_install(move || state.persist().map_err(|e| e.to_string()));
        }
    }
}

fn crate_toggle(ui: &mut egui::Ui, selected: bool, text: &str) -> egui::Response {
    let mut button = egui::Button::new(text);
    if selected {
        button = button.fill(ui.visuals().selection.bg_fill).selected(true);
    }
    ui.add(button)
}

impl eframe::App for Workspace {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick_updater();
        self.apply_theme(ctx);
        self.tick_detect(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.palette.window.to_normalized_gamma_f32()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devtoys_api::{RawData, JSON_FORMATTER_ID, TYPE_IMAGE, TYPE_JSON};
    use devtoys_core::{rgba_to_png, ClipboardSource, InMemoryClipboard};
    use devtoys_tools::{default_catalog, ToolView};
    use std::time::Duration;

    #[test]
    fn idle_detection_tick_requests_a_future_egui_pass() {
        let mut workspace = Workspace {
            state: AppState::bootstrap(
                Vec::new(),
                SettingsStore::in_dir(
                    std::env::temp_dir().join(format!("devtoys-idle-host-{}", std::process::id())),
                ),
            ),
            coordinator: DetectionCoordinator::new(
                Arc::new(DetectionEngine::new(Vec::new(), &[])),
                Box::new(InMemoryClipboard::new()),
            ),
            page: Page::AllTools,
            search: String::new(),
            sessions: HashMap::new(),
            recommendations: Vec::new(),
            palette: Palette::dark(),
            applied_dark: None,
            settings_error: None,
            catalog: ToolCatalog::default(),
            updater: crate::updater::UpdateManager::new(None),
        };
        let ctx = egui::Context::default();
        // Egui requests startup passes; settle those before observing the host.
        for _ in 0..4 {
            ctx.run_ui(egui::RawInput::default(), |_| {})
                .textures_delta
                .clear();
        }
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            workspace.tick_detect(ui.ctx())
        });
        let delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        output.textures_delta.clear();
        assert!(
            delay > Duration::ZERO && delay <= Duration::from_millis(800),
            "idle monitoring must schedule egui, got {delay:?}"
        );
    }

    #[derive(Default)]
    struct RecordingView {
        text: Option<String>,
        image: Option<(Vec<u8>, Option<String>)>,
    }

    impl ToolView for RecordingView {
        fn ui(&mut self, _ui: &mut egui::Ui) {}

        fn on_data_received(&mut self, payload: &str) {
            self.text = Some(payload.to_string());
        }

        fn on_image_received(&mut self, bytes: &[u8], mime: Option<&str>) {
            self.image = Some((bytes.to_vec(), mime.map(str::to_string)));
        }
    }

    fn known_png() -> Vec<u8> {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
        ];
        rgba_to_png(2, 2, &rgba).expect("encode known pixels")
    }

    fn dispatch(view: &mut RecordingView, hit: &Recommendation, clipboard: Option<&RawData>) {
        view.on_detected_data(&hit.paste_payload(clipboard));
    }

    #[test]
    fn paste_dispatch_image_bytes_not_mime_string() {
        let png = known_png();
        let mut hit = Recommendation::new("ImageConverter", TYPE_IMAGE, "image/png");
        hit.bytes = Some(png.clone());
        hit.mime = Some("image/png".into());
        let mut view = RecordingView::default();
        dispatch(&mut view, &hit, None);
        assert_eq!(view.text, None, "must not treat MIME as a path/text paste");
        let (bytes, mime) = view.image.expect("image bytes dispatched");
        assert_eq!(bytes, png);
        assert_eq!(mime.as_deref(), Some("image/png"));
    }

    #[test]
    fn paste_dispatch_keeps_clipboard_image_when_recommendation_lacks_bytes() {
        let png = known_png();
        let raw = RawData::Image {
            bytes: png.clone(),
            mime: Some("image/png".into()),
        };
        let hit = Recommendation::new("ImageConverter", TYPE_IMAGE, "image/png");
        let mut view = RecordingView::default();
        dispatch(&mut view, &hit, Some(&raw));
        assert_eq!(view.text, None);
        let (bytes, mime) = view.image.expect("clipboard image fallback");
        assert_eq!(bytes, png);
        assert_eq!(mime.as_deref(), Some("image/png"));
    }

    #[test]
    fn paste_dispatch_text_json_still_uses_string() {
        let hit = Recommendation::new("JsonFormatter", TYPE_JSON, r#"{"a":1}"#);
        let mut view = RecordingView::default();
        dispatch(&mut view, &hit, Some(&RawData::text(r#"{"a":1}"#)));
        assert_eq!(view.text.as_deref(), Some(r#"{"a":1}"#));
        assert!(view.image.is_none());
    }

    #[test]
    fn assembled_clipboard_image_recommends_converter_with_pixels() {
        use std::sync::atomic::AtomicBool;

        use devtoys_core::{all_detectors, DetectOptions};

        let png = known_png();
        let clip = InMemoryClipboard::new();
        clip.set_image(png.clone(), Some("image/png".into()));
        let raw = clip.read_raw().unwrap();

        let catalog = default_catalog();
        let tools = catalog.all_metadata();
        let mut detectors = all_detectors();
        detectors.extend(catalog.all_detectors());
        let engine = DetectionEngine::new(detectors, &tools);
        let recs = engine.detect(
            &raw,
            DetectOptions {
                strict: false,
                active_tool: None,
                enabled: true,
                cancel: &AtomicBool::new(false),
            },
        );
        let hit = recs
            .iter()
            .find(|r| r.tool_id == "ImageConverter")
            .expect("Image Converter must be recommended for a clipboard PNG");
        assert_eq!(hit.bytes.as_ref(), Some(&png));

        let mut view = RecordingView::default();
        dispatch(&mut view, hit, Some(&raw));
        let (bytes, _) = view.image.expect("view received image bytes");
        assert_eq!(bytes, png);
        assert_eq!(view.text, None);
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_ne!(bytes.as_slice(), b"image/png");
    }

    fn workspace_in(dir: impl AsRef<std::path::Path>) -> Workspace {
        workspace_in_with_updater(dir, crate::updater::UpdateManager::new(None))
    }

    fn workspace_in_with_updater(
        dir: impl AsRef<std::path::Path>,
        updater: crate::updater::UpdateManager,
    ) -> Workspace {
        let catalog = ToolCatalog::default();
        let tools = catalog.all_metadata();
        Workspace {
            state: AppState::bootstrap(tools, SettingsStore::in_dir(dir)),
            coordinator: DetectionCoordinator::new(
                Arc::new(DetectionEngine::new(Vec::new(), &[])),
                Box::new(InMemoryClipboard::new()),
            ),
            page: Page::AllTools,
            search: String::new(),
            sessions: HashMap::new(),
            recommendations: Vec::new(),
            palette: Palette::dark(),
            applied_dark: None,
            settings_error: None,
            catalog,
            updater,
        }
    }

    fn render_workspace_frame(
        ctx: &egui::Context,
        workspace: &mut Workspace,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events,
                ..Default::default()
            },
            |ui| workspace.show(ui),
        );
        out.textures_delta.clear();
        out
    }

    fn rendered_texts(out: &egui::FullOutput) -> Vec<String> {
        out.shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    fn click_label(ctx: &egui::Context, workspace: &mut Workspace, label: &str) {
        let out = render_workspace_frame(ctx, workspace, Vec::new());
        let pos = out
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("label '{label}' not found in rendered workspace"));
        let events = vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            },
        ];
        render_workspace_frame(ctx, workspace, events);
    }

    fn workspace_with_base64_suggestion(dir: &std::path::Path) -> Workspace {
        let mut workspace = workspace_in(dir);
        workspace.recommendations.push(Recommendation::new(
            "Base64TextEncoderDecoder",
            devtoys_api::TYPE_TEXT,
            "hello world",
        ));
        workspace
    }

    #[test]
    fn sidebar_return_preserves_edited_input_and_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = workspace_with_base64_suggestion(dir.path());
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        click_label(&ctx, &mut workspace, "编解码器");
        click_label(&ctx, &mut workspace, "Base64 文本");
        click_label(&ctx, &mut workspace, "hello world");
        render_workspace_frame(
            &ctx,
            &mut workspace,
            vec![
                egui::Event::Key {
                    key: egui::Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::COMMAND,
                },
                egui::Event::Text("你好 DevToys 🚀".into()),
            ],
        );
        click_label(&ctx, &mut workspace, "URL");
        click_label(&ctx, &mut workspace, "Base64 文本");
        let texts = rendered_texts(&render_workspace_frame(&ctx, &mut workspace, Vec::new()));
        assert!(texts.iter().any(|s| s == "你好 DevToys 🚀"), "{texts:?}");
        assert!(texts.iter().any(|s| s == "5L2g5aW9IERldlRveXMg8J+agA=="));
    }

    #[test]
    fn sidebar_and_banner_respect_auto_paste_and_explicit_clipboard_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = workspace_with_base64_suggestion(dir.path());
        workspace.state.set_smart_detection_paste(false).unwrap();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        click_label(&ctx, &mut workspace, "编解码器");
        click_label(&ctx, &mut workspace, "Base64 文本");
        let texts = rendered_texts(&render_workspace_frame(&ctx, &mut workspace, Vec::new()));
        assert!(texts.iter().any(|s| s == "粘贴文本或 Base64"));
        assert!(!texts.iter().any(|s| s == "hello world"));

        // From settings only the banner offers Base64, so this click is explicit.
        click_label(&ctx, &mut workspace, "设置");
        workspace.state.set_smart_detection_paste(true).unwrap();
        workspace.recommendations[0].payload = "new clipboard".into();
        click_label(&ctx, &mut workspace, "Base64 文本");
        let texts = rendered_texts(&render_workspace_frame(&ctx, &mut workspace, Vec::new()));
        assert!(texts.iter().any(|s| s == "new clipboard"));
    }

    #[test]
    fn json_formatter_options_survive_store_rebuild_and_format() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = workspace_in(dir.path());
        workspace.open_tool(JSON_FORMATTER_ID, None);

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);

        // Idle frames must not write default options to disk.
        render_workspace_frame(&ctx, &mut workspace, Vec::new());
        assert!(!dir.path().join("settings.json").exists());

        // Real UI clicks mutate options and persist once per change.
        click_label(&ctx, &mut workspace, "4 个空格");
        click_label(&ctx, &mut workspace, "属性排序");
        assert_eq!(workspace.settings_error, None);

        let saved = workspace
            .state
            .settings()
            .tool_options(JSON_FORMATTER_ID)
            .expect("saved JsonFormatter options");
        assert_eq!(
            saved,
            &serde_json::json!({
                "indent": "four_spaces",
                "sort_properties": true
            })
        );

        let mut rebuilt = workspace_in(dir.path());
        rebuilt.open_tool(JSON_FORMATTER_ID, None);
        rebuilt
            .sessions
            .get_mut(JSON_FORMATTER_ID)
            .unwrap()
            .on_data_received(r#"{"z":1,"a":2}"#);
        let out = render_workspace_frame(&ctx, &mut rebuilt, Vec::new());
        let texts = rendered_texts(&out);
        assert!(
            texts
                .iter()
                .any(|t| t == "{\n    \"a\": 2,\n    \"z\": 1\n}"),
            "rebuilt JsonFormatter must format with restored 4 spaces + sort, got: {texts:?}"
        );
        assert_eq!(
            rebuilt.state.settings().theme,
            workspace.state.settings().theme
        );
        assert!(rebuilt.state.settings().smart_detection_enabled);
    }

    #[test]
    fn json_formatter_option_save_failure_is_visible_and_keeps_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("ok");
        let mut workspace = workspace_in(&store_dir);
        workspace.open_tool(JSON_FORMATTER_ID, None);

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        click_label(&ctx, &mut workspace, "压缩");
        click_label(&ctx, &mut workspace, "属性排序");
        assert_eq!(workspace.settings_error, None);
        let before = std::fs::read(store_dir.join("settings.json")).unwrap();

        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let mut failing = workspace_in(blocker.join("nested"));
        failing.open_tool(JSON_FORMATTER_ID, None);
        let failing_ctx = egui::Context::default();
        crate::theme::install(&failing_ctx);
        click_label(&failing_ctx, &mut failing, "1 个制表符");
        assert!(
            failing.settings_error.is_some(),
            "save failure must surface via settings_error"
        );
        assert_eq!(
            std::fs::read(store_dir.join("settings.json")).unwrap(),
            before
        );

        let mut rebuilt = workspace_in(&store_dir);
        rebuilt.open_tool(JSON_FORMATTER_ID, None);
        rebuilt
            .sessions
            .get_mut(JSON_FORMATTER_ID)
            .unwrap()
            .on_data_received(r#"{"z":1,"a":2}"#);
        let out = render_workspace_frame(&ctx, &mut rebuilt, Vec::new());
        assert!(
            rendered_texts(&out).iter().any(|t| t == r#"{"a":2,"z":1}"#),
            "disk state must remain minified + sorted"
        );
    }

    #[test]
    fn illegal_stored_indent_restores_default_then_formats() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_dir(dir.path());
        let mut settings = devtoys_api::AppSettings {
            theme: ThemePreference::Dark,
            ..Default::default()
        };
        settings.set_tool_options(
            JSON_FORMATTER_ID,
            serde_json::json!({"indent": "eight_spaces", "sort_properties": true}),
        );
        store.save(&settings).unwrap();

        let mut workspace = workspace_in(dir.path());
        workspace.open_tool(JSON_FORMATTER_ID, None);
        workspace
            .sessions
            .get_mut(JSON_FORMATTER_ID)
            .unwrap()
            .on_data_received(r#"{"z":1,"a":2}"#);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let out = render_workspace_frame(&ctx, &mut workspace, Vec::new());
        let texts = rendered_texts(&out);
        assert!(
            texts.iter().any(|t| t == "{\n  \"a\": 2,\n  \"z\": 1\n}"),
            "illegal indent must fall back to 2 spaces while keeping sort_properties=true, got: {texts:?}"
        );
        assert_eq!(workspace.state.settings().theme, ThemePreference::Dark);
    }

    #[test]
    fn host_shell_legacy_english_setting_loads_in_chinese() {
        let dir = tempfile::tempdir().unwrap();
        // Write old settings with language: "en_us"
        let settings_path = dir.path().join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::json!({
                "theme": "dark",
                "language": "en_us",
                "smart_detection_enabled": true,
                "smart_detection_paste": true,
                "favorites": [JSON_FORMATTER_ID],
                "window": null,
                "tool_options": {}
            })
            .to_string(),
        )
        .unwrap();

        let mut workspace = workspace_in(dir.path());
        assert_eq!(GroupId::Converters.display_name(), "转换器");

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                ..Default::default()
            },
            |ui| workspace.show(ui),
        );
        let rendered_texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        out.textures_delta.clear();
        for expected in ["全部工具", "收藏", "设置"] {
            assert!(
                rendered_texts.iter().any(|text| text == expected),
                "host shell should render '{expected}', got: {rendered_texts:?}"
            );
        }

        // Saving persists without language key
        workspace.state.set_theme(ThemePreference::Light).unwrap();
        let saved = std::fs::read_to_string(settings_path).unwrap();
        assert!(
            !saved.contains("language"),
            "persisted settings must not contain language: {saved}"
        );

        // Reload
        let reloaded = workspace_in(dir.path());
        assert_eq!(reloaded.state.settings().theme, ThemePreference::Light);
    }

    #[test]
    fn legacy_extension_in_favorites_does_not_break_startup_or_favorites() {
        let dir = tempfile::tempdir().unwrap();
        // Simulate a legacy extensions directory on disk that should remain untouched
        let ext_dir = dir.path().join("extensions").join("legacy_ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("devtoys-extension.toml"), "id = 'LegacyExt'").unwrap();

        // Pre-populate settings with a legacy extension ID and a valid builtin tool in favorites
        let settings_path = dir.path().join("settings.json");
        std::fs::write(
            settings_path,
            serde_json::json!({
                "theme": "dark",
                "language": "zh_cn",
                "smart_detection_enabled": true,
                "smart_detection_paste": true,
                "favorites": ["LegacyExt", JSON_FORMATTER_ID],
                "window": null,
                "tool_options": {}
            })
            .to_string(),
        )
        .unwrap();

        let workspace = workspace_in(dir.path());
        // Favorite tools only return existing tools (JsonFormatter), LegacyExt is ignored gracefully
        let favs = workspace.state.favorite_tools();
        assert_eq!(favs.len(), 1);
        assert_eq!(favs[0].id.as_str(), JSON_FORMATTER_ID);

        // Reload from disk
        let reloaded = workspace_in(dir.path());
        let reloaded_favs = reloaded.state.favorite_tools();
        assert_eq!(reloaded_favs.len(), 1);
        assert_eq!(reloaded_favs[0].id.as_str(), JSON_FORMATTER_ID);

        // Verify disk extension file remains untouched
        assert!(ext_dir.join("devtoys-extension.toml").exists());
    }

    #[test]
    fn normal_window_tool_navigation_and_session_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = workspace_in(dir.path());
        workspace.open_tool(JSON_FORMATTER_ID, None);

        let sample_json = r#"{"devtoys":"rocks","active":true}"#;
        let handle = workspace.sessions.get_mut(JSON_FORMATTER_ID).unwrap();
        handle.on_data_received(sample_json);

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            workspace.show(ui);
        });
        let cmds = output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .clone();
        let texts = rendered_texts(&output);
        output.textures_delta.clear();
        assert!(!cmds.contains(&egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::AlwaysOnTop
        )));

        // Session data is intact and formatted with default 2-space indent
        assert!(
            texts
                .iter()
                .any(|t| t == "{\n  \"devtoys\": \"rocks\",\n  \"active\": true\n}"),
            "session must retain formatted output, got: {texts:?}"
        );
    }

    #[test]
    fn dirty_options_seam_skips_clean_frames_and_persists_once_on_change() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingDirtyView {
            pending: Arc<std::sync::Mutex<Option<serde_json::Value>>>,
            serializations: Arc<AtomicUsize>,
        }

        impl ToolView for CountingDirtyView {
            fn ui(&mut self, _ui: &mut egui::Ui) {}
            fn on_data_received(&mut self, _payload: &str) {}
            fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
                let next = self.pending.lock().unwrap().take()?;
                self.serializations.fetch_add(1, Ordering::SeqCst);
                Some(next)
            }
        }

        struct StatelessView;

        impl ToolView for StatelessView {
            fn ui(&mut self, _ui: &mut egui::Ui) {}
            fn on_data_received(&mut self, _payload: &str) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let mut workspace = workspace_in(dir.path());
        let pending = Arc::new(std::sync::Mutex::new(None));
        let serializations = Arc::new(AtomicUsize::new(0));
        workspace.sessions.insert(
            "DirtyTool".to_string(),
            Box::new(CountingDirtyView {
                pending: pending.clone(),
                serializations: serializations.clone(),
            }),
        );

        // Clean frames do not serialize or write to disk.
        for _ in 0..5 {
            workspace.persist_session_options("DirtyTool");
        }
        assert_eq!(serializations.load(Ordering::SeqCst), 0);
        assert!(!dir.path().join("settings.json").exists());

        // Dirty change serializes once and writes under the session id.
        *pending.lock().unwrap() = Some(serde_json::json!({ "indent": "four_spaces" }));
        workspace.persist_session_options("DirtyTool");
        assert_eq!(serializations.load(Ordering::SeqCst), 1);
        assert_eq!(workspace.settings_error, None);
        assert_eq!(
            workspace.state.settings().tool_options("DirtyTool"),
            Some(&serde_json::json!({ "indent": "four_spaces" }))
        );

        // Subsequent clean frames do not re-serialize.
        for _ in 0..5 {
            workspace.persist_session_options("DirtyTool");
        }
        assert_eq!(serializations.load(Ordering::SeqCst), 1);

        // Stateless views keep default take_dirty_options() -> None and never persist.
        workspace
            .sessions
            .insert("StatelessTool".to_string(), Box::new(StatelessView));
        workspace.persist_session_options("StatelessTool");
        assert_eq!(
            workspace.state.settings().tool_options("StatelessTool"),
            None
        );
    }

    #[test]
    fn dirty_options_save_failure_surfaces_error_without_retrying_clean_frames() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingDirtyView {
            pending: Arc<std::sync::Mutex<Option<serde_json::Value>>>,
            serializations: Arc<AtomicUsize>,
        }

        impl ToolView for CountingDirtyView {
            fn ui(&mut self, _ui: &mut egui::Ui) {}
            fn on_data_received(&mut self, _payload: &str) {}
            fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
                let next = self.pending.lock().unwrap().take()?;
                self.serializations.fetch_add(1, Ordering::SeqCst);
                Some(next)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let mut failing = workspace_in(blocker.join("nested"));
        let pending = Arc::new(std::sync::Mutex::new(Some(
            serde_json::json!({ "indent": "one_tab" }),
        )));
        let serializations = Arc::new(AtomicUsize::new(0));
        failing.sessions.insert(
            "DirtyTool".to_string(),
            Box::new(CountingDirtyView {
                pending: pending.clone(),
                serializations: serializations.clone(),
            }),
        );

        failing.persist_session_options("DirtyTool");
        assert!(failing.settings_error.is_some());
        assert_eq!(serializations.load(Ordering::SeqCst), 1);

        // Clean frames keep the error visible without re-serializing.
        for _ in 0..3 {
            failing.persist_session_options("DirtyTool");
        }
        assert!(failing.settings_error.is_some());
        assert_eq!(serializations.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn settings_view_renders_wide_and_narrow_and_themes() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = workspace_in(dir.path());
        workspace.page = Page::Settings;

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);

        // Wide viewport
        let mut wide_input = egui::RawInput::default();
        wide_input.screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1000.0, 700.0),
        ));
        let mut out = ctx.run_ui(wide_input, |ui| {
            workspace.show(ui);
        });
        out.textures_delta.clear();

        // Narrow viewport (mimicking min window without sidebar)
        let mut narrow_input = egui::RawInput::default();
        narrow_input.screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(400.0, 500.0),
        ));
        let mut out = ctx.run_ui(narrow_input, |ui| {
            workspace.show(ui);
        });
        out.textures_delta.clear();

        // Theme switches
        for theme in [
            ThemePreference::Light,
            ThemePreference::Dark,
            ThemePreference::System,
        ] {
            workspace.state.set_theme(theme).unwrap();
            workspace.palette = match theme {
                ThemePreference::Light => Palette::light(),
                ThemePreference::Dark => Palette::dark(),
                ThemePreference::System => Palette::dark(),
            };
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                workspace.show(ui);
            });
            out.textures_delta.clear();
        }
        assert!(crate::version::SemVer::parse(crate::version::CURRENT_VERSION).is_ok());
    }

    #[test]
    fn settings_smart_detection_toggle_preserves_paste_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = workspace_in(dir.path());
        workspace.page = Page::Settings;

        // Defaults are both true
        assert!(workspace.state.settings().smart_detection_enabled);
        assert!(workspace.state.settings().smart_detection_paste);

        // Turn off smart detection
        workspace.state.set_smart_detection_enabled(false).unwrap();
        assert!(!workspace.state.settings().smart_detection_enabled);
        // Paste setting is preserved in settings
        assert!(workspace.state.settings().smart_detection_paste);
        // But paste_enabled() runtime method returns false
        assert!(!workspace.state.settings().paste_enabled());

        // Turn smart detection back on
        workspace.state.set_smart_detection_enabled(true).unwrap();
        assert!(workspace.state.settings().smart_detection_enabled);
        assert!(workspace.state.settings().smart_detection_paste);
        assert!(workspace.state.settings().paste_enabled());
    }

    #[test]
    fn host_update_flow_renders_toast_settings_and_confirm_modal_with_cached_install_probe() {
        use crate::updater::{InstallType, TestRuntime, UpdateManager, UpdateStatus};
        use sha2::{Digest, Sha256};

        let payload = b"host-ui-integration-installer";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let version = crate::updater::test_release_version(1);
        let releases_json = serde_json::json!([{
            "tag_name": format!("v{version}"),
            "name": format!("Release v{version}"),
            "draft": false,
            "prerelease": false,
            "html_url": format!("https://github.com/JaminYe/devtoys-rs/releases/tag/v{version}"),
            "body": "Notes",
            "assets": [{
                "name": "devtoys-x86_64-pc-windows-msvc-setup.exe",
                "browser_download_url": "http://mock/setup.exe",
                "size": payload.len() as u64,
                "digest": format!("sha256:{expected_hash}")
            }]
        }])
        .to_string();

        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(
            TestRuntime::new()
                .with_install_type(InstallType::Installed {
                    install_dir: dir.path().to_path_buf(),
                })
                .with_releases(Ok((200, releases_json)))
                .with_download_bytes(payload.to_vec()),
        );
        let updater = UpdateManager::with_test_runtime(runtime.clone(), None);
        let mut workspace = workspace_in_with_updater(dir.path(), updater);

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);

        // 1. First logic tick triggers startup auto-check once and surfaces toast on AllTools
        workspace.tick_updater();
        assert_eq!(runtime.releases_calls(), 1);
        assert_eq!(
            workspace.updater.visible_toast_version(false),
            Some(version.as_str())
        );
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            workspace.show(ui);
        });
        out.textures_delta.clear();

        // Second logic tick does not trigger another startup check
        workspace.tick_updater();
        assert_eq!(runtime.releases_calls(), 1);

        // 2. Dismiss toast and switch to Settings -> download -> ReadyToInstall
        workspace.updater.dismiss_toast();
        assert_eq!(workspace.updater.visible_toast_version(false), None);
        workspace.page = Page::Settings;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            workspace.show(ui);
        });
        out.textures_delta.clear();

        assert!(workspace.updater.start_download());
        workspace.tick_updater();
        assert!(matches!(
            workspace.updater.status(),
            UpdateStatus::ReadyToInstall { .. }
        ));

        // 3. Repeated redraws on ReadyToInstall must only probe install eligibility once
        for _ in 0..5 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                workspace.show(ui);
            });
            out.textures_delta.clear();
        }
        assert_eq!(runtime.detect_install_type_calls(), 1);

        // 4. Confirmation modal opens and cancels through legitimate UpdateManager interface
        assert!(workspace.updater.request_install_confirmation());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            workspace.show(ui);
        });
        out.textures_delta.clear();

        workspace.updater.cancel_install_confirmation();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            workspace.show(ui);
        });
        out.textures_delta.clear();
        assert!(!workspace.updater.is_install_confirmation_open());
        assert_eq!(runtime.detect_install_type_calls(), 1);
    }

    #[test]
    fn host_portable_ready_to_install_renders_cleanly_with_cached_probe() {
        use crate::updater::{InstallType, TestRuntime, UpdateManager, UpdateStatus};
        use sha2::{Digest, Sha256};

        let payload = b"host-portable-installer";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let version = crate::updater::test_release_version(1);
        let releases_json = serde_json::json!([{
            "tag_name": format!("v{version}"),
            "name": format!("Release v{version}"),
            "draft": false,
            "prerelease": false,
            "html_url": format!("https://github.com/JaminYe/devtoys-rs/releases/tag/v{version}"),
            "assets": [{
                "name": "devtoys-x86_64-pc-windows-msvc-setup.exe",
                "browser_download_url": "http://mock/setup.exe",
                "size": payload.len() as u64,
                "digest": format!("sha256:{expected_hash}")
            }]
        }])
        .to_string();

        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(
            TestRuntime::new()
                .with_install_type(InstallType::PortableOrDev)
                .with_releases(Ok((200, releases_json)))
                .with_download_bytes(payload.to_vec()),
        );
        let updater = UpdateManager::with_test_runtime(runtime.clone(), None);
        let mut workspace = workspace_in_with_updater(dir.path(), updater);
        workspace.page = Page::Settings;

        assert!(workspace.updater.check_now(false));
        workspace.tick_updater();
        assert!(workspace.updater.start_download());
        workspace.tick_updater();
        assert!(matches!(
            workspace.updater.status(),
            UpdateStatus::ReadyToInstall { .. }
        ));

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        for _ in 0..5 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                workspace.show(ui);
            });
            out.textures_delta.clear();
        }
        assert_eq!(runtime.detect_install_type_calls(), 1);
    }
}
