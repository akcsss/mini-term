//! 悬停缩略图两张卡(`src/components/ProjectPanePreview.tsx` + `PaneTabPreview.tsx`)。
//!
//! - **项目行卡**:悬停项目列表某一行 250ms 后弹出,按该项目的 `SplitNode` 树
//!   等比嵌套排布出「微缩布局拼图」,每个分屏叶子画 active tab 的画面,隐藏 tab
//!   以 `+N` 徽章示数并附其中最高优先级的状态点。开闸权在调用方
//!   ([`has_ai_pane`]):只有跑着 AI 会话的项目才弹 —— 卡要回答的是「AI 在别的
//!   项目里跑到哪一步了」,普通 shell 项目不该被一张 520px 的卡打断视线。
//! - **tab 卡**:悬停**非激活** tab 250ms 后弹出,单格版、**不做 AI 开闸**
//!   (隐藏 tab 的内容无论跑不跑 AI 都同样不可见)。
//!
//! 两张卡都是**纯展示**:容器一律不带 `.id()` → 没有 hitbox → 不参与命中,
//! 等价于原版的 `pointer-events: none`。画面本身走
//! [`mt_ui::MiniTerminalElement`](mt_ui::MiniTerminalElement)(只读快照,不接
//! 输入、不接滚动、不动 grid 尺寸),缓存与失效见那边的模块注释。
//!
//! # 与原版的三处刻意偏差
//!
//! 1. **拼图分格用像素算,不用 `flex-grow`**:gpui 的 `Styled` 没有「设任意
//!    grow 系数」的口子(只有 `flex_grow()` = 1)。好在卡的尺寸是定值,直接
//!    按比例把像素分下去([`split_child_sizes`]),结果与原版的 `flexGrow: size`
//!    等价且可单测。
//! 2. **「已断开」判据取 [`AppStore::is_pty_exited`]**,那是本批新补的
//!    `exitedPtyIds` 等价物(`pty-exit` 登记),与原版同一时机同一集合。
//! 3. 原版卡上的 `menuPopIn`(淡入 + 上移)**换成了裁剪窗展开**([`HoverCard`]):
//!    卡里的内容从第一帧起就按最终尺寸排好,只是被一个从触发它的 tab / 项目行那一侧
//!    长出来的裁剪窗露出来([`crate::popover_reveal::reveal_frame`]),收起反向播完再卸。
//!    不淡入(从 0 起的不透明度读作「闪一下」,用户否掉)、也不缩放(缩放在 gpui 里只能
//!    改尺寸,而卡里的 `MiniTerminalElement` 会跟着每帧反解一次字号)。
//!
//! # 开合与换卡([`HoverCard`])
//!
//! 只有**第一次**弹出播展开;卡还开着(或正在收)时鼠标扫到相邻目标,不再等 250ms、
//! 也不重播开合:内容当场换成新目标的,卡身从旧锚点短促地滑到新锚点
//! ([`mt_ui::motion::LIST_REFLOW`])。移开整片目标才收起。

use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, Bounds, Div, FontWeight, Hsla, IntoElement, ParentElement, Pixels, Point,
    SharedString, Size, Styled, Window, div, prelude::FluentBuilder, px, relative, size,
};
use mt_app_core::agent_session::{
    AgentPanePreviewSnapshot, AgentRunStatus, AgentSessionId, ApprovalPreviewKind,
    LiveActivityPreview, PendingPreview, PreviewDensity, PreviewDiffStats, PreviewEntry,
    PreviewFooter, RunCategory, ToolStatus, TurnStatus, build_agent_pane_preview,
    format_run_duration_secs, format_tool_duration, format_turn_elapsed,
};
use mt_terminal::TerminalEmulator;
use mt_ui::icons::{AiVendor, BrandIcon, StatusDot, StatusKind};
use mt_ui::{MiniTerminalElement, TerminalStyle, TerminalTheme};

use crate::agent_session::icons::{
    ICON_BRAIN, ICON_CHECK, ICON_CIRCLE_ALERT, ICON_CLOSE, ICON_DIFF, ICON_GOAL, ICON_IMAGE,
    ICON_LIST_CHECKS, ICON_MESSAGE_QUESTION, ICON_PAPERCLIP, ICON_SHIELD_QUESTION,
    ICON_TRIANGLE_ALERT, icon, run_category_icon, tool_category_icon,
};
use crate::agent_session::theme::ChatTokens;
use crate::agent_session::tool_words::{
    run_call_counts_text, run_headline_text, tool_row_verb_text,
};
use crate::i18n::{t, tr};
use crate::popover_reveal::{Chrome, RevealFrameState, RevealState, ShadowMode};
use crate::store::AppStore;
use crate::tree::{PaneState, SplitDirection, SplitNode, StatusLight};
use crate::ui;

/// 悬停到弹出的延迟(`ProjectList.tsx:472` / `PaneGroup.tsx:254` 的 250ms)。
/// **是交互延迟不是动画**,不受「减少动画」影响。
pub const HOVER_DELAY_MS: u64 = 250;

/// 项目行卡宽度(`ProjectPanePreview.tsx:34` 的 `CARD_WIDTH`)。
pub const CARD_WIDTH: f32 = 520.0;
/// 拼图区固定高(同文件 `BOARD_HEIGHT`):约合终端区 3:2 观感。
pub const BOARD_HEIGHT: f32 = 340.0;
/// tab 卡尺寸(`PaneTabPreview.tsx:21-22`)。
pub const TAB_CARD_WIDTH: f32 = 380.0;
pub const TAB_CARD_HEIGHT: f32 = 232.0;

/// 卡片贴着触发点的间距(原版 `anchorRect.right + 8` / `bottom + 6`)。
const CARD_GAP: f32 = 8.0;
/// 拼图里相邻格子的缝(原版 `gap-[2px]`)。
const BOARD_GAP: f32 = 2.0;
/// 拼图区内边距(原版 `p-2`)。
const BOARD_PAD: f32 = 8.0;

// ─── 开闸判定(与项目行的 AI 品牌堆叠同一把尺子) ───────────────

/// 项目里有没有「显示 AI 会话」的 pane —— 项目行卡的开闸条件
/// (`ProjectList.tsx:137` 的 `hasAiPane`,短路版)。
///
/// 与行上的 AI 品牌堆叠同判据,于是「行上亮着图标 → 悬停才有预览」一眼可预期。
pub fn has_ai_pane(layout: Option<&SplitNode>, auto_resume: bool) -> bool {
    layout
        .map(|l| l.panes().iter().any(|p| p.shows_ai_session(auto_resume)))
        .unwrap_or(false)
}

/// 隐藏 tab 里最要紧的一档(`ProjectPanePreview.tsx:89-91`)。
///
/// 按显示档位取最高([`StatusLight`],含第五档「等你处理」)—— 与 tab 栏同一把尺子:
/// 隐藏 tab 里有个在等授权的,徽章上就该是叹号,而不是绿勾或转圈。
pub fn hidden_top_status(hidden: &[&PaneState]) -> Option<StatusLight> {
    hidden.iter().map(|p| p.light()).max()
}

/// 按比例把主轴长度分给子节点(原版的 `flexGrow: sizes[i]` + `gap-[2px]`)。
///
/// `sizes` 与子节点数对不上 / 含非正值时**均分** —— 与
/// `terminal_area::split_fractions` 同一条处置(旧配置、塌陷过一次的树)。
pub fn split_child_sizes(total: f32, sizes: &[f64], count: usize, gap: f32) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    let usable = sizes.len() == count && sizes.iter().all(|s| s.is_finite() && *s > 0.0);
    let fractions: Vec<f64> = if usable {
        let sum: f64 = sizes.iter().sum();
        sizes.iter().map(|s| s / sum).collect()
    } else {
        vec![1.0 / count as f64; count]
    };
    let inner = (total - gap * (count.saturating_sub(1)) as f32).max(0.0);
    fractions
        .into_iter()
        .map(|f| (inner as f64 * f) as f32)
        .collect()
}

// ─── 快照 ────────────────────────────────────────────────────────

/// GUI Agent 会话在悬停缩略图里的只读微缩对话快照。
#[derive(Clone)]
pub struct AgentPanePreview {
    pub snapshot: AgentPanePreviewSnapshot,
    pub chat_contrast: u32,
}

/// 一个微缩格子要画的东西。渲染前从 store 抠出来 —— `store.read(cx)` 的借用
/// 活不过元素构造(与 `project_list::Row` 同一条理由)。
#[derive(Clone)]
pub struct MiniPaneInfo {
    pub pane_id: String,
    pub label: String,
    /// 状态灯档位(四态 + attention,与 tab 栏同口径)。
    pub light: StatusLight,
    /// 该显示 AI 品牌图标吗(`paneShowsAiSession`)。
    pub vendor: Option<AiVendor>,
    pub shows_ai: bool,
    /// `None` = 这个 pane 从没起过 PTY(画「未启动」占位),或是 GUI Agent 会话。
    pub grid: Option<(Arc<TerminalEmulator>, TerminalTheme)>,
    /// 非终端 GUI Agent 会话的摘要预览(`Some` 时优先于 `grid` 展示)。
    pub agent_preview: Option<AgentPanePreview>,
    /// PTY 已退出 → 盖「已断开」遮罩。
    pub exited: bool,
    /// 同叶子的其余 tab 数(`+N` 徽章)。
    pub hidden_count: usize,
    /// 隐藏 tab 里最高的一档(idle 不画)。
    pub hidden_top: Option<StatusLight>,
}

/// 微缩布局树(`SplitNode` 的展示侧投影)。
#[derive(Clone)]
pub enum MiniLayout {
    Leaf(Box<MiniPaneInfo>),
    Split {
        vertical: bool,
        sizes: Vec<f64>,
        children: Vec<MiniLayout>,
    },
}

/// 从 store 抠一棵微缩布局树。
pub fn snapshot_layout(
    node: &SplitNode,
    project_id: &str,
    store: &AppStore,
    auto_resume: bool,
    cx: &App,
) -> Option<MiniLayout> {
    match node {
        SplitNode::Leaf {
            panes,
            active_pane_id,
            ..
        } => {
            let active = panes
                .iter()
                .find(|p| &p.id == active_pane_id)
                .or_else(|| panes.first())?;
            let hidden: Vec<&PaneState> = panes.iter().filter(|p| p.id != active.id).collect();
            Some(MiniLayout::Leaf(Box::new(snapshot_pane(
                active,
                project_id,
                hidden.len(),
                hidden_top_status(&hidden),
                store,
                auto_resume,
                cx,
            ))))
        }
        SplitNode::Split {
            direction,
            children,
            sizes,
            ..
        } => Some(MiniLayout::Split {
            vertical: *direction == SplitDirection::Vertical,
            sizes: sizes.clone(),
            children: children
                .iter()
                .filter_map(|c| snapshot_layout(c, project_id, store, auto_resume, cx))
                .collect(),
        }),
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn snapshot_agent_preview(store: &AppStore, id: &AgentSessionId) -> Option<AgentPanePreview> {
    let state = store.agent_manager().snapshot(id)?;
    let snapshot = build_agent_pane_preview(&state, now_unix_ms());
    Some(AgentPanePreview {
        snapshot,
        chat_contrast: store.chat_contrast(),
    })
}

/// 单个 pane 的快照(tab 卡直接用这一条)。
#[allow(clippy::too_many_arguments)]
/// 卡上的名字走 store 的三级口径(自定义名 > 远程连接名 > shell 名),
/// 所以要 `project_id` —— 远程那一档得查连接表。
pub fn snapshot_pane(
    pane: &PaneState,
    project_id: &str,
    hidden_count: usize,
    hidden_top: Option<StatusLight>,
    store: &AppStore,
    auto_resume: bool,
    cx: &App,
) -> MiniPaneInfo {
    let agent_preview = pane
        .agent_session_id
        .as_ref()
        .and_then(|sid| snapshot_agent_preview(store, sid));
    let grid = pane.pty_id.and_then(|id| store.terminal(id)).map(|entity| {
        let pane = entity.read(cx);
        (pane.emulator(), pane.theme().clone())
    });
    let shows_ai = pane.shows_ai_session(auto_resume);
    MiniPaneInfo {
        pane_id: pane.id.clone(),
        // 与 tab 栏同一口径(自定义名 > 远程连接名 > shell 名)
        label: store.pane_display_label(project_id, pane),
        light: pane.light(),
        // tab 上那条口径:CLI 名直取,其余走词匹配
        vendor: pane.ai_agent().and_then(|agent| {
            AiVendor::from_session_type(agent).or_else(|| AiVendor::infer(Some(agent), None))
        }),
        shows_ai,
        grid,
        agent_preview,
        exited: pane.pty_id.map(|id| store.is_pty_exited(id)).unwrap_or(false),
        hidden_count,
        hidden_top: hidden_top.filter(|light| *light != StatusLight::Idle),
    }
}

// ─── 渲染 ────────────────────────────────────────────────────────

/// 终端画面本体(GUI 会话画微缩对话画布;缺终端时是「未启动」占位)。
///
/// `has_overlay_label_bar`:
/// - `false`（Tab 悬浮单卡）：顶部无覆盖条，贴顶 0 留白渲染紧凑会话头；
/// - `true`（项目列表拼图 `mini_pane`）：顶部已有 20px `label_bar`，让出顶边并省略重复头部。
fn mini_screen(
    info: &MiniPaneInfo,
    style: &TerminalStyle,
    area: Size<Pixels>,
    has_overlay_label_bar: bool,
) -> AnyElement {
    if let Some(preview) = info.agent_preview.as_ref() {
        return render_agent_mini_screen(info, preview, style, area, has_overlay_label_bar);
    }
    match info.grid.as_ref() {
        Some((emulator, theme)) => div()
            .absolute()
            .top_0()
            .left_0()
            .w(area.width)
            .h(area.height)
            .child(MiniTerminalElement::new(
                SharedString::from(format!("mini-term-{}", info.pane_id)),
                emulator.clone(),
                style.clone(),
                theme.clone(),
            ))
            .into_any_element(),
        None => div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .text_size(ui::font_px(11.0))
            .text_color(ui::text_muted())
            .child(t("projectList", "preview.notStarted"))
            .into_any_element(),
    }
}

// ─── GUI Agent 微缩对话画布 ──────────────────────────────────────

/// 组合顶栏身份文案：模型名若已包含驱动前缀（如「Claude Sonnet」）则不重复拼接。
fn format_agent_header_model<'a>(driver: &'a str, model: Option<&'a str>) -> Option<&'a str> {
    let model = model.map(str::trim).filter(|m| !m.is_empty())?;
    let drv_lower = driver.to_ascii_lowercase();
    let mdl_lower = model.to_ascii_lowercase();
    if mdl_lower == drv_lower {
        None
    } else {
        Some(model)
    }
}

fn agent_status_label(status: AgentRunStatus) -> &'static str {
    match status {
        AgentRunStatus::Detached => t("agentSession", "statusDetached"),
        AgentRunStatus::Connecting => t("agentSession", "statusConnecting"),
        AgentRunStatus::Idle => t("agentSession", "statusIdle"),
        AgentRunStatus::Working => t("agentSession", "statusWorking"),
        AgentRunStatus::Stopping => t("agentSession", "statusStopping"),
        AgentRunStatus::Error => t("agentSession", "statusError"),
    }
}

fn small_status_dot(kind: StatusKind, color: Hsla, contrast: Hsla, size_px: f32) -> StatusDot {
    StatusDot::new(kind)
        .size(px(size_px))
        .color(color)
        .contrast(contrast)
}

fn render_agent_mini_screen(
    info: &MiniPaneInfo,
    preview: &AgentPanePreview,
    style: &TerminalStyle,
    area: Size<Pixels>,
    has_overlay_label_bar: bool,
) -> AnyElement {
    let snap = &preview.snapshot;
    let tokens = ChatTokens::resolve_with(false, preview.chat_contrast);
    let density = PreviewDensity::for_area(f32::from(area.width), f32::from(area.height));
    let vendor = Some(crate::agent_session::driver_vendor(snap.driver)).or(info.vendor);
    let mono = style.font_family.clone();

    let mut root = div()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(tokens.canvas_solid)
        .when(has_overlay_label_bar, |el| el.pt(px(20.0)));

    if density == PreviewDensity::Micro {
        return root
            .child(render_agent_micro_body(snap, tokens, &mono))
            .into_any_element();
    }

    // Tab 悬浮单卡画完整紧凑顶栏；项目拼图已带顶部 label_bar，省去重复顶栏以留出对话空间
    if !has_overlay_label_bar {
        root = root.child(render_agent_header(info, snap, vendor, tokens, &mono));
    }

    // 中间微缩对话画布
    let canvas_body = if snap.is_empty_chat() {
        render_agent_empty_canvas(snap, vendor, tokens, density)
    } else {
        render_agent_entries(snap, tokens, &mono, density)
    };
    root = root.child(canvas_body);

    // 固定贴底的高优先级状态 / 活动 / 元信息栏
    root = root.child(render_agent_footer(
        snap,
        tokens,
        &mono,
        density,
        has_overlay_label_bar,
    ));

    root.into_any_element()
}

fn render_agent_header(
    info: &MiniPaneInfo,
    snap: &AgentPanePreviewSnapshot,
    vendor: Option<AiVendor>,
    tokens: ChatTokens,
    mono: &SharedString,
) -> AnyElement {
    let driver = snap.driver.label();
    let model = format_agent_header_model(driver, snap.model_label.as_deref());
    let model_has_driver = model
        .map(|m| m.to_ascii_lowercase().starts_with(&driver.to_ascii_lowercase()))
        .unwrap_or(false);

    let (status_text, status_color) = if snap.footer.is_attention() {
        let label = match &snap.footer {
            PreviewFooter::Pending(PendingPreview::PlanApproval { .. }) => {
                t("agentSession", "promptReviewPlan").to_string()
            }
            PreviewFooter::Pending(PendingPreview::UserQuestion { .. })
            | PreviewFooter::AsyncQuestion { .. } => {
                t("agentSession", "waitingQuestion").to_string()
            }
            _ => t("agentSession", "waitingApproval").to_string(),
        };
        (Some(label), ui::color_attention())
    } else if snap.footer.is_error() {
        (
            Some(t("agentSession", "statusError").to_string()),
            ui::color_error(),
        )
    } else if snap.status == AgentRunStatus::Working {
        (
            Some(t("agentSession", "statusWorking").to_string()),
            ui::color_ai_working(),
        )
    } else if snap.status == AgentRunStatus::Idle && snap.turn_count > 0 {
        // 空闲且已有对话时，左侧绿勾与底栏耗时已足够表达状态，顶栏只留轮次更清爽
        (None, tokens.text_muted)
    } else {
        (
            Some(agent_status_label(snap.status).to_string()),
            tokens.text_muted,
        )
    };

    let mut left = div()
        .flex()
        .items_center()
        .gap(px(5.0))
        .min_w(px(0.0))
        .flex_1()
        .overflow_hidden()
        .child(small_status_dot(
            ui::status_kind(info.light),
            ui::status_color(info.light),
            tokens.card_bg,
            10.5,
        ))
        .child(
            BrandIcon::new(vendor)
                .size(px(12.0))
                .color(tokens.text_strong),
        );

    if let Some(m) = model {
        if model_has_driver {
            left = left.child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(ui::font_px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.text_strong)
                    .child(m.to_string()),
            );
        } else {
            left = left
                .child(
                    div()
                        .flex_none()
                        .text_size(ui::font_px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.text_strong)
                        .child(driver),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(ui::font_px(10.0))
                        .text_color(tokens.text_hint)
                        .child("·"),
                )
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(ui::font_px(10.0))
                        .text_color(tokens.text_muted)
                        .child(m.to_string()),
                );
        }
    } else {
        left = left.child(
            div()
                .min_w(px(0.0))
                .truncate()
                .text_size(ui::font_px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.text_strong)
                .child(driver),
        );
    }

    let mut right = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.0))
        .text_size(ui::font_px(9.5));

    if snap.has_active_goal {
        right = right.child(icon(ICON_GOAL, 10.0, tokens.theme_accent));
    }

    if let Some(label) = status_text {
        right = right.child(
            div()
                .font_weight(if snap.footer.is_attention() || snap.footer.is_error() {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(status_color)
                .child(label),
        );
    }

    if snap.turn_count > 0 {
        right = right.child(
            div()
                .font_family(mono.clone())
                .text_color(tokens.text_hint)
                .child(format!("#{}", snap.turn_count)),
        );
    }

    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(10.0))
        .py(px(5.5))
        .bg(tokens.card_bg)
        .border_b_1()
        .border_color(tokens.border_soft)
        .child(left)
        .child(right)
        .into_any_element()
}

fn render_agent_empty_canvas(
    snap: &AgentPanePreviewSnapshot,
    vendor: Option<AiVendor>,
    tokens: ChatTokens,
    density: PreviewDensity,
) -> AnyElement {
    let mut box_el = div()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .px(px(14.0))
        .overflow_hidden()
        .child(
            div()
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(tokens.muted_bg)
                .border_1()
                .border_color(tokens.border_soft)
                .child(
                    BrandIcon::new(vendor)
                        .size(px(14.0))
                        .color(tokens.text_strong),
                ),
        )
        .child(
            div()
                .text_size(ui::font_px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.text_body)
                .child(tr!(
                    "agentSession",
                    "emptyTitle",
                    agent = snap.driver.label()
                )),
        );

    if density == PreviewDensity::Full {
        box_el = box_el.child(
            div()
                .text_size(ui::font_px(9.5))
                .text_color(tokens.text_muted)
                .child(t("agentSession", "emptyHint")),
        );
    }

    box_el.into_any_element()
}

fn render_agent_entries(
    snap: &AgentPanePreviewSnapshot,
    tokens: ChatTokens,
    mono: &SharedString,
    density: PreviewDensity,
) -> AnyElement {
    let mut canvas = div()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .gap(px(if density == PreviewDensity::Full { 5.5 } else { 4.0 }))
        .px(px(if density == PreviewDensity::Full { 10.0 } else { 7.0 }))
        .py(px(if density == PreviewDensity::Full { 7.0 } else { 5.0 }))
        .overflow_hidden();

    match density {
        PreviewDensity::Full => {
            for entry in &snap.entries {
                canvas = canvas.child(render_agent_entry(entry, tokens, mono, density));
            }
        }
        PreviewDensity::Compact => {
            // 中等分屏格去掉淡色上文承接，保留用户气泡 + 最末一条主要进展
            let user = snap
                .entries
                .iter()
                .find(|e| matches!(e, PreviewEntry::UserBubble { .. }));
            let latest_output = snap.entries.iter().rev().find(|e| {
                !matches!(
                    e,
                    PreviewEntry::PreviousContext { .. } | PreviewEntry::UserBubble { .. }
                )
            });
            if let Some(u) = user {
                canvas = canvas.child(render_agent_entry(u, tokens, mono, density));
            }
            if let Some(out) = latest_output {
                canvas = canvas.child(render_agent_entry(out, tokens, mono, density));
            }
        }
        PreviewDensity::Micro => {}
    }

    canvas.into_any_element()
}

fn render_agent_entry(
    entry: &PreviewEntry,
    tokens: ChatTokens,
    mono: &SharedString,
    density: PreviewDensity,
) -> AnyElement {
    match entry {
        PreviewEntry::PreviousContext { text } => div()
            .flex_none()
            .pl(px(6.0))
            .border_l_2()
            .border_color(tokens.border_soft)
            .text_size(ui::font_px(9.5))
            .line_height(relative(1.35))
            .text_color(tokens.text_hint)
            .max_h(px(27.0))
            .overflow_hidden()
            .child(text.clone())
            .into_any_element(),

        PreviewEntry::UserBubble {
            text,
            attachment_count,
            image_count,
        } => {
            let mut bubble = div()
                .max_w(relative(0.86))
                .px(px(8.0))
                .py(px(4.5))
                .rounded(px(8.0))
                .bg(tokens.user_bubble_bg)
                .border_1()
                .border_color(tokens.user_bubble_border)
                .flex()
                .flex_col()
                .gap(px(2.0))
                .overflow_hidden();

            if let Some(body) = text.as_ref() {
                bubble = bubble.child(
                    div()
                        .min_w(px(0.0))
                        .text_size(ui::font_px(10.5))
                        .line_height(relative(1.36))
                        .text_color(tokens.text_strong)
                        .max_h(px(if density == PreviewDensity::Full {
                            32.0
                        } else {
                            20.0
                        }))
                        .overflow_hidden()
                        .child(body.clone()),
                );
            }

            if *attachment_count > 0 {
                let (shape, badge_label) = if *image_count > 0 && text.is_none() {
                    (
                        ICON_IMAGE,
                        if *image_count == 1 {
                            t("agentSession", "railImageMessage").to_string()
                        } else {
                            format!(
                                "{} ×{}",
                                t("agentSession", "railImageMessage"),
                                image_count
                            )
                        },
                    )
                } else if *image_count > 0 {
                    (ICON_IMAGE, format!("×{image_count}"))
                } else {
                    (ICON_PAPERCLIP, format!("×{attachment_count}"))
                };
                bubble = bubble.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(3.0))
                        .text_size(ui::font_px(9.0))
                        .text_color(tokens.text_muted)
                        .child(icon(shape, 9.5, tokens.text_muted))
                        .child(badge_label),
                );
            }

            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_end()
                .child(bubble)
                .into_any_element()
        }

        PreviewEntry::ToolRunSummary {
            headline,
            shared_category,
            failed,
            interrupted,
            live,
        } => {
            let text = run_headline_text(headline, *live);
            let counts = run_call_counts_text(*failed, *interrupted);
            let cat_icon = run_category_icon(shared_category.unwrap_or(RunCategory::Tool));
            let succeeded = !live && *failed == 0 && *interrupted == 0;

            let mut row = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.5))
                .px(px(2.0))
                .min_w(px(0.0))
                .text_size(ui::font_px(9.5))
                .text_color(tokens.text_muted)
                .child(icon(cat_icon, 10.5, tokens.text_subtle))
                .child(div().min_w(px(0.0)).flex_1().truncate().child(text));

            if let Some(counts_str) = counts {
                row = row.child(
                    div()
                        .flex_none()
                        .text_color(if *failed > 0 {
                            tokens.error_icon
                        } else {
                            tokens.text_hint
                        })
                        .child(counts_str),
                );
            } else if succeeded {
                row = row.child(icon(ICON_CHECK, 10.0, tokens.success));
            }
            row.into_any_element()
        }

        PreviewEntry::ToolStep {
            category,
            label,
            status,
            duration_ms,
        } => {
            let (border_color, icon_color) = match status {
                ToolStatus::Running => (
                    ui::with_alpha(ui::color_ai_working(), 0.35),
                    ui::color_ai_working(),
                ),
                ToolStatus::WaitingApproval => (
                    ui::with_alpha(ui::color_attention(), 0.45),
                    ui::color_attention(),
                ),
                ToolStatus::Failed | ToolStatus::Denied => (
                    ui::with_alpha(ui::color_error(), 0.35),
                    tokens.error_icon,
                ),
                ToolStatus::Completed | ToolStatus::Interrupted => {
                    (tokens.border_soft, tokens.text_muted)
                }
            };

            let mut mid = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_baseline()
                .gap(px(4.0))
                .overflow_hidden();

            if let Some(mcp) = label.mcp.as_ref() {
                mid = mid.child(
                    div()
                        .flex_none()
                        .text_size(ui::font_px(9.5))
                        .text_color(tokens.text_muted)
                        .child(format!("{} / {}", mcp.server, mcp.tool)),
                );
            } else if let Some(verb) = label.verb {
                mid = mid.child(
                    div()
                        .flex_none()
                        .text_size(ui::font_px(9.5))
                        .text_color(tokens.text_muted)
                        .child(tool_row_verb_text(verb)),
                );
            }

            if !label.target.is_empty() {
                let use_mono = label.is_command || label.file_path.is_some();
                mid = mid.child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(ui::font_px(10.0))
                        .text_color(tokens.text_body)
                        .when(use_mono, |el| el.font_family(mono.clone()))
                        .child(label.target.clone()),
                );
            }

            let tail: AnyElement = match status {
                ToolStatus::Running => small_status_dot(
                    StatusKind::AiWorking,
                    ui::color_ai_working(),
                    tokens.canvas_solid,
                    9.0,
                )
                .into_any_element(),
                ToolStatus::WaitingApproval => small_status_dot(
                    StatusKind::Attention,
                    ui::color_attention(),
                    tokens.canvas_solid,
                    9.0,
                )
                .into_any_element(),
                ToolStatus::Failed | ToolStatus::Denied => {
                    icon(ICON_CLOSE, 9.5, tokens.error_icon).into_any_element()
                }
                ToolStatus::Interrupted => div()
                    .text_size(ui::font_px(9.0))
                    .text_color(tokens.text_hint)
                    .child("—")
                    .into_any_element(),
                ToolStatus::Completed => match duration_ms {
                    Some(ms) if *ms > 0 => div()
                        .font_family(mono.clone())
                        .text_size(ui::font_px(9.0))
                        .text_color(tokens.text_hint)
                        .child(format_tool_duration(*ms))
                        .into_any_element(),
                    _ => icon(ICON_CHECK, 9.5, tokens.success).into_any_element(),
                },
            };

            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(5.0))
                .px(px(6.5))
                .py(px(3.5))
                .rounded(px(5.0))
                .bg(tokens.chip_bg)
                .border_1()
                .border_color(border_color)
                .child(icon(tool_category_icon(*category), 10.5, icon_color))
                .child(mid)
                .child(div().flex_none().child(tail))
                .into_any_element()
        }

        PreviewEntry::PlanProgress {
            completed,
            total,
            active_label,
        } => {
            let ratio = (*completed as f32 / (*total).max(1) as f32).clamp(0.0, 1.0);
            let bar_color = if *completed >= *total {
                tokens.success
            } else {
                ui::color_ai_working()
            };
            let mut top = div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .min_w(px(0.0))
                .child(icon(ICON_LIST_CHECKS, 10.5, tokens.text_muted))
                .child(
                    div()
                        .flex_none()
                        .font_family(mono.clone())
                        .text_size(ui::font_px(9.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.text_strong)
                        .child(format!("{completed}/{total}")),
                );
            if let Some(lbl) = active_label.as_ref() {
                top = top.child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(ui::font_px(9.5))
                        .text_color(tokens.text_body)
                        .child(lbl.clone()),
                );
            }
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(3.5))
                .px(px(6.5))
                .py(px(4.0))
                .rounded(px(5.0))
                .bg(tokens.task_dock_bg)
                .border_1()
                .border_color(tokens.border_soft)
                .child(top)
                .child(
                    div()
                        .w_full()
                        .h(px(2.0))
                        .rounded_full()
                        .bg(tokens.border_soft)
                        .overflow_hidden()
                        .child(div().h_full().w(relative(ratio)).bg(bar_color)),
                )
                .into_any_element()
        }

        PreviewEntry::ThinkingSnippet { text, live } => {
            let body = text
                .clone()
                .unwrap_or_else(|| t("agentSession", "thinkingRunning").to_string());
            div()
                .flex_none()
                .flex()
                .items_start()
                .gap(px(5.0))
                .px(px(2.0))
                .min_w(px(0.0))
                .child(
                    div().pt(px(1.5)).child(icon(
                        ICON_BRAIN,
                        10.5,
                        if *live {
                            ui::color_ai_working()
                        } else {
                            tokens.text_subtle
                        },
                    )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(ui::font_px(10.0))
                        .line_height(relative(1.38))
                        .text_color(tokens.text_muted)
                        .max_h(px(30.0))
                        .overflow_hidden()
                        .child(body),
                )
                .into_any_element()
        }

        PreviewEntry::AssistantProse { text, .. } => div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .px(px(2.0))
            .text_size(ui::font_px(10.5))
            .line_height(relative(1.42))
            .text_color(tokens.text_body)
            .overflow_hidden()
            .child(text.clone())
            .into_any_element(),
    }
}

fn format_retry_banner_text(
    parts: Option<mt_app_core::agent_session::RetryStatusParts>,
    fallback: Option<&str>,
) -> String {
    if let Some(p) = parts {
        let kind = t(
            "agentSession",
            if p.server_busy {
                "retryKindServerBusy"
            } else {
                "retryKindRateLimited"
            },
        );
        return match (p.remaining_secs, p.attempt) {
            (Some(secs), Some((attempt, max))) => tr!(
                "agentSession",
                "retryInCount",
                kind = kind,
                duration = format_run_duration_secs(secs),
                attempt = attempt,
                max = max
            ),
            (Some(secs), None) => tr!(
                "agentSession",
                "retryIn",
                kind = kind,
                duration = format_run_duration_secs(secs)
            ),
            (None, Some((attempt, max))) => tr!(
                "agentSession",
                "retryingCount",
                kind = kind,
                attempt = attempt,
                max = max
            ),
            (None, None) => tr!("agentSession", "retrying", kind = kind),
        };
    }
    fallback
        .map(str::to_string)
        .unwrap_or_else(|| t("agentSession", "retryKindRateLimited").to_string())
}

fn render_diff_chip(diff: PreviewDiffStats, tokens: ChatTokens, mono: &SharedString, show_files: bool) -> AnyElement {
    let mut row = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .text_size(ui::font_px(9.5))
        .child(icon(ICON_DIFF, 10.0, tokens.text_subtle));
    if show_files && diff.files > 0 {
        let key = if diff.files == 1 {
            "changedFilesCountOne"
        } else {
            "changedFilesCount"
        };
        row = row.child(
            div()
                .text_color(tokens.text_muted)
                .child(tr!("agentSession", key, count = diff.files)),
        );
    }
    if diff.added > 0 {
        row = row.child(
            div()
                .font_family(mono.clone())
                .text_color(tokens.diff_added)
                .child(format!("+{}", diff.added)),
        );
    }
    if diff.removed > 0 {
        row = row.child(
            div()
                .font_family(mono.clone())
                .text_color(tokens.diff_removed)
                .child(format!("-{}", diff.removed)),
        );
    }
    row.into_any_element()
}

fn render_agent_footer(
    snap: &AgentPanePreviewSnapshot,
    tokens: ChatTokens,
    mono: &SharedString,
    density: PreviewDensity,
    has_overlay_label_bar: bool,
) -> AnyElement {
    let px_h = if density == PreviewDensity::Full {
        10.0
    } else {
        7.0
    };

    // P1 / P2：等待用户审批 / 计划审阅 / 回答问题 —— 醒目琥珀高亮带
    match &snap.footer {
        PreviewFooter::Pending(pending) => {
            let (shape, heading, detail, use_mono) = match pending {
                PendingPreview::ToolApproval { kind, target, .. } => {
                    let h = match kind {
                        ApprovalPreviewKind::Command => t("agentSession", "promptRunCommand"),
                        ApprovalPreviewKind::FileChange => {
                            t("agentSession", "promptApplyFileChanges")
                        }
                        ApprovalPreviewKind::Generic => t("agentSession", "waitingApproval"),
                    };
                    (
                        ICON_SHIELD_QUESTION,
                        h.to_string(),
                        target.clone(),
                        matches!(
                            kind,
                            ApprovalPreviewKind::Command | ApprovalPreviewKind::FileChange
                        ),
                    )
                }
                PendingPreview::PlanApproval { excerpt } => (
                    ICON_LIST_CHECKS,
                    t("agentSession", "promptReviewPlan").to_string(),
                    excerpt.clone(),
                    false,
                ),
                PendingPreview::UserQuestion { question, count } => {
                    let h = if *count > 1 {
                        tr!("agentSession", "promptQuestionCount", count = count)
                    } else {
                        t("agentSession", "waitingQuestion").to_string()
                    };
                    (ICON_MESSAGE_QUESTION, h, question.clone(), false)
                }
            };
            return render_alert_footer(
                ui::color_attention(),
                shape,
                heading,
                detail,
                use_mono,
                tokens,
                mono,
                px_h,
            );
        }
        PreviewFooter::AsyncQuestion { question, count } => {
            let heading = if *count > 1 {
                tr!("agentSession", "promptQuestionCount", count = count)
            } else {
                t("agentSession", "waitingQuestion").to_string()
            };
            return render_alert_footer(
                ui::color_attention(),
                ICON_MESSAGE_QUESTION,
                heading,
                question.clone(),
                false,
                tokens,
                mono,
                px_h,
            );
        }
        PreviewFooter::Error { message } => {
            return render_alert_footer(
                ui::color_error(),
                ICON_CIRCLE_ALERT,
                t("agentSession", "statusError").to_string(),
                Some(message.clone()),
                false,
                tokens,
                mono,
                px_h,
            );
        }
        _ => {}
    }

    // 常规底栏：左侧实时活动 / 改动统计，右侧元信息（排队 / 上下文 / 拼图轮次）
    let mut left = div()
        .flex()
        .items_center()
        .gap(px(5.0))
        .min_w(px(0.0))
        .flex_1()
        .overflow_hidden()
        .text_size(ui::font_px(9.5));

    let mut diff_shown_on_left = false;
    match &snap.footer {
        PreviewFooter::Compacting => {
            left = left
                .child(small_status_dot(
                    StatusKind::AiWorking,
                    ui::color_ai_working(),
                    tokens.card_bg,
                    8.5,
                ))
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(tokens.text_body)
                        .child(t("agentSession", "compactingContext")),
                );
        }
        PreviewFooter::RateLimit {
            parts,
            fallback_banner,
        } => {
            let msg = format_retry_banner_text(*parts, fallback_banner.as_deref());
            left = left
                .child(icon(ICON_TRIANGLE_ALERT, 10.5, ui::color_warning()))
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(tokens.chat_warning)
                        .child(msg),
                );
        }
        PreviewFooter::Live(live) => {
            let label = match live {
                LiveActivityPreview::Thinking => t("agentSession", "thinkingRunning").to_string(),
                LiveActivityPreview::Connecting => {
                    t("agentSession", "connectingSession").to_string()
                }
                LiveActivityPreview::Stopping => t("agentSession", "statusStopping").to_string(),
                LiveActivityPreview::RunningTool { label, .. }
                    if density == PreviewDensity::Compact =>
                {
                    if !label.target.is_empty() {
                        label.target.clone()
                    } else {
                        t("agentSession", "statusWorking").to_string()
                    }
                }
                LiveActivityPreview::RunningTool { .. } | LiveActivityPreview::Working => {
                    match snap.turn_elapsed_ms {
                        Some(ms) => tr!(
                            "agentSession",
                            "turnWorkingFor",
                            duration = format_turn_elapsed(ms)
                        ),
                        None => t("agentSession", "statusWorking").to_string(),
                    }
                }
            };
            left = left
                .child(small_status_dot(
                    StatusKind::AiWorking,
                    ui::color_ai_working(),
                    tokens.card_bg,
                    8.5,
                ))
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(tokens.text_muted)
                        .child(label),
                );
        }
        PreviewFooter::Idle => {
            if let Some(diff) = snap.turn_diff {
                diff_shown_on_left = true;
                left = left.child(render_diff_chip(
                    diff,
                    tokens,
                    mono,
                    density == PreviewDensity::Full,
                ));
            } else {
                let summary = match (snap.last_turn_status, snap.turn_elapsed_ms) {
                    (Some(TurnStatus::Completed), Some(ms)) => tr!(
                        "agentSession",
                        "turnWorkedFor",
                        duration = format_turn_elapsed(ms)
                    ),
                    (Some(TurnStatus::Interrupted), Some(ms)) => tr!(
                        "agentSession",
                        "turnInterruptedAfter",
                        duration = format_turn_elapsed(ms)
                    ),
                    (Some(TurnStatus::Interrupted), None) => {
                        t("agentSession", "turnInterrupted").to_string()
                    }
                    (Some(TurnStatus::Failed), Some(ms)) => tr!(
                        "agentSession",
                        "turnFailedAfter",
                        duration = format_turn_elapsed(ms)
                    ),
                    (Some(TurnStatus::Failed), None) => {
                        t("agentSession", "turnFailed").to_string()
                    }
                    (Some(TurnStatus::Completed), None) => {
                        t("agentSession", "turnDone").to_string()
                    }
                    _ => agent_status_label(snap.status).to_string(),
                };
                left = left.child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(tokens.text_muted)
                        .child(summary),
                );
            }
        }
        PreviewFooter::Pending(_)
        | PreviewFooter::AsyncQuestion { .. }
        | PreviewFooter::Error { .. } => {}
    }

    let mut right = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .text_size(ui::font_px(9.0));

    if diff_shown_on_left
        && density == PreviewDensity::Full
        && let Some(ms) = snap.turn_elapsed_ms
    {
        right = right.child(
            div()
                .font_family(mono.clone())
                .text_color(tokens.text_hint)
                .child(format_turn_elapsed(ms)),
        );
    }

    if !diff_shown_on_left
        && density == PreviewDensity::Full
        && let Some(diff) = snap.turn_diff
    {
        right = right.child(render_diff_chip(diff, tokens, mono, false));
    }

    if snap.queued_count > 0 {
        let q_text = if snap.queue_paused {
            tr!("agentSession", "queuePausedCount", count = snap.queued_count)
        } else {
            tr!("agentSession", "queuedCount", count = snap.queued_count)
        };
        right = right.child(
            div()
                .px(px(4.5))
                .py(px(1.0))
                .rounded(px(3.0))
                .bg(tokens.pill_bg)
                .text_color(if snap.queue_paused {
                    ui::color_attention()
                } else {
                    tokens.text_muted
                })
                .child(q_text),
        );
    }

    if let Some(pct) = snap.context_percent {
        let pct_color = if pct >= 92 {
            ui::color_error()
        } else if pct >= 80 {
            ui::color_warning()
        } else {
            tokens.text_hint
        };
        right = right.child(
            div()
                .font_family(mono.clone())
                .text_color(pct_color)
                .child(format!("{pct}%")),
        );
    }

    if has_overlay_label_bar && snap.turn_count > 0 {
        right = right.child(
            div()
                .font_family(mono.clone())
                .text_color(tokens.text_hint)
                .child(format!("#{}", snap.turn_count)),
        );
    }

    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .px(px(px_h))
        .py(px(4.5))
        .bg(tokens.card_bg)
        .border_t_1()
        .border_color(tokens.border_soft)
        .child(left)
        .child(right)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_alert_footer(
    accent: Hsla,
    shape: &'static [mt_ui::icons::Shape],
    heading: String,
    detail: Option<String>,
    use_mono: bool,
    tokens: ChatTokens,
    mono: &SharedString,
    px_h: f32,
) -> AnyElement {
    let mut row = div()
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.0))
        .pl(px(px_h + 1.0))
        .pr(px(px_h))
        .py(px(5.0))
        .bg(ui::with_alpha(accent, 0.14))
        .border_t_1()
        .border_color(ui::with_alpha(accent, 0.35))
        .min_w(px(0.0))
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(3.0))
                .bg(accent),
        )
        .child(icon(shape, 11.0, accent))
        .child(
            div()
                .flex_none()
                .text_size(ui::font_px(9.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(accent)
                .child(heading),
        );

    if let Some(d) = detail {
        row = row.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(ui::font_px(9.5))
                .text_color(tokens.text_strong)
                .when(use_mono, |el| el.font_family(mono.clone()))
                .child(d),
        );
    }

    row.into_any_element()
}

/// 极端窄/矮拼图格的微型降级布局：只呈现最核心的一条状态或最新进展。
fn render_agent_micro_body(
    snap: &AgentPanePreviewSnapshot,
    tokens: ChatTokens,
    mono: &SharedString,
) -> AnyElement {
    let (accent, text, use_mono) = match &snap.footer {
        PreviewFooter::Pending(PendingPreview::ToolApproval { target, .. }) => (
            Some(ui::color_attention()),
            target
                .clone()
                .unwrap_or_else(|| t("agentSession", "waitingApproval").to_string()),
            true,
        ),
        PreviewFooter::Pending(PendingPreview::PlanApproval { .. }) => (
            Some(ui::color_attention()),
            t("agentSession", "promptReviewPlan").to_string(),
            false,
        ),
        PreviewFooter::Pending(PendingPreview::UserQuestion { question, .. })
        | PreviewFooter::AsyncQuestion { question, .. } => (
            Some(ui::color_attention()),
            question
                .clone()
                .unwrap_or_else(|| t("agentSession", "waitingQuestion").to_string()),
            false,
        ),
        PreviewFooter::Error { message } => (Some(ui::color_error()), message.clone(), false),
        _ => {
            let line = snap.entries.iter().rev().find_map(|e| match e {
                PreviewEntry::AssistantProse { text, .. } => Some((text.clone(), false)),
                PreviewEntry::ToolStep { label, .. } if !label.target.is_empty() => {
                    Some((label.target.clone(), label.is_command))
                }
                PreviewEntry::UserBubble { text: Some(t), .. } => Some((t.clone(), false)),
                _ => None,
            });
            match line {
                Some((t, m)) => (None, t, m),
                None => (None, agent_status_label(snap.status).to_string(), false),
            }
        }
    };

    div()
        .flex_1()
        .min_h(px(0.0))
        .px(px(6.0))
        .py(px(4.0))
        .flex()
        .items_center()
        .overflow_hidden()
        .when_some(accent, |el, c| el.bg(ui::with_alpha(c, 0.12)))
        .child(
            div()
                .min_w(px(0.0))
                .text_size(ui::font_px(9.5))
                .line_height(relative(1.3))
                .text_color(accent.unwrap_or(tokens.text_body))
                .when(use_mono, |el| el.font_family(mono.clone()))
                .overflow_hidden()
                .child(text),
        )
        .into_any_element()
}

/// 一个微缩格子:画面 + 顶部标签条 + 断开遮罩。
fn mini_pane(info: &MiniPaneInfo, style: &TerminalStyle, area: Size<Pixels>) -> AnyElement {
    let mut label_bar = div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .px(px(6.0))
        .py(px(2.0))
        .text_size(ui::font_px(10.0))
        .text_color(ui::text_secondary())
        // 原版是 `color-mix(bg-overlay 80%)` + `backdrop-blur(6px)`;
        // gpui 没有 backdrop-filter,退成同色 80% 不透明度的实底
        .bg(ui::with_alpha(ui::bg_overlay(), 0.8))
        .child(ui::status_dot(info.light));
    if info.shows_ai {
        label_bar = label_bar.child(
            BrandIcon::new(info.vendor)
                .size(px(11.0))
                .color(ui::text_secondary()),
        );
    }
    label_bar = label_bar.child(div().flex_1().truncate().child(info.label.clone()));
    if info.hidden_count > 0 {
        let mut tail = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.0))
            .text_color(ui::text_muted());
        if let Some(light) = info.hidden_top {
            tail = tail.child(ui::status_dot(light));
        }
        label_bar = label_bar.child(tail.child(format!("+{}", info.hidden_count)));
    }

    div()
        .relative()
        .w(area.width)
        .h(area.height)
        .overflow_hidden()
        .rounded(px(3.0))
        .border_1()
        .border_color(ui::border_subtle())
        .bg(ui::bg_terminal())
        .child(mini_screen(info, style, area, true))
        .child(label_bar)
        .when(info.exited, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui::Hsla {
                        h: 0.0,
                        s: 0.0,
                        l: 0.0,
                        a: 0.45,
                    })
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_secondary())
                    .child(t("projectList", "preview.disconnected")),
            )
        })
        .into_any_element()
}

/// 递归铺微缩拼图。`area` 是这一层可用的像素尺寸。
fn mini_node(layout: &MiniLayout, style: &TerminalStyle, area: Size<Pixels>) -> AnyElement {
    match layout {
        MiniLayout::Leaf(info) => mini_pane(info, style, area),
        MiniLayout::Split {
            vertical,
            sizes,
            children,
        } => {
            let count = children.len();
            let main = if *vertical {
                f32::from(area.height)
            } else {
                f32::from(area.width)
            };
            let parts = split_child_sizes(main, sizes, count, BOARD_GAP);
            let mut row = div()
                .flex()
                .w(area.width)
                .h(area.height)
                .gap(px(BOARD_GAP))
                .when(*vertical, |el| el.flex_col());
            for (child, part) in children.iter().zip(parts) {
                let child_area = if *vertical {
                    size(area.width, px(part))
                } else {
                    size(px(part), area.height)
                };
                row = row.child(mini_node(child, style, child_area));
            }
            row.into_any_element()
        }
    }
}

/// 卡片框体:底色 + 强边框 + 阴影(与 `.ctx-menu` 同配方)。由
/// [`crate::popover_reveal::reveal_frame`] 按开合进度插值出的矩形去画,卡本体
/// ([`card_body`])只画内容。不拦鼠标 —— 卡是纯展示(原版 `pointer-events: none`)。
pub fn card_chrome() -> Chrome {
    Chrome {
        bg: ui::bg_overlay(),
        hover_bg: None,
        border_color: ui::border_strong(),
        border_width: px(1.0),
        radius: px(6.0).into(),
        shadow: ShadowMode::Always,
        occlude: false,
    }
}

/// 卡本体的外层:边框位用透明边占住(框体由 [`card_chrome`] 画),内容区与带边框时
/// 逐像素同位 —— 两张卡里有 absolute 定位的画面,内衬换成 padding 会让它们挪一像素。
fn card_body() -> Div {
    div()
        .rounded(px(6.0))
        .border_1()
        .border_color(gpui::transparent_black())
}

/// 项目行悬停卡的内容(框体与开合见 [`card_chrome`] / [`HoverCard`])。`layout` 为
/// `None` 时画「尚未打开过终端」占位(原版那个防御性分支:卡头仍要把绝对路径显出来)。
pub fn project_preview_card(
    project_name: &str,
    project_path: &str,
    layout: Option<&MiniLayout>,
    style: &TerminalStyle,
) -> AnyElement {
    let board_area = size(px(CARD_WIDTH - BOARD_PAD * 2.0), px(BOARD_HEIGHT));
    card_body()
        .w(px(CARD_WIDTH))
        // 卡头:项目名 + 绝对路径。原版把路径从行 title 挪到这里 ——
        // 原生 tooltip 会盖住浮层
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(px(8.0))
                .px(px(8.0))
                .pt(px(8.0))
                .child(
                    div()
                        .flex_none()
                        .text_size(ui::font_px(12.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(ui::text_primary())
                        .child(project_name.to_string()),
                )
                .child(
                    div()
                        .min_w(px(0.0))
                        .text_size(ui::font_px(11.0))
                        .text_color(ui::text_muted())
                        .truncate()
                        .child(project_path.to_string()),
                ),
        )
        .child(
            div()
                .p(px(BOARD_PAD))
                .h(px(BOARD_HEIGHT))
                .map(|el| match layout {
                    Some(layout) => el.child(mini_node(layout, style, board_area)),
                    None => el.child(
                        div()
                            .w(board_area.width)
                            .h(board_area.height)
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.0))
                            .border_1()
                            .border_dashed()
                            .border_color(ui::border_subtle())
                            .bg(ui::bg_terminal())
                            .text_size(ui::font_px(11.0))
                            .text_color(ui::text_muted())
                            .child(t("projectList", "preview.neverOpened")),
                    ),
                }),
        )
        .into_any_element()
}

/// 非激活 tab 悬停卡的内容(单格版,无卡头、无标签条 —— 原版就只有画面与断开遮罩)。
pub fn tab_preview_card(info: &MiniPaneInfo, style: &TerminalStyle) -> AnyElement {
    let area = size(px(TAB_CARD_WIDTH), px(TAB_CARD_HEIGHT));
    card_body()
        .relative()
        .w(area.width)
        .h(area.height)
        .overflow_hidden()
        .child(mini_screen(info, style, area, false))
        .when(info.exited, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui::Hsla {
                        h: 0.0,
                        s: 0.0,
                        l: 0.0,
                        a: 0.45,
                    })
                    .text_size(ui::font_px(11.0))
                    .text_color(ui::text_secondary())
                    .child(t("projectList", "preview.disconnected")),
            )
        })
        .into_any_element()
}

// ─── 锚点 ────────────────────────────────────────────────────────

/// 项目行卡的锚点:行右缘 + 8,顶边对齐行顶(原版 `left/top` 那两句)。
///
/// 越界收拢交给 `anchored().snap_to_window_with_margin()`,不自己钳 ——
/// 原版那两句 `Math.min/max` 在 gpui 里是白拿的。
pub fn project_anchor(row: Bounds<Pixels>) -> gpui::Point<Pixels> {
    gpui::point(row.origin.x + row.size.width + px(CARD_GAP), row.origin.y)
}

/// tab 卡的锚点:贴 tab 下缘 + 6(原版 `bottom + 6`;放不下时翻到上方那一支
/// 由 `snap_to_window_with_margin` 代劳)。
pub fn tab_anchor(tab: Bounds<Pixels>) -> gpui::Point<Pixels> {
    gpui::point(tab.origin.x, tab.origin.y + tab.size.height + px(6.0))
}

// ─── 开合与换卡 ──────────────────────────────────────────────────

/// 换卡那一刻卡身相对**新**锚点位置的偏移:沿用当前这一帧的偏移,再加上旧锚点位置
/// 与新锚点位置之差 —— 卡在屏幕上原地不动,接着从这里滑向新位置(半路再换也不跳)。
/// **纯函数**,单测钉住「换卡那一刻视觉位置不变」。
fn switch_offset(current: (f32, f32), old_at: (f32, f32), new_at: (f32, f32)) -> (f32, f32) {
    (
        current.0 + old_at.0 - new_at.0,
        current.1 + old_at.1 - new_at.1,
    )
}

/// 换卡位移这一帧的偏移:`from` 是起步偏移,`progress` 已缓动;终点精确归零。
fn slide_offset(from: (f32, f32), progress: f32) -> (f32, f32) {
    let p = progress.clamp(0.0, 1.0);
    if p >= 1.0 {
        return (0.0, 0.0);
    }
    (from.0 * (1.0 - p), from.1 * (1.0 - p))
}

/// 卡上正在显示的那一个目标。
struct CardShown<K> {
    key: K,
    /// 触发它的 tab / 项目行在弹出(或换卡)那一刻的屏幕矩形
    anchor: Bounds<Pixels>,
    /// 换卡位移:起步偏移 + 起始时刻。`None` = 已就位
    slide: Option<((f32, f32), Instant)>,
}

impl<K> CardShown<K> {
    fn offset_at(&self, now: Instant) -> (f32, f32) {
        match self.slide {
            Some((from, start)) => slide_offset(
                from,
                mt_ui::motion::LIST_REFLOW.progress_live(now.saturating_duration_since(start)),
            ),
            None => (0.0, 0.0),
        }
    }
}

/// render 取到的这一帧(见 [`HoverCard::frame`])。
pub struct CardFrame<K> {
    pub key: K,
    pub anchor: Bounds<Pixels>,
    /// 交给 `reveal_frame` 的开合进度;调用方补上原点(触发它的 tab / 项目行)
    pub reveal: RevealFrameState,
    /// 卡身这一帧相对锚点位置的偏移(换卡位移中非零)
    pub offset: Point<Pixels>,
}

/// 悬停卡的开合 + 换卡状态(两张卡共用,挂在画卡的视图上;见模块注释「开合与换卡」)。
pub struct HoverCard<K> {
    reveal: RevealState,
    shown: Option<CardShown<K>>,
    /// 目标是开着(收起动画里为 `false`)。
    open: bool,
}

impl<K: Clone + PartialEq> Default for HoverCard<K> {
    fn default() -> Self {
        Self {
            reveal: RevealState::new(),
            shown: None,
            open: false,
        }
    }
}

impl<K: Clone + PartialEq> HoverCard<K> {
    /// 卡还在屏幕上(开着,或收起动画没播完)。这时悬停到别的目标就直接换卡,不再等
    /// [`HOVER_DELAY_MS`]、也不重播开合。
    pub fn is_warm(&self) -> bool {
        self.shown.is_some() && self.reveal.is_mounted()
    }

    /// 卡在屏幕上、且正显示 `key`(开着,或收起途中)。
    pub fn is_on(&self, key: &K) -> bool {
        self.is_warm() && self.shown.as_ref().is_some_and(|shown| shown.key == *key)
    }

    /// 卡正显示 `key` 时它记着的锚点矩形(见 [`Self::is_on`]),否则 `None`。
    ///
    /// 收起途中悬停回原目标时拿它重开:调用方手上的「最近一次量到的矩形」若只有一格
    /// (项目列表的量尺只挂在被悬停的那一行上),此刻可能已被中间悬停过的那一行盖掉。
    pub fn anchor_of(&self, key: &K) -> Option<Bounds<Pixels>> {
        self.shown
            .as_ref()
            .filter(|_| self.is_on(key))
            .map(|shown| shown.anchor)
    }

    /// 弹出 / 换到 `key`。`place` 把锚点矩形换成卡的落点(与渲染处同一个函数),
    /// 换卡位移按两个落点之差算。
    ///
    /// - 卡不在屏幕上:从头播展开;
    /// - 卡在屏幕上、还是同一个目标(收起途中又悬停回来):从当前进度往回长;
    /// - 卡在屏幕上、换了目标:内容当场换,卡身从旧落点滑到新落点,不重播开合。
    pub fn open(
        &mut self,
        key: K,
        anchor: Bounds<Pixels>,
        place: fn(Bounds<Pixels>) -> Point<Pixels>,
        cx: &App,
    ) {
        let now = Instant::now();
        let mounted = self.reveal.is_mounted();
        match self.shown.as_mut().filter(|_| mounted) {
            Some(shown) if shown.key == key => shown.anchor = anchor,
            Some(shown) => {
                let (old_at, new_at) = (place(shown.anchor), place(anchor));
                let from = switch_offset(
                    shown.offset_at(now),
                    (f32::from(old_at.x), f32::from(old_at.y)),
                    (f32::from(new_at.x), f32::from(new_at.y)),
                );
                shown.key = key;
                shown.anchor = anchor;
                let moves = from.0.abs() >= 0.5 || from.1.abs() >= 0.5;
                shown.slide = (moves && mt_ui::motion::animations_enabled()).then_some((from, now));
            }
            None => {
                self.reveal.hide_now();
                self.shown = Some(CardShown {
                    key,
                    anchor,
                    slide: None,
                });
            }
        }
        self.open = true;
        self.reveal.show(cx);
    }

    /// 收起(播收起动画,播完才卸)。幂等:已在收的不重起。返回「这一下真收了」。
    pub fn close(&mut self, cx: &App) -> bool {
        if !std::mem::take(&mut self.open) {
            return false;
        }
        self.reveal.hide(cx);
        true
    }

    /// 直接卸掉,不播动画:卡挂的目标已经不在了(tab 被关、项目被删、AI 退了)。
    pub fn close_now(&mut self) {
        self.open = false;
        self.reveal.hide_now();
        self.shown = None;
    }

    /// render 里调:不在屏幕上返回 `None`(并收掉记录);开合 / 换卡位移还在跑就顺手
    /// 要下一帧(`request_animation_frame` 通知的是当前视图,所以必须在画卡的视图的
    /// render 调用链里调)。
    pub fn frame(&mut self, window: &Window) -> Option<CardFrame<K>> {
        let Some(reveal) = self.reveal.frame(window) else {
            self.shown = None;
            self.open = false;
            return None;
        };
        let shown = self.shown.as_mut()?;
        let now = Instant::now();
        let running = shown.slide.is_some_and(|(_, start)| {
            mt_ui::motion::LIST_REFLOW.running_live(now.saturating_duration_since(start))
        });
        let (dx, dy) = shown.offset_at(now);
        if running {
            window.request_animation_frame();
        } else {
            shown.slide = None;
        }
        Some(CardFrame {
            key: shown.key.clone(),
            anchor: shown.anchor,
            reveal,
            offset: gpui::point(px(dx), px(dy)),
        })
    }
}

/// 缩略图用的终端字体参数:只有字族/回退族有意义,字号由
/// [`MiniTerminalElement`] 按卡片尺寸自己反解。
pub fn preview_style(store: &AppStore) -> TerminalStyle {
    crate::store::terminal_style_from(
        store.config().terminal_font_size,
        store.config().terminal_font_family.as_deref(),
        store.config().terminal_cjk_font_family.as_deref(),
        store.config().terminal_ligatures,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::PaneStatus;

    fn pane(id: &str, status: PaneStatus) -> PaneState {
        let mut p = PaneState::new("bash");
        p.id = id.to_string();
        p.status = status;
        p
    }

    #[test]
    fn 按比例分格且扣掉缝() {
        // 300 宽、两格、2px 缝 → 内容 298,按 30:70 分
        let parts = split_child_sizes(300.0, &[30.0, 70.0], 2, 2.0);
        assert_eq!(parts.len(), 2);
        assert!((parts[0] - 89.4).abs() < 0.1, "{parts:?}");
        assert!((parts[1] - 208.6).abs() < 0.1, "{parts:?}");
        assert!((parts[0] + parts[1] + 2.0 - 300.0).abs() < 0.1, "分完要正好填满");
    }

    /// 存的比例与子节点数对不上 / 含非正值 → 均分(与布局树同一条处置)。
    #[test]
    fn 比例对不上时均分() {
        let parts = split_child_sizes(302.0, &[50.0], 2, 2.0);
        assert!((parts[0] - parts[1]).abs() < 0.01);
        let parts = split_child_sizes(302.0, &[0.0, 100.0], 2, 2.0);
        assert!((parts[0] - parts[1]).abs() < 0.01, "0 也算不可用");
        let parts = split_child_sizes(302.0, &[f64::NAN, 1.0], 2, 2.0);
        assert!((parts[0] - parts[1]).abs() < 0.01, "NaN 也算不可用");
    }

    #[test]
    fn 分格不返负数() {
        // 缝比总宽还大(极端窄格):内容长度钳到 0,不能出负数尺寸
        let parts = split_child_sizes(1.0, &[1.0, 1.0, 1.0], 3, 2.0);
        assert!(parts.iter().all(|p| *p >= 0.0), "{parts:?}");
    }

    #[test]
    fn 无子节点出空表() {
        assert!(split_child_sizes(300.0, &[], 0, 2.0).is_empty());
    }

    /// 隐藏 tab 的档位取**最高**那一个(error > attention > ai-working > ai-idle > idle)。
    #[test]
    fn 隐藏_tab_取最高优先级状态() {
        let a = pane("a", PaneStatus::Idle);
        let b = pane("b", PaneStatus::AiWorking);
        let c = pane("c", PaneStatus::AiIdle);
        assert_eq!(
            hidden_top_status(&[&a, &b, &c]),
            Some(StatusLight::AiWorking)
        );
        // 隐藏 tab 里有个在等授权的(Claude:ai-idle + attention):徽章是叹号
        let mut waiting = pane("w", PaneStatus::AiIdle);
        waiting.attention = true;
        assert_eq!(
            hidden_top_status(&[&a, &b, &waiting]),
            Some(StatusLight::Attention)
        );
        let e = pane("e", PaneStatus::Error);
        assert_eq!(hidden_top_status(&[&b, &e]), Some(StatusLight::Error));
        assert_eq!(hidden_top_status(&[]), None);
    }

    /// 开闸与项目行的 AI 品牌堆叠同判据:`shows_ai_session` 有一个就算。
    #[test]
    fn 开闸看有没有_ai_pane() {
        let mut ai = pane("a", PaneStatus::AiWorking);
        ai.detected_agent = Some("claude".into());
        let plain = pane("b", PaneStatus::Idle);
        assert!(!has_ai_pane(None, true));
        assert!(!has_ai_pane(Some(&SplitNode::leaf(plain.clone())), true));
        assert!(has_ai_pane(Some(&SplitNode::leaf(ai)), true));
    }

    /// 待续接的 pane:开关关着时不算「有 AI」——与 tab 上的品牌图标同口径。
    #[test]
    fn 待续接的开闸跟随自动续接开关() {
        let mut p = pane("a", PaneStatus::Idle);
        p.ai_session = Some(crate::tree::AiSessionRef {
            agent: Some("claude".into()),
            session_id: "s".into(),
            cwd: None,
        });
        p.resume_pending = true;
        let layout = SplitNode::leaf(p);
        assert!(has_ai_pane(Some(&layout), true));
        assert!(!has_ai_pane(Some(&layout), false));
    }

    /// 换卡:那一刻卡在屏幕上原地不动,之后滑到新落点;半路再换也不跳。
    #[test]
    fn 换卡位移从旧落点滑到新落点且不跳() {
        // 从 tab A(卡落点 x=100)换到 tab B(x=260):起步偏移 −160,屏幕上仍在 100
        let from = switch_offset((0.0, 0.0), (100.0, 62.0), (260.0, 62.0));
        assert_eq!(from, (-160.0, 0.0));
        assert_eq!(260.0 + slide_offset(from, 0.0).0, 100.0);
        assert_eq!(slide_offset(from, 1.0), (0.0, 0.0), "终点精确归零");
        assert_eq!(slide_offset(from, 1.5), (0.0, 0.0), "越界不滑过头");
        // 滑到一半(画在 180)又换到 tab C(x=40):新起步偏移让它仍画在 180
        let half = slide_offset(from, 0.5);
        assert_eq!(260.0 + half.0, 180.0);
        let again = switch_offset(half, (260.0, 62.0), (40.0, 62.0));
        assert_eq!(40.0 + again.0, 180.0, "半路再换,视觉位置不跳");
        // 项目卡是竖向换行:纵向同理
        let from = switch_offset((0.0, 0.0), (248.0, 100.0), (248.0, 128.0));
        assert_eq!(from, (0.0, -28.0));
    }

    #[test]
    fn 项目卡锚点贴行右缘() {
        let row = Bounds {
            origin: gpui::point(px(0.0), px(100.0)),
            size: size(px(240.0), px(28.0)),
        };
        let at = project_anchor(row);
        assert_eq!(f32::from(at.x), 248.0);
        assert_eq!(f32::from(at.y), 100.0, "顶边对齐行顶,不是行中");
    }

    #[test]
    fn tab_卡锚点贴下缘() {
        let tab = Bounds {
            origin: gpui::point(px(50.0), px(30.0)),
            size: size(px(110.0), px(26.0)),
        };
        let at = tab_anchor(tab);
        assert_eq!(f32::from(at.x), 50.0);
        assert_eq!(f32::from(at.y), 62.0);
    }

    /// 项目 A 的卡弹出 → 移到没有 AI 的 B(B 的量尺把那一格矩形量成了 B 的,卡开始收)
    /// → 收起途中移回 A:重开要用卡上记着的 A 的锚点,不能贴到 B 那一行旁边。
    #[gpui::test]
    fn 收起途中回到原目标_锚点沿用卡上记着的(cx: &mut gpui::TestAppContext) {
        let row = |y: f32| Bounds {
            origin: gpui::point(px(0.0), px(y)),
            size: size(px(240.0), px(28.0)),
        };
        cx.update(|cx| {
            let mut card: HoverCard<&'static str> = HoverCard::default();
            card.open("a", row(100.0), project_anchor, cx);
            assert_eq!(card.anchor_of(&"a"), Some(row(100.0)));
            assert_eq!(card.anchor_of(&"b"), None, "卡上显示的不是 b");
            assert!(card.close(cx));
            if mt_ui::motion::animations_enabled() {
                // 收起途中仍在屏幕上:A 的锚点还在,拿它重开就回到 A 的那一行
                let anchor = card.anchor_of(&"a");
                assert_eq!(anchor, Some(row(100.0)));
                card.open("a", anchor.unwrap(), project_anchor, cx);
                assert_eq!(card.anchor_of(&"a"), Some(row(100.0)));
            }
            card.close_now();
            assert_eq!(card.anchor_of(&"a"), None, "卸掉之后没有锚点");
        });
    }

    #[test]
    fn 顶栏模型名与驱动名去重() {
        assert_eq!(format_agent_header_model("Claude", Some("claude")), None);
        assert_eq!(format_agent_header_model("Claude", Some("   ")), None);
        assert_eq!(
            format_agent_header_model("Antigravity", Some("Gemini 4")),
            Some("Gemini 4")
        );
        assert_eq!(
            format_agent_header_model("Claude", Some("Claude Sonnet")),
            Some("Claude Sonnet")
        );
    }

    #[test]
    fn 限流底栏文案格式化覆盖四类组合() {
        use mt_app_core::agent_session::RetryStatusParts;

        let with_countdown = format_retry_banner_text(
            Some(RetryStatusParts {
                remaining_secs: Some(15),
                attempt: Some((2, 5)),
                server_busy: false,
            }),
            None,
        );
        assert!(with_countdown.contains("15s"), "{with_countdown}");
        assert!(with_countdown.contains("2/5"), "{with_countdown}");

        let fallback = format_retry_banner_text(None, Some("Too many requests"));
        assert_eq!(fallback, "Too many requests");
    }

    #[test]
    fn 微缩对话画布可安全构树覆盖多状态与多尺寸() {
        use mt_app_core::agent_session::{
            AgentDriverKind, AgentThreadState, AgentTurn, ApprovalDetail, PendingInteraction,
            TimelineItem, ToolCallMeta, ToolCategory,
        };
        use std::path::PathBuf;

        let style = TerminalStyle::default();
        let make_info = |snap: AgentPanePreviewSnapshot, light: StatusLight| MiniPaneInfo {
            pane_id: "p1".into(),
            label: "Antigravity 会话".into(),
            light,
            vendor: Some(crate::agent_session::driver_vendor(AgentDriverKind::AgyAcp)),
            shows_ai: true,
            grid: None,
            agent_preview: Some(AgentPanePreview {
                snapshot: snap,
                chat_contrast: 100,
            }),
            exited: false,
            hidden_count: 1,
            hidden_top: Some(StatusLight::AiWorking),
        };

        // 1. 空会话（Tab 单卡 + 项目拼图大格/极小格）
        let empty_state = AgentThreadState::new(
            AgentSessionId("s-empty".into()),
            "proj".into(),
            AgentDriverKind::AgyAcp,
            PathBuf::from("D:/repo"),
            None,
            1_000,
        );
        let empty_info = make_info(
            build_agent_pane_preview(&empty_state, 2_000),
            StatusLight::Idle,
        );
        let _ = tab_preview_card(&empty_info, &style);
        let _ = mini_pane(&empty_info, &style, size(px(140.0), px(90.0)));

        // 2. 运行中 + 待审批高亮态（Tab 单卡 + 项目拼图 2 分屏）
        let mut active_state = empty_state;
        active_state.status = AgentRunStatus::Working;
        active_state.model = Some("Gemini 4".into());
        active_state.turns.push(AgentTurn {
            id: "t1".into(),
            seq: 1,
            status: TurnStatus::InProgress,
            started_at_ms: 1_000,
            items: vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "提交 git 并合入 main".into(),
                    attachments: Vec::new(),
                    reply_to: None,
                },
                TimelineItem::ToolCall {
                    id: "tc1".into(),
                    category: ToolCategory::Shell,
                    name: "run_command".into(),
                    summary: "git status".into(),
                    input_json: r#"{"command":"git status"}"#.into(),
                    output_text: String::new(),
                    file_diff: None,
                    status: ToolStatus::WaitingApproval,
                    exit_code: None,
                    duration_ms: None,
                    started_at_ms: None,
                    parent_tool_use_id: None,
                    meta: ToolCallMeta::default(),
                },
            ],
            ..Default::default()
        });
        active_state
            .pending_interactions
            .push(PendingInteraction::ToolApproval {
                request_id: "r1".into(),
                tool_use_id: Some("tc1".into()),
                tool_name: "run_command".into(),
                title: "Run command".into(),
                detail: ApprovalDetail::Command {
                    command: "git status".into(),
                    cwd: None,
                    reason: None,
                },
                suggestions: Vec::new(),
                decision_reason: None,
                blocked_path: None,
                available_decisions: Vec::new(),
            });
        let active_info = make_info(
            build_agent_pane_preview(&active_state, 15_000),
            StatusLight::Attention,
        );
        let _ = tab_preview_card(&active_info, &style);
        let _ = project_preview_card(
            "mini-term",
            "D:/Git/mini-term",
            Some(&MiniLayout::Split {
                vertical: false,
                sizes: vec![50.0, 50.0],
                children: vec![
                    MiniLayout::Leaf(Box::new(active_info)),
                    MiniLayout::Leaf(Box::new(empty_info)),
                ],
            }),
            &style,
        );
    }
}
