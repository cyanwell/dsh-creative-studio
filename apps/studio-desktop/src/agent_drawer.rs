//! 月光液态玻璃风格「Agent 共创实况舱」独立桌面端 UI 模块。
//!
//! 职责边界：
//! - 100% 镜像 `crates/studio-core/src/agent_activity.rs` 的 [`AgentActivityEntry`] JSON 契约；
//! - 提供顶栏「Agent 实况」脉冲胶囊 [`draw_agent_drawer_toggle_pill`] 与宽约 320px 的可折叠右侧实况抽屉 [`draw_agent_drawer`]；
//! - 零网络请求与文件 I/O，通过纯输出动作枚举 [`AgentDrawerAction`] 向宿主反馈刷新、清空、定位跳转与复制上下文动作。

use std::collections::HashSet;
use std::time::Duration;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Margin, Rect, RichText, Sense, Stroke,
    StrokeKind, pos2, vec2,
};
use serde::{Deserialize, Serialize};

use crate::theme;

/// 前端抽屉保留的最大共创实况条数（与后端环形队列上限 200 对齐）。
pub const MAX_DRAWER_ENTRIES: usize = 200;

/// 抽屉推荐宽度（供宿主侧栏参考，内部亦以此作为默认美学宽度）。
pub const AGENT_DRAWER_WIDTH: f32 = 320.0;

// ─────────────────────────────── Core JSON 契约镜像类型 ───────────────────────────────

/// 单条 Agent 共创实时活动记录（与 `studio-core/src/agent_activity.rs` 100% 同名同 camelCase 字段）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentActivityEntry {
    pub id: String,
    pub seq: u64,
    pub timestamp: String,
    /// 来源通道："mcp-http" | "agent-api" | "desktop"
    pub source: String,
    /// 工具名，如 "studio_video_project"、"studio_midi_project"、"studio_generate_image"
    pub tool: String,
    /// 动作名，如 "edit"、"undo"、"send_to_video"、"create"
    pub action: String,
    /// 简体中文人话摘要，如 "向视频工程添加了 2 条月光转场"
    pub summary: String,
    /// 可选跳转目标类型："gallery" | "canvas" | "video" | "midi" | "storyboard" | "profile"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<String>,
    /// 可选跳转目标 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub ok: bool,
    pub duration_ms: u64,
}

// ─────────────────────────────── 动作枚举与筛选配置 ───────────────────────────────

/// 「Agent 共创实况舱」输出给宿主的交互动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentDrawerAction {
    RefreshNow,
    ClearHistory,
    JumpToTarget {
        target_kind: String,
        target_id: Option<String>,
    },
    CopyContextForAgent,
    CloseDrawer,
}

/// 分类筛选胶囊定义：`("", "全部")` 及五大创作工坊分类。
pub const DRAWER_FILTER_CATEGORIES: [(&str, &str); 6] = [
    ("", "全部"),
    ("video", "视频"),
    ("midi", "编曲"),
    ("storyboard", "分镜"),
    ("canvas", "画板"),
    ("gallery", "图库"),
];

// ─────────────────────────────── 持久化抽屉状态 ───────────────────────────────

/// 「Agent 共创实况舱」持久化状态。
#[derive(Clone, Debug, Default)]
pub struct AgentDrawerState {
    pub open: bool,
    pub paused: bool,
    /// 宿主是否存在正在推进中的后台任务（由 StudioApp 每帧同步，用于按需启用呼吸脉动）。
    pub has_active_tasks: bool,
    pub latest_seq: u64,
    pub unread_count: usize,
    pub entries: Vec<AgentActivityEntry>,
    /// 空字符串表示全部，支持筛选 `"video"` / `"midi"` / `"storyboard"` / `"canvas"` / `"gallery"`。
    pub filter_tool: String,
    pub copy_feedback: String,
}

impl AgentDrawerState {
    /// 合入服务端增量或全量活动列表：
    /// - 按 `seq` 去重并更新 `latest_seq` 水位；
    /// - 按 `seq` 倒序排列（最新在前），严格截断至最多 200 条；
    /// - 抽屉折叠时累加本次真正新增条数至 `unread_count`，展开时自动清零 `unread_count`。
    pub fn ingest_entries(&mut self, latest_seq: u64, incoming: Vec<AgentActivityEntry>) {
        self.latest_seq = self.latest_seq.max(latest_seq);

        let mut seen_seqs: HashSet<u64> = self
            .entries
            .iter()
            .filter(|e| e.seq > 0)
            .map(|e| e.seq)
            .collect();
        let mut seen_zero_ids: HashSet<String> = self
            .entries
            .iter()
            .filter(|e| e.seq == 0)
            .map(|e| e.id.clone())
            .collect();

        let mut newly_added = 0usize;
        for entry in incoming {
            if entry.seq > self.latest_seq {
                self.latest_seq = entry.seq;
            }
            let is_new = if entry.seq > 0 {
                seen_seqs.insert(entry.seq)
            } else {
                seen_zero_ids.insert(entry.id.clone())
            };
            if is_new {
                self.entries.push(entry);
                newly_added += 1;
            }
        }

        // 最新序号排最前，同序号按时间戳倒序兜底
        self.entries
            .sort_by(|a, b| b.seq.cmp(&a.seq).then_with(|| b.timestamp.cmp(&a.timestamp)));
        if self.entries.len() > MAX_DRAWER_ENTRIES {
            self.entries.truncate(MAX_DRAWER_ENTRIES);
        }

        if self.open {
            self.unread_count = 0;
        } else if newly_added > 0 {
            self.unread_count = self
                .unread_count
                .saturating_add(newly_added)
                .min(MAX_DRAWER_ENTRIES);
        }
    }

    /// 切换抽屉展开状态（展开时自动清零未读计数）。
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        if self.open {
            self.unread_count = 0;
        }
    }

    /// 将底层工具名译为简洁的简体中文工坊标签。
    pub fn tool_display_label(tool: &str) -> &'static str {
        tool_display_label(tool)
    }

    /// 判断某条记录是否命中当前 `filter_tool` 筛选条件。
    pub fn matches_filter(&self, entry: &AgentActivityEntry) -> bool {
        let filter = self.filter_tool.trim();
        if filter.is_empty() || filter == "全部" {
            return true;
        }
        let normalized_filter = normalize_category_key(filter);
        if let Some(cat) = normalized_filter {
            return entry_category(entry) == cat;
        }
        // 兼容外部直接按完整工具名过滤
        entry.tool.eq_ignore_ascii_case(filter)
    }
}

/// 将底层工具名译为简洁的简体中文工坊标签，确保不向用户暴露下划线内部标识。
pub fn tool_display_label(tool: &str) -> &'static str {
    let key = tool.trim().to_ascii_lowercase().replace('-', "_");
    match key.as_str() {
        "studio_video_project" | "studio_generate_video" | "studio_render_html_animation" => {
            "视频工坊"
        }
        "studio_midi_project" => "编曲工坊",
        "studio_storyboard" => "导演分镜",
        "studio_canvas_write" | "studio_canvas_design" => "设计画板",
        "studio_generate_image" => "云端生图",
        "studio_edit_image" => "图像精修",
        "studio_gallery" | "studio_save_to_workspace" => "作品图库",
        "studio_prompt_compile" | "studio_inspiration" | "studio_describe" => "提示词工坊",
        "studio_status" | "studio_job_status" => "状态查询",
        other => {
            if other.contains("storyboard") {
                "导演分镜"
            } else if other.contains("video") || other.contains("html_animation") {
                "视频工坊"
            } else if other.contains("midi") || other.contains("music") || other.contains("audio") {
                "编曲工坊"
            } else if other.contains("canvas") || other.contains("design") {
                "设计画板"
            } else if other.contains("generate_image") {
                "云端生图"
            } else if other.contains("gallery") || other.contains("image") {
                "作品图库"
            } else if other.contains("prompt") {
                "提示词工坊"
            } else {
                "共创协作"
            }
        }
    }
}

fn normalize_category_key(raw: &str) -> Option<&'static str> {
    let key = raw.trim().to_ascii_lowercase();
    match key.as_str() {
        "video" | "视频" | "视频工坊" => Some("video"),
        "midi" | "编曲" | "配乐" | "编曲工坊" => Some("midi"),
        "storyboard" | "分镜" | "导演分镜" => Some("storyboard"),
        "canvas" | "画板" | "设计画板" => Some("canvas"),
        "gallery" | "图库" | "作品图库" | "生图" | "云端生图" => Some("gallery"),
        _ => None,
    }
}

fn entry_category(entry: &AgentActivityEntry) -> &'static str {
    if let Some(kind) = entry.target_kind.as_deref() {
        if let Some(cat) = normalize_category_key(kind) {
            return cat;
        }
    }
    let tool = entry.tool.trim().to_ascii_lowercase();
    if tool.contains("storyboard") {
        "storyboard"
    } else if tool.contains("video") || tool.contains("html_animation") {
        "video"
    } else if tool.contains("midi") || tool.contains("music") || tool.contains("audio") {
        "midi"
    } else if tool.contains("canvas") || tool.contains("design") {
        "canvas"
    } else if tool.contains("gallery") || tool.contains("image") || tool.contains("save_to_workspace")
    {
        "gallery"
    } else {
        "other"
    }
}

fn tool_badge_color(entry: &AgentActivityEntry) -> Color32 {
    match entry_category(entry) {
        "video" => theme::ACCENT,
        "midi" => theme::LAVENDER,
        "storyboard" => theme::WARN,
        "canvas" => Color32::from_rgb(138, 214, 245),
        "gallery" => theme::OK,
        _ => theme::DIM,
    }
}

fn source_display_label(source: &str) -> &'static str {
    match source.trim().to_ascii_lowercase().as_str() {
        "mcp-http" | "mcp" | "mcp-stdio" => "MCP",
        "agent-api" | "http-api" | "local-api" => "本机接口",
        "desktop" => "桌面端",
        _ => "本机接口",
    }
}

fn format_duration_cn(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} 毫秒")
    } else {
        let secs = ms as f64 / 1000.0;
        format!("{secs:.1} 秒")
    }
}

fn format_short_time(timestamp: &str) -> String {
    let trimmed = timestamp.trim();
    if let Some((_, after_t)) = trimmed.split_once('T') {
        let hhmmss: String = after_t
            .chars()
            .take_while(|ch| ch.is_ascii_digit() || *ch == ':')
            .take(8)
            .collect();
        if hhmmss.len() >= 5 {
            return hhmmss;
        }
    }
    if trimmed.len() >= 8 {
        trimmed.chars().take(8).collect()
    } else if trimmed.is_empty() {
        "刚刚".to_owned()
    } else {
        trimmed.to_owned()
    }
}

// ─────────────────────────────── 顶部浮标胶囊 ───────────────────────────────

/// 主顶栏「Agent 实况」浮标胶囊，附实时脉冲绿点与未读角标。
pub fn draw_agent_drawer_toggle_pill(ui: &mut egui::Ui, state: &mut AgentDrawerState) {
    let show_unread = !state.open && state.unread_count > 0;
    let unread_text = if state.unread_count > 99 {
        "99+".to_owned()
    } else {
        state.unread_count.to_string()
    };

    let label_galley = ui.painter().layout_no_wrap(
        "Agent 实况".to_owned(),
        FontId::proportional(theme::text::CAPTION),
        if state.open { theme::INK } else { theme::DIM },
    );
    let badge_w = if show_unread {
        let g = ui.painter().layout_no_wrap(
            unread_text.clone(),
            FontId::proportional(10.5),
            Color32::WHITE,
        );
        (g.size().x + 12.0).max(20.0)
    } else {
        0.0
    };

    let desired_w = 12.0 + 12.0 + 6.0 + label_galley.size().x + if show_unread { 6.0 + badge_w } else { 0.0 } + 12.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(desired_w, 30.0), Sense::click());
    let hov = theme::hover_progress(ui.ctx(), ("agent_drawer_pill", resp.id), resp.hovered())
        .clamp(0.0, 1.0);
    let painter = ui.painter();
    let radius = CornerRadius::same(15);

    let fill = if state.open {
        Color32::from_rgba_unmultiplied(132, 130, 242, (104.0 + 28.0 * hov) as u8)
    } else {
        Color32::from_rgba_unmultiplied(36, 35, 72, (132.0 + 48.0 * hov) as u8)
    };
    let stroke = if state.open {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(238, 234, 255, 190))
    } else if show_unread {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(142, 166, 255, 175))
    } else {
        Stroke::new(1.0_f32, theme::EDGE)
    };

    painter.rect_filled(rect, radius, fill);
    if state.open || hov > 0.05 {
        theme::paint_top_light(painter, rect, 15, if state.open { 0.9 } else { 0.45 * hov });
    }
    painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);

    // 实时脉冲指示点（仅抽屉展开+有活跃任务+窗口聚焦时呼吸重绘；其余状态静息不强制每帧刷新）
    let dot_center = pos2(rect.left() + 16.0, rect.center().y);
    let pulsing = state.open && state.has_active_tasks && !state.paused;
    paint_live_pulse_dot(ui, dot_center, !state.paused, pulsing);

    // 胶囊标题
    let text_x = dot_center.x + 11.0;
    painter.galley(
        pos2(text_x, rect.center().y - label_galley.size().y * 0.5),
        label_galley,
        if state.open { theme::INK } else { theme::DIM },
    );

    // 折叠态未读数字角标
    if show_unread {
        let badge_rect = Rect::from_center_size(
            pos2(rect.right() - 10.0 - badge_w * 0.5, rect.center().y),
            vec2(badge_w, 18.0),
        );
        painter.rect_filled(badge_rect, CornerRadius::same(9), theme::VIOLET);
        painter.rect_stroke(
            badge_rect,
            CornerRadius::same(9),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(245, 240, 255, 160)),
            StrokeKind::Inside,
        );
        painter.text(
            badge_rect.center(),
            Align2::CENTER_CENTER,
            &unread_text,
            FontId::proportional(10.5),
            Color32::WHITE,
        );
    }

    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if resp.clicked() {
        state.set_open(!state.open);
    }
}

// ─────────────────────────────── 右侧抽屉主入口 ───────────────────────────────

/// 渲染宽约 320px 的可折叠右侧「Agent 共创实况舱」月光磨砂玻璃抽屉。
pub fn draw_agent_drawer(
    ui: &mut egui::Ui,
    state: &mut AgentDrawerState,
    active_context_summary: &str,
) -> Vec<AgentDrawerAction> {
    let mut actions = Vec::new();
    if !state.open {
        return actions;
    }

    // 展开态实时清零未读角标
    state.unread_count = 0;

    let drawer_w = ui.available_width().clamp(280.0, 360.0);
    let drawer_h = ui.available_height().max(320.0);

    // 月光深色磨砂玻璃侧栏外壳
    let shell = egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(18, 19, 44, 218))
        .corner_radius(CornerRadius::same(theme::RADIUS_PANEL))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(220, 216, 255, 86),
        ))
        .inner_margin(Margin::same(14))
        .shadow(egui::epaint::Shadow {
            offset: [-6, 8],
            blur: 32,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(6, 6, 26, 175),
        })
        .show(ui, |ui| {
            ui.set_min_width((drawer_w - 28.0).max(240.0));
            ui.set_max_width((drawer_w - 28.0).max(240.0));
            ui.set_min_height((drawer_h - 28.0).max(280.0));

            // 1. 抽屉顶栏：标题 + 实时脉冲点 + 暂停/继续/刷新/清空/收起
            draw_drawer_header(ui, state, &mut actions);
            ui.add_space(theme::space::S);

            // 2. 「当前上下文速递」卡片
            draw_context_relay_card(ui, state, active_context_summary, &mut actions);
            ui.add_space(theme::space::S);

            // 3. 分类筛选胶囊栏
            draw_filter_capsules(ui, state);
            ui.add_space(theme::space::S);

            // 4. 中部独立滚动时间流（预留底部守护条空间）
            let footer_reserve = 48.0;
            let feed_h = (ui.available_height() - footer_reserve).max(120.0);
            draw_activity_feed(ui, state, feed_h, &mut actions);

            ui.add_space(theme::space::S);

            // 5. 底部守护条：40 步撤回承诺
            draw_undo_guard_footer(ui);
        });

    theme::paint_top_light(ui.painter(), shell.response.rect, theme::RADIUS_PANEL, 0.75);
    theme::refract_after(ui, shell.response.rect);

    actions
}

fn draw_drawer_header(
    ui: &mut egui::Ui,
    state: &mut AgentDrawerState,
    actions: &mut Vec<AgentDrawerAction>,
) {
    ui.horizontal(|ui| {
        let (dot_rect, _) = ui.allocate_exact_size(vec2(14.0, 20.0), Sense::hover());
        let pulsing = state.open && state.has_active_tasks && !state.paused;
        paint_live_pulse_dot(ui, dot_rect.center(), !state.paused, pulsing);

        ui.label(
            RichText::new("Agent 共创实况舱")
                .size(theme::text::TITLE)
                .color(theme::INK),
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let status_text = if state.paused { "已暂停" } else { "实时中" };
            let status_col = if state.paused { theme::WARN } else { theme::OK };
            ui.label(
                RichText::new(status_text)
                    .size(theme::text::MICRO)
                    .color(status_col),
            );
        });
    });

    ui.add_space(6.0);

    // 操作按钮行：暂停/继续、刷新、清空、收起
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let pause_label = if state.paused { "继续" } else { "暂停" };
        if drawer_tool_button(ui, pause_label, state.paused, theme::WARN).clicked() {
            state.paused = !state.paused;
        }
        if drawer_tool_button(ui, "刷新", false, theme::ACCENT).clicked() {
            actions.push(AgentDrawerAction::RefreshNow);
        }
        if drawer_tool_button(ui, "清空", false, theme::DIM).clicked() {
            state.entries.clear();
            state.unread_count = 0;
            actions.push(AgentDrawerAction::ClearHistory);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if drawer_tool_button(ui, "收起", false, theme::FAINT).clicked() {
                state.open = false;
                actions.push(AgentDrawerAction::CloseDrawer);
            }
        });
    });
}

fn draw_context_relay_card(
    ui: &mut egui::Ui,
    state: &AgentDrawerState,
    active_context_summary: &str,
    actions: &mut Vec<AgentDrawerAction>,
) {
    let summary_text = if active_context_summary.trim().is_empty() {
        "当前位于创作总览，切换工坊或选中工程后将在此实时汇总上下文。"
    } else {
        active_context_summary.trim()
    };

    let card = egui::Frame::new()
        .fill(theme::GLASS_HI)
        .corner_radius(CornerRadius::same(theme::RADIUS_CARD))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(230, 226, 255, 86),
        ))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (star_rect, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                theme::sparkle(ui.painter(), star_rect.center(), 5.5, theme::LAVENDER);
                ui.label(
                    RichText::new("当前上下文速递")
                        .size(theme::text::CAPTION)
                        .color(theme::INK),
                );
            });
            ui.add_space(6.0);

            theme::glass_sunken()
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(summary_text)
                            .size(theme::text::MICRO)
                            .color(theme::DIM),
                    );
                });

            ui.add_space(8.0);
            let btn_w = ui.available_width().max(120.0);
            if theme::primary_button(ui, "复制上下文给 Agent", true, vec2(btn_w, 30.0)).clicked() {
                actions.push(AgentDrawerAction::CopyContextForAgent);
            }

            if !state.copy_feedback.trim().is_empty() {
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(vec2(8.0, 12.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.0, theme::OK);
                    ui.label(
                        RichText::new(state.copy_feedback.trim())
                            .size(theme::text::MICRO)
                            .color(theme::OK),
                    );
                });
            }
        });
    theme::paint_top_light(ui.painter(), card.response.rect, theme::RADIUS_CARD, 0.55);
}

fn draw_filter_capsules(ui: &mut egui::Ui, state: &mut AgentDrawerState) {
    let matched_count = state
        .entries
        .iter()
        .filter(|e| state.matches_filter(e))
        .count();

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("动态筛选")
                .size(theme::text::MICRO)
                .color(theme::FAINT),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(format!("显示 {} / {} 条", matched_count, state.entries.len()))
                    .size(theme::text::MICRO)
                    .color(theme::FAINT),
            );
        });
    });
    ui.add_space(4.0);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
        for (key, label) in DRAWER_FILTER_CATEGORIES {
            let selected = if key.is_empty() {
                state.filter_tool.trim().is_empty()
            } else {
                normalize_category_key(&state.filter_tool) == Some(key)
            };
            if compact_filter_pill(ui, label, selected).clicked() {
                state.filter_tool = key.to_owned();
            }
        }
    });
}

fn draw_activity_feed(
    ui: &mut egui::Ui,
    state: &AgentDrawerState,
    feed_height: f32,
    actions: &mut Vec<AgentDrawerAction>,
) {
    let filtered: Vec<&AgentActivityEntry> = state
        .entries
        .iter()
        .filter(|e| state.matches_filter(e))
        .collect();

    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), feed_height),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt("agent_drawer_activity_feed")
                .auto_shrink([false, false])
                .max_height(feed_height)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());

                    if filtered.is_empty() {
                        theme::glass_sunken()
                            .inner_margin(Margin::same(14))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let empty_title = if state.entries.is_empty() {
                                    "等待 Agent 共创动态…"
                                } else {
                                    "当前分类暂无活动记录"
                                };
                                let empty_hint = if state.entries.is_empty() {
                                    "当 Agent 通过 MCP 或本机接口协助剪辑视频、谱写配乐、拆解分镜或绘制画板时，每一步操作都会在这里实时呈现。"
                                } else {
                                    "切换到「全部」分类即可浏览完整实况时间流。"
                                };
                                ui.label(
                                    RichText::new(empty_title)
                                        .size(theme::text::CAPTION)
                                        .color(theme::INK),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(empty_hint)
                                        .size(theme::text::MICRO)
                                        .color(theme::FAINT),
                                );
                            });
                        return;
                    }

                    for entry in filtered {
                        draw_activity_card(ui, entry, actions);
                        ui.add_space(theme::space::S);
                    }
                });
        },
    );
}

fn draw_activity_card(
    ui: &mut egui::Ui,
    entry: &AgentActivityEntry,
    actions: &mut Vec<AgentDrawerAction>,
) {
    let status_color = if entry.ok { theme::OK } else { theme::ERR };
    let tool_label = tool_display_label(&entry.tool);
    let tool_tone = tool_badge_color(entry);
    let source_label = source_display_label(&entry.source);
    let time_str = format_short_time(&entry.timestamp);
    let duration_str = format_duration_cn(entry.duration_ms);

    let card = egui::Frame::new()
        .fill(theme::GLASS)
        .corner_radius(CornerRadius::same(theme::RADIUS_SMALL))
        .stroke(Stroke::new(
            1.0_f32,
            if entry.ok {
                theme::EDGE
            } else {
                Color32::from_rgba_unmultiplied(theme::ERR.r(), theme::ERR.g(), theme::ERR.b(), 120)
            },
        ))
        .inner_margin(Margin {
            left: 12,
            right: 10,
            top: 9,
            bottom: 9,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            // 头部行：状态点 + 中文工具标签 + 来源徽章 + 时间
            ui.horizontal(|ui| {
                let (dot_rect, _) = ui.allocate_exact_size(vec2(9.0, 14.0), Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 3.4, status_color);

                paint_capsule_tag(ui, tool_label, tool_tone, true);
                paint_capsule_tag(ui, source_label, theme::FAINT, false);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(&time_str)
                            .size(theme::text::MICRO)
                            .color(theme::FAINT),
                    );
                });
            });

            ui.add_space(6.0);

            // 人话摘要正文
            ui.label(
                RichText::new(&entry.summary)
                    .size(theme::text::CAPTION)
                    .color(theme::INK),
            );

            ui.add_space(6.0);

            // 底部行：耗时与结果状态 + 「定位查看 →」跳转按钮
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("耗时 {duration_str}"))
                        .size(theme::text::MICRO)
                        .color(theme::FAINT),
                );
                if !entry.ok {
                    paint_capsule_tag(ui, "未成功", theme::ERR, false);
                }

                if let Some(target_kind) = entry.target_kind.as_deref().filter(|s| !s.trim().is_empty()) {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if jump_target_button(ui, "定位查看 →").clicked() {
                            actions.push(AgentDrawerAction::JumpToTarget {
                                target_kind: target_kind.to_owned(),
                                target_id: entry.target_id.clone(),
                            });
                        }
                    });
                }
            });
        });

    // 左侧 3px 成功/失败状态竖条（内缩避开圆角）
    let rect = card.response.rect;
    let bar_h = (rect.height() - 16.0).max(4.0);
    ui.painter().rect_filled(
        Rect::from_min_size(pos2(rect.left() + 1.0, rect.top() + 8.0), vec2(3.0, bar_h)),
        CornerRadius::same(2),
        status_color,
    );
}

fn draw_undo_guard_footer(ui: &mut egui::Ui) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(24, 34, 62, 165))
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(110, 224, 190, 90),
        ))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (icon_rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                paint_shield_glyph(ui.painter(), icon_rect.center(), theme::OK);
                ui.label(
                    RichText::new("所有 Agent 修改均支持 40 步撤回，随时可回退")
                        .size(theme::text::MICRO)
                        .color(theme::DIM),
                );
            });
        });
}

// ─────────────────────────────── 精致视觉小原语 ───────────────────────────────

/// 实时脉冲绿点（仅抽屉展开 + 有活跃后台任务 + 窗口聚焦时 80ms 脉动重绘；其余状态静息不强制每帧刷新）。
fn paint_live_pulse_dot(ui: &egui::Ui, center: egui::Pos2, listening: bool, pulsing: bool) {
    let painter = ui.painter();
    if listening {
        let focused = ui.ctx().input(|i| i.focused);
        if pulsing && focused {
            let t = ui.ctx().input(|i| i.time);
            let wave = ((t * 2.4).sin() as f32 * 0.5 + 0.5).clamp(0.0, 1.0);
            let halo_r = 4.2 + wave * 3.4;
            let halo_alpha = ((1.0 - wave * 0.65) * 95.0) as u8;
            painter.circle_filled(
                center,
                halo_r,
                Color32::from_rgba_unmultiplied(theme::OK.r(), theme::OK.g(), theme::OK.b(), halo_alpha),
            );
            painter.circle_filled(center, 3.6, theme::OK);
            painter.circle_filled(
                center + vec2(-0.8, -0.8),
                1.2,
                Color32::from_rgba_unmultiplied(255, 255, 255, 210),
            );
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        } else {
            // 静息监听态：静态柔和绿点，不触发后台 GPU/CPU 空转重绘
            painter.circle_filled(
                center,
                5.2,
                Color32::from_rgba_unmultiplied(theme::OK.r(), theme::OK.g(), theme::OK.b(), 44),
            );
            painter.circle_filled(center, 3.5, theme::OK);
            painter.circle_filled(
                center + vec2(-0.8, -0.8),
                1.1,
                Color32::from_rgba_unmultiplied(255, 255, 255, 190),
            );
        }
    } else {
        painter.circle_filled(
            center,
            5.0,
            Color32::from_rgba_unmultiplied(theme::WARN.r(), theme::WARN.g(), theme::WARN.b(), 36),
        );
        painter.circle_filled(center, 3.4, theme::WARN);
    }
}

/// 手绘简约矢量守护盾牌图标（零依赖外部字体）。
fn paint_shield_glyph(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    let pts = vec![
        pos2(center.x, center.y - 5.5),
        pos2(center.x + 4.5, center.y - 3.6),
        pos2(center.x + 3.8, center.y + 1.5),
        pos2(center.x, center.y + 5.5),
        pos2(center.x - 3.8, center.y + 1.5),
        pos2(center.x - 4.5, center.y - 3.6),
    ];
    painter.add(egui::Shape::convex_polygon(
        pts,
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 36),
        Stroke::new(1.1_f32, color),
    ));
}

fn drawer_tool_button(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    tone: Color32,
) -> egui::Response {
    let text_col = if active { theme::INK } else { theme::DIM };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::MICRO),
        text_col,
    );
    let size = vec2(galley.size().x + 16.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if active {
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 64)
    } else if resp.hovered() {
        theme::GLASS_HI
    } else {
        theme::GLASS_LO
    };
    let stroke = if active {
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 170),
        )
    } else {
        Stroke::new(1.0_f32, theme::EDGE)
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(8), fill);
    ui.painter()
        .rect_stroke(rect, CornerRadius::same(8), stroke, StrokeKind::Inside);
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        text_col,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn compact_filter_pill(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let text_col = if selected { theme::INK } else { theme::DIM };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::MICRO),
        text_col,
    );
    let size = vec2(galley.size().x + 14.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if selected {
        Color32::from_rgba_unmultiplied(134, 126, 240, 108)
    } else if resp.hovered() {
        theme::GLASS_HI
    } else {
        theme::GLASS_LO
    };
    let stroke = if selected {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(236, 232, 255, 175))
    } else {
        Stroke::new(1.0_f32, theme::EDGE)
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(11), fill);
    ui.painter()
        .rect_stroke(rect, CornerRadius::same(11), stroke, StrokeKind::Inside);
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        text_col,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn paint_capsule_tag(ui: &mut egui::Ui, label: &str, tone: Color32, filled: bool) {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(10.5),
        if filled { theme::INK } else { tone },
    );
    let size = vec2(galley.size().x + 10.0, 18.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(6),
        Color32::from_rgba_unmultiplied(
            tone.r(),
            tone.g(),
            tone.b(),
            if filled { 44 } else { 22 },
        ),
    );
    if filled {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 125),
            ),
            StrokeKind::Inside,
        );
    }
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        if filled { theme::INK } else { tone },
    );
}

fn jump_target_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::MICRO),
        theme::ACCENT,
    );
    let size = vec2(galley.size().x + 14.0, 21.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if resp.hovered() {
        Color32::from_rgba_unmultiplied(theme::ACCENT.r(), theme::ACCENT.g(), theme::ACCENT.b(), 58)
    } else {
        Color32::from_rgba_unmultiplied(theme::ACCENT.r(), theme::ACCENT.g(), theme::ACCENT.b(), 28)
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(10), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(
                theme::ACCENT.r(),
                theme::ACCENT.g(),
                theme::ACCENT.b(),
                if resp.hovered() { 195 } else { 115 },
            ),
        ),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        if resp.hovered() {
            theme::INK
        } else {
            theme::ACCENT
        },
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(seq: u64, tool: &str, target_kind: Option<&str>) -> AgentActivityEntry {
        AgentActivityEntry {
            id: format!("evt-{seq}"),
            seq,
            timestamp: format!("2026-12-03T12:00:{:02}Z", seq % 60),
            source: "mcp-http".to_owned(),
            tool: tool.to_owned(),
            action: "edit".to_owned(),
            summary: format!("第 {seq} 次共创操作"),
            target_kind: target_kind.map(str::to_owned),
            target_id: target_kind.map(|_| format!("target-{seq}")),
            ok: true,
            duration_ms: 42,
        }
    }

    #[test]
    fn ingest_deduplicates_by_seq_orders_descending_and_tracks_unread() {
        let mut state = AgentDrawerState::default();
        assert!(!state.open);
        assert_eq!(state.unread_count, 0);

        // 折叠态收到 2 条新记录 -> unread_count 累加为 2
        state.ingest_entries(
            2,
            vec![
                make_entry(1, "studio_video_project", Some("video")),
                make_entry(2, "studio_midi_project", Some("midi")),
            ],
        );
        assert_eq!(state.latest_seq, 2);
        assert_eq!(state.entries.len(), 2);
        assert_eq!(state.entries[0].seq, 2);
        assert_eq!(state.entries[1].seq, 1);
        assert_eq!(state.unread_count, 2);

        // 重复推送 seq=2 与新记录 seq=3 -> 仅 seq=3 计入未读，总数变 3
        state.ingest_entries(
            3,
            vec![
                make_entry(2, "studio_midi_project", Some("midi")),
                make_entry(3, "studio_storyboard", Some("storyboard")),
            ],
        );
        assert_eq!(state.entries.len(), 3);
        assert_eq!(state.entries[0].seq, 3);
        assert_eq!(state.unread_count, 3);

        // 展开后未读清零，展开态下继续合入新记录也保持未读为 0
        state.set_open(true);
        assert_eq!(state.unread_count, 0);
        state.ingest_entries(4, vec![make_entry(4, "studio_generate_image", Some("gallery"))]);
        assert_eq!(state.entries.len(), 4);
        assert_eq!(state.entries[0].seq, 4);
        assert_eq!(state.unread_count, 0);
    }

    #[test]
    fn ingest_caps_history_at_200_keeping_latest_entries() {
        let mut state = AgentDrawerState::default();
        let batch: Vec<AgentActivityEntry> = (1..=260u64)
            .map(|seq| make_entry(seq, "studio_video_project", Some("video")))
            .collect();
        state.ingest_entries(260, batch);

        assert_eq!(state.entries.len(), MAX_DRAWER_ENTRIES);
        assert_eq!(state.entries.first().expect("latest").seq, 260);
        assert_eq!(state.entries.last().expect("oldest kept").seq, 61);
        assert_eq!(state.unread_count, MAX_DRAWER_ENTRIES);
    }

    #[test]
    fn tool_display_label_maps_known_and_fallback_tools_to_simplified_chinese() {
        assert_eq!(
            AgentDrawerState::tool_display_label("studio_video_project"),
            "视频工坊"
        );
        assert_eq!(
            AgentDrawerState::tool_display_label("studio_midi_project"),
            "编曲工坊"
        );
        assert_eq!(
            AgentDrawerState::tool_display_label("studio_storyboard"),
            "导演分镜"
        );
        assert_eq!(
            AgentDrawerState::tool_display_label("studio_canvas_write"),
            "设计画板"
        );
        assert_eq!(
            AgentDrawerState::tool_display_label("studio_canvas_design"),
            "设计画板"
        );
        assert_eq!(
            AgentDrawerState::tool_display_label("studio_generate_image"),
            "云端生图"
        );
        assert_eq!(
            AgentDrawerState::tool_display_label("studio_gallery"),
            "作品图库"
        );
        assert_eq!(
            AgentDrawerState::tool_display_label("unknown_future_tool"),
            "共创协作"
        );

        // 验证分类过滤
        let mut state = AgentDrawerState::default();
        state.filter_tool = "分镜".to_owned();
        assert!(state.matches_filter(&make_entry(1, "studio_storyboard", Some("storyboard"))));
        assert!(!state.matches_filter(&make_entry(2, "studio_midi_project", Some("midi"))));
    }

    #[test]
    fn activity_entry_deserializes_core_camel_case_json_with_optional_targets() {
        let raw_with_target = serde_json::json!({
            "id": "act-001",
            "seq": 18,
            "timestamp": "2026-12-03T14:22:10Z",
            "source": "mcp-http",
            "tool": "studio_storyboard",
            "action": "assemble",
            "summary": "已将 5 镜分镜工程一键装配为视频与原创配乐",
            "targetKind": "video",
            "targetId": "vp-009",
            "ok": true,
            "durationMs": 145
        });
        let parsed: AgentActivityEntry =
            serde_json::from_value(raw_with_target).expect("deserialize entry with target");
        assert_eq!(parsed.seq, 18);
        assert_eq!(parsed.target_kind.as_deref(), Some("video"));
        assert_eq!(parsed.target_id.as_deref(), Some("vp-009"));
        assert_eq!(parsed.duration_ms, 145);

        // 省略 targetKind / targetId 时也能顺利反序列化，且序列化时同样省略 None
        let raw_without_target = serde_json::json!({
            "id": "act-002",
            "seq": 19,
            "timestamp": "2026-12-03T14:22:12Z",
            "source": "agent-api",
            "tool": "studio_video_project",
            "action": "undo",
            "summary": "撤回上一次转场编辑",
            "ok": true,
            "durationMs": 9
        });
        let parsed2: AgentActivityEntry =
            serde_json::from_value(raw_without_target).expect("deserialize entry without target");
        assert!(parsed2.target_kind.is_none());
        assert!(parsed2.target_id.is_none());

        let reencoded = serde_json::to_value(&parsed2).expect("re-serialize");
        let obj = reencoded.as_object().expect("json object");
        assert!(obj.contains_key("durationMs"));
        assert!(!obj.contains_key("duration_ms"));
        assert!(!obj.contains_key("targetKind"));
        assert!(!obj.contains_key("targetId"));
    }

    #[test]
    fn headless_egui_renders_toggle_pill_and_open_drawer_feed() {
        let ctx = egui::Context::default();
        let mut state = AgentDrawerState::default();
        state.ingest_entries(
            2,
            vec![
                make_entry(1, "studio_video_project", Some("video")),
                make_entry(2, "studio_storyboard", Some("storyboard")),
            ],
        );
        assert_eq!(state.unread_count, 2);

        // 1) 折叠态渲染顶栏脉冲胶囊 + 抽屉空返回
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::TopBottomPanel::top("test_top").show(ctx, |ui| {
                draw_agent_drawer_toggle_pill(ui, &mut state);
            });
            egui::CentralPanel::default().show(ctx, |ui| {
                let actions = draw_agent_drawer(ui, &mut state, "当前页：导演分镜台");
                assert!(actions.is_empty());
            });
        });

        // 2) 展开态渲染完整 320px 抽屉，未读数自动清零
        state.set_open(true);
        state.copy_feedback = "已复制上下文".to_owned();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::SidePanel::right("test_agent_drawer")
                .exact_width(AGENT_DRAWER_WIDTH)
                .show(ctx, |ui| {
                    let actions =
                        draw_agent_drawer(ui, &mut state, "当前页：导演分镜台 · 工程：月夜序章");
                    assert!(actions.is_empty());
                });
        });
        assert_eq!(state.unread_count, 0);
    }
}
