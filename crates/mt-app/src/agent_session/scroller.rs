//! 聊天时间线的虚拟列表状态与安全滚轮封装（替代 gpui-component 的 `MessageScroller`）。
//!
//! `MessageScrollerState` 把 `ListState` 藏成私有字段、阈值写死（离底 ≤1px 才重新跟随、
//! 不在底部就显示「回到最新」），对不上 orca `native-chat-autoscroll.ts` 的口径：离底 ≤4px
//! 重新跟随、离底 >48px 才出按钮。这里直接持有 `ListState`，方法名与它保持一致（调用点不用改），
//! 另外暴露离底距离、按像素滚动、滚到顶，供滚轮、键盘滚动与「回到最新」按钮用。
//!
//! 渲染（虚拟列表 + 安全滚轮 + 回弹 + 滚动条）在 `AgentSessionView::render_timeline_viewport`，
//! 行的上下留白骑在首尾两行上（同 `MessageScroller`：列表自带 padding 会让滚动范围短一截）。
//!
//! ## 滚动稳定性设计
//! 1. **永不误跳回底部**：离开底部时将底层 `ListState` 切到 `FollowMode::Normal`（禁用
//!    `gpui-fast` 内部在 `layout_items` / `set_offset_from_scrollbar` 里因尾部 `splice` 临时
//!    缩水而偷袭重开 `FollowState::Tail`）；只有用户主动向下滚、且最后一行真实底边
//!    `bounds_for_item(last_ix).bottom()` 确实落到视口底边 +4px 以内时，才重新接回 `FollowMode::Tail`。
//! 2. **永不跳过未测内容 / 不撞空气墙**：`LIST_OVERDRAW = 1000px`，滚轮与键盘滚动共用
//!    `MAX_SCROLL_STEP_PX = 999px` 单帧预算，数学上保证每一步落点都在已测 overdraw 内；
//!    另由 [`TimelineScrollbarHandle`] 独立维护每行估算/实测高度表（绕开 `gpui-fast` 首帧及
//!    改宽时把未测行 `size_hint` 抹回 `0px` 的问题），让滚动条从首帧就比例准确、可一拖到 `item 0`。
//! 3. **标准细腻滚轮手感**：在 `SafeListWheel` 里以固定 `WHEEL_LINE_PX = 20px`（3 行 = 60px/格）
//!    接管滚轮，不随大字号行高放大暴跳，也不让 Windows 上无回弹的 `ScrollBounce` 劫持滚轮走
//!    `set_offset_from_scrollbar`。

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, Element, ElementId, Entity, FollowMode,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, LayoutId,
    ListAlignment, ListOffset, ListState, Pixels, Point, ScrollDelta, ScrollEvent, Size, Window,
    point, px, size,
};
use gpui_base::ScrollbarHandle;
use mt_app_core::agent_session::chat_layout::FOLLOW_REARM_PX;
use mt_app_core::agent_session::{should_rearm_follow, shows_jump_to_latest};

/// 视口上下各多排的像素（约 1.4 屏预测量缓冲区）：
/// - 停在底部阅读时就能提前把紧邻在上的上一轮长回复测好并在后台完成 >4KB Markdown 解析；
/// - 配合 `MAX_SCROLL_STEP_PX = 999px`，常规与快速滚轮、PageUp 几乎全可单帧直达且永不越界。
const LIST_OVERDRAW: Pixels = px(1000.);
/// 单帧排版前允许累积滚动的最大像素：严格小于 [`LIST_OVERDRAW`]，数学上保证每次落点
/// 都在已实测的 overdraw 区间内，绝不越过未测行跳块或撞上未测空气墙。
const MAX_SCROLL_STEP_PX: f32 = 999.0;
/// 尚未进入视口的历史行默认估算高度（px），一旦被 `List::prepaint` 测量即永久替换为实测高度。
const DEFAULT_ROW_HEIGHT_HINT_PX: f32 = 120.0;
/// 滚轮每行换算像素（与 Chromium / gpui `List::paint` 口径一致：Windows 3 行 = 60px/格，
/// 不受聊天大字号 / 宽松行高影响导致一格跳 80~100px+）。
const WHEEL_LINE_PX: f32 = 20.0;

/// 跨 `ChatScrollerState`、`SafeListWheel` 与 `TimelineScrollbarHandle` 共享的帧排版同步标记。
#[derive(Default)]
struct LayoutSync {
    /// 列表结构或高度刚被改过（`splice` / `remeasure` / `scroll_to`），本帧 `List::prepaint`
    /// 还没跑完：此期间不采信离底距离重接跟随。
    needs_layout: Cell<bool>,
    /// 自上次 `List::prepaint` 以来已通过 `list_state.scroll_by` 走过的累计有符号像素。
    frame_scrolled_px: Cell<f32>,
    /// 滚动条刚发生拖动/轨道点击跳转，下次 `sync_on_render` 需清空旧分帧滚动余量并重置距离基线。
    scrollbar_jumped: Cell<bool>,
}

impl LayoutSync {
    fn mark_mutated(&self) {
        self.needs_layout.set(true);
    }

    fn mark_scrollbar_jumped(&self) {
        self.needs_layout.set(true);
        self.scrollbar_jumped.set(true);
    }

    fn mark_laid_out(&self) {
        self.needs_layout.set(false);
        self.frame_scrolled_px.set(0.0);
    }
}

/// 滚动条独立行高表：未测行保留 [`DEFAULT_ROW_HEIGHT_HINT_PX`]，凡实测过的行即刻回填并持久记住，
/// 彻底绕开 `gpui-fast` 首帧/改宽清零未测行高度导致滚动条长度乱跳及拖到 0% 落不到 `item 0` 的问题。
struct ScrollbarHeights {
    rows: Vec<f32>,
    /// 拖动滚动条期间冻结的总内容高度，防止中途新测行高度变化导致滑块漂移。
    drag_frozen_total: Option<f32>,
}

impl ScrollbarHeights {
    fn new(count: usize) -> Self {
        Self {
            rows: vec![DEFAULT_ROW_HEIGHT_HINT_PX; count],
            drag_frozen_total: None,
        }
    }

    fn reset(&mut self, count: usize) {
        self.rows.clear();
        self.rows.resize(count, DEFAULT_ROW_HEIGHT_HINT_PX);
        self.drag_frozen_total = None;
    }

    fn splice(&mut self, old_range: Range<usize>, new_count: usize) {
        if old_range.start <= old_range.end && old_range.end <= self.rows.len() {
            self.rows.splice(
                old_range,
                std::iter::repeat_n(DEFAULT_ROW_HEIGHT_HINT_PX, new_count),
            );
        }
    }

    /// `List::prepaint` 完成后，将当前视口及下方 overdraw 内已实测行的真实高度回填到行高表。
    fn sync_measured(&mut self, list_state: &ListState) {
        let count = list_state.item_count();
        if self.rows.len() != count {
            self.rows.resize(count, DEFAULT_ROW_HEIGHT_HINT_PX);
        }
        if count == 0 {
            return;
        }
        let vp = list_state.viewport_bounds();
        let cutoff_y = vp.bottom() + LIST_OVERDRAW + px(120.);
        let start = list_state.logical_scroll_top().item_ix.min(count);
        let mut none_streak = 0usize;
        for ix in start..count {
            if let Some(b) = list_state.bounds_for_item(ix) {
                none_streak = 0;
                let h = f32::from(b.size.height);
                if h > 0.0 {
                    self.rows[ix] = h;
                }
                if b.top() > cutoff_y {
                    break;
                }
            } else {
                none_streak += 1;
                // 允许跨过中间个别尚在异步解析的 >4KB Markdown 行，但连续多行未测即已出 overdraw
                if none_streak >= 16 {
                    break;
                }
            }
        }
    }

    fn live_total(&self) -> f32 {
        self.rows.iter().sum()
    }

    fn effective_total(&self) -> f32 {
        self.drag_frozen_total.unwrap_or_else(|| self.live_total())
    }

    /// 当前滚动位置下方（视口底边到最末行底边）的估算剩余高度。
    fn remaining_below_viewport(&self, list_state: &ListState) -> f32 {
        let vp_h = f32::from(list_state.viewport_bounds().size.height);
        if vp_h <= 0.0 || self.rows.is_empty() {
            return 0.0;
        }
        let top = list_state.logical_scroll_top();
        let ix = top.item_ix.min(self.rows.len());
        let above: f32 = self.rows[..ix].iter().sum::<f32>() + f32::from(top.offset_in_item);
        let live_total = self.live_total();
        (live_total - vp_h - above).max(0.0)
    }

    /// 将全表像素坐标映射到 `(item_ix, offset_in_item)`。
    fn locate_y(&self, target_y: f32) -> ListOffset {
        if self.rows.is_empty() {
            return ListOffset::default();
        }
        let mut acc = 0.0_f32;
        for (ix, &h) in self.rows.iter().enumerate() {
            let row_h = h.max(1.0);
            if acc + row_h > target_y || ix + 1 == self.rows.len() {
                let offset = (target_y - acc).clamp(0.0, (row_h - 1.0).max(0.0));
                return ListOffset {
                    item_ix: ix,
                    offset_in_item: px(offset),
                };
            }
            acc += row_h;
        }
        ListOffset {
            item_ix: self.rows.len() - 1,
            offset_in_item: px(0.),
        }
    }
}

/// 挂给 `ScrollBounce` 与 `.vertical_scrollbar` 的安全滚动条句柄。
#[derive(Clone)]
pub(super) struct TimelineScrollbarHandle {
    list_state: ListState,
    layout_sync: Rc<LayoutSync>,
    heights: Rc<RefCell<ScrollbarHeights>>,
}

impl ScrollbarHandle for TimelineScrollbarHandle {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.list_state.viewport_bounds()
    }

    fn content_size(&self) -> Size<Pixels> {
        let vp = self.list_state.viewport_bounds().size;
        let total = self.heights.borrow().effective_total();
        size(vp.width, px(total))
    }

    fn offset(&self) -> Point<Pixels> {
        let vp_h = f32::from(self.list_state.viewport_bounds().size.height);
        if vp_h <= 0.0 {
            return point(px(0.), px(0.));
        }
        let h = self.heights.borrow();
        let eff_max = (h.effective_total() - vp_h).max(0.0);
        if eff_max <= 0.0 {
            return point(px(0.), px(0.));
        }
        if self.list_state.is_following_tail() {
            return point(px(0.), px(-eff_max));
        }
        let live_total = h.live_total();
        let live_max = (live_total - vp_h).max(0.0);
        let top = self.list_state.logical_scroll_top();
        let ix = top.item_ix.min(h.rows.len());
        let raw_y = h.rows[..ix].iter().sum::<f32>() + f32::from(top.offset_in_item);
        let y = if h.drag_frozen_total.is_some() {
            if live_max > 0.0 {
                (raw_y / live_max).clamp(0.0, 1.0) * eff_max
            } else {
                0.0
            }
        } else {
            raw_y.clamp(0.0, live_max)
        };
        point(px(0.), px(-y))
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        let vp_h = f32::from(self.list_state.viewport_bounds().size.height);
        let count = self.list_state.item_count();
        if count == 0 || vp_h <= 0.0 {
            return;
        }
        let h = self.heights.borrow();
        let live_total = h.live_total();
        let live_max = (live_total - vp_h).max(0.0);
        let eff_max = (h.effective_total() - vp_h).max(0.0);
        if eff_max <= 0.0 {
            return;
        }
        let target_eff_y = (-f32::from(offset.y)).clamp(0.0, eff_max);

        if target_eff_y <= 0.5 {
            self.list_state.set_follow_mode(FollowMode::Normal);
            self.list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            self.layout_sync.mark_scrollbar_jumped();
            return;
        }
        if target_eff_y >= eff_max - 1.0 {
            self.list_state.set_follow_mode(FollowMode::Tail);
            self.list_state.scroll_to_end();
            self.layout_sync.mark_scrollbar_jumped();
            return;
        }

        let target_live_y = (target_eff_y / eff_max) * live_max;
        let mapped = h.locate_y(target_live_y);
        self.list_state.set_follow_mode(FollowMode::Normal);
        self.list_state.scroll_to(mapped);
        self.layout_sync.mark_scrollbar_jumped();
    }

    fn start_drag(&self) {
        let mut h = self.heights.borrow_mut();
        h.drag_frozen_total = Some(h.live_total());
    }

    fn end_drag(&self) {
        self.heights.borrow_mut().drag_frozen_total = None;
    }
}

pub(super) struct ChatScrollerState {
    list_state: ListState,
    layout_sync: Rc<LayoutSync>,
    scrollbar_heights: Rc<RefCell<ScrollbarHeights>>,
    /// 上一次稳定排版时的离底距离（重新跟随只认「朝末尾靠近」）。
    last_distance: f32,
    /// 上一次判定时「回到最新」是否该显示（只在它变了时通知视图）。
    jump_shown: bool,
    /// 尚未走完的滚动余量（正数向下，负数向上），下一帧渲染时接着走（见 [`MAX_SCROLL_STEP_PX`]）。
    pending_scroll: f32,
    /// 帧外（滚轮 / 按键当场）用完本帧预算或刚走完一步、等待本帧排版后再走下一段。
    awaiting_layout: bool,
}

impl ChatScrollerState {
    pub fn new(item_count: usize, cx: &mut Context<Self>) -> Self {
        let list_state = ListState::new(item_count, ListAlignment::Top, LIST_OVERDRAW);
        list_state.set_follow_mode(FollowMode::Tail);
        let weak = cx.weak_entity();
        list_state.set_scroll_handler(move |_, _, cx| {
            let weak = weak.clone();
            // 列表在调用处理器时还借着自己的内部状态，推迟到借用释放后再读
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| this.on_scrolled(cx));
            });
        });
        Self {
            list_state,
            layout_sync: Rc::new(LayoutSync::default()),
            scrollbar_heights: Rc::new(RefCell::new(ScrollbarHeights::new(item_count))),
            last_distance: 0.0,
            jump_shown: false,
            pending_scroll: 0.0,
            awaiting_layout: false,
        }
    }

    pub fn list_state(&self) -> &ListState {
        &self.list_state
    }

    pub fn scrollbar_handle(&self) -> TimelineScrollbarHandle {
        TimelineScrollbarHandle {
            list_state: self.list_state.clone(),
            layout_sync: Rc::clone(&self.layout_sync),
            heights: Rc::clone(&self.scrollbar_heights),
        }
    }

    /// 透传给底层 `ListState`：判断某一行当前测量高度是否已稳定（例如 >4KB Markdown 异步解析
    /// 尚未落地前返回 `false`，避免把临时占位高度锁死或破坏非贴底锚点）。
    pub fn set_item_measurement_readiness(
        &self,
        ready: impl Fn(usize, &gpui::App) -> bool + 'static,
    ) {
        self.list_state.set_item_measurement_readiness(ready);
    }

    pub fn item_count(&self) -> usize {
        self.list_state.item_count()
    }

    /// 读者离开了最新内容（没在跟随、也不在底部）。
    pub fn is_scrolled_up(&self) -> bool {
        if self.list_state.is_following_tail() || self.list_state.item_count() == 0 {
            return false;
        }
        match self.real_distance_from_bottom() {
            Some(dist) => dist > 1.0,
            None => self.list_state.viewport_bounds().size.height > px(0.),
        }
    }

    /// 排过版、且内容不满一屏（滚不动）。未测的行带估算高度，只有全量测完后才可能 `max <= 0`，
    /// 跟随尾部排版时会一路往回测到填满视口或 `item 0` 为止，不会把「没测到」误判成「不满一屏」。
    pub fn content_fits_viewport(&self) -> bool {
        self.list_state.viewport_bounds().size.height > px(0.)
            && self.list_state.item_count() > 0
            && self.list_state.max_offset_for_scrollbar().y <= px(0.)
    }

    pub fn is_following_tail(&self) -> bool {
        self.list_state.is_following_tail()
    }

    pub fn logical_scroll_top(&self) -> ListOffset {
        self.list_state.logical_scroll_top()
    }

    /// 基于最后一行实测坐标计算的离底像素距离；若最后一行不在已渲染区间（滚在上方历史里或
    /// 刚 `splice` 尚未排版）则返回 `None`。
    ///
    /// ⚠️ 这是判断是否「真正到达底部」的唯一权威来源：绝不能用 `max_offset - scroll_offset`
    /// 代替，否则尾部 `splice` 临时清零行高时会把离底 1200px 的读者误判成 `distance = 0` 踢回底部。
    fn real_distance_from_bottom(&self) -> Option<f32> {
        let count = self.list_state.item_count();
        if count == 0 {
            return Some(0.0);
        }
        let viewport = self.list_state.viewport_bounds();
        if viewport.size.height <= px(0.) {
            return None;
        }
        let last = self.list_state.bounds_for_item(count - 1)?;
        Some(f32::from(last.bottom() - viewport.bottom()).max(0.0))
    }

    /// 视口底边离内容底边的距离（px）；跟随中恒为 0。
    pub fn distance_from_bottom(&self) -> f32 {
        if self.list_state.is_following_tail() {
            return 0.0;
        }
        if let Some(real) = self.real_distance_from_bottom() {
            return real;
        }
        let est = self
            .scrollbar_heights
            .borrow()
            .remaining_below_viewport(&self.list_state);
        let count = self.list_state.item_count();
        let vp_h = self.viewport_height();
        if est <= FOLLOW_REARM_PX
            && count > 0
            && vp_h > 0.0
            && self.list_state.logical_scroll_top().item_ix + 1 < count
        {
            // 尾行不在视口内，防止估算偏矮导致「回到最新」按钮闪灭
            vp_h
        } else {
            est
        }
    }

    /// 是否显示「回到最新」：已脱离跟随且离底 >48px。
    pub fn shows_jump_button(&self) -> bool {
        shows_jump_to_latest(self.is_following_tail(), self.distance_from_bottom())
    }

    pub fn viewport_height(&self) -> f32 {
        f32::from(self.list_state.viewport_bounds().size.height)
    }

    /// 明确脱离贴底跟随：直接切到 `FollowMode::Normal`，堵死 `gpui-fast` 内部在
    /// `layout_items` / `set_offset_from_scrollbar` 里偷偷重新开启 `FollowState::Tail` 的路径。
    fn leave_follow_tail(&mut self) {
        self.list_state.set_follow_mode(FollowMode::Normal);
    }

    pub fn reset(&mut self, item_count: usize, cx: &mut Context<Self>) {
        self.list_state.reset(item_count);
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.scrollbar_heights.borrow_mut().reset(item_count);
        self.layout_sync.mark_mutated();
        self.last_distance = 0.0;
        self.pending_scroll = 0.0;
        self.awaiting_layout = false;
        cx.notify();
    }

    /// 把 `old_range` 换成 `count` 行；越界返回 `false` 且不动。首尾行的留白随位置变化，
    /// 涉及的邻行一并重测（同 `MessageScrollerState::splice`）。
    pub fn splice(
        &mut self,
        old_range: Range<usize>,
        count: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.valid_range(&old_range) {
            return false;
        }
        let neighbor = old_range.start.checked_sub(1);
        let touches_start = old_range.start == 0;
        self.scrollbar_heights
            .borrow_mut()
            .splice(old_range.clone(), count);
        self.list_state.splice(old_range, count);
        if let Some(last) = self.list_state.item_count().checked_sub(1) {
            self.list_state.remeasure_items(last..last + 1);
            if let Some(neighbor) = neighbor.filter(|n| *n != last) {
                self.list_state.remeasure_items(neighbor..neighbor + 1);
            }
        }
        if touches_start {
            for index in [0, count] {
                if index < self.list_state.item_count() {
                    self.list_state.remeasure_items(index..index + 1);
                }
            }
        }
        // 新插行尚未排版前高度为 0：挂起排版屏障并作废上次距离，防止下一帧误吸回底部
        self.layout_sync.mark_mutated();
        if !self.list_state.is_following_tail() {
            self.leave_follow_tail();
            self.last_distance = f32::NEG_INFINITY;
        }
        cx.notify();
        true
    }

    pub fn remeasure(&mut self, cx: &mut Context<Self>) {
        self.list_state.remeasure();
        self.layout_sync.mark_mutated();
        if !self.list_state.is_following_tail() {
            self.last_distance = f32::NEG_INFINITY;
        }
        cx.notify();
    }

    pub fn remeasure_items(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> bool {
        if !self.valid_range(&range) {
            return false;
        }
        self.list_state.remeasure_items(range);
        self.layout_sync.mark_mutated();
        if !self.list_state.is_following_tail() {
            self.last_distance = f32::NEG_INFINITY;
        }
        cx.notify();
        true
    }

    pub fn scroll_to_item(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        self.scroll_to_offset(
            ListOffset {
                item_ix: index,
                offset_in_item: px(0.),
            },
            cx,
        )
    }

    pub fn scroll_to_offset(&mut self, offset: ListOffset, cx: &mut Context<Self>) -> bool {
        if offset.item_ix >= self.list_state.item_count() {
            return false;
        }
        self.pending_scroll = 0.0;
        self.awaiting_layout = false;
        self.layout_sync.mark_mutated();
        self.leave_follow_tail();
        // 跳过去之后的第一次判定不重新跟随：先等排版落定再按真实底边距离判
        self.last_distance = f32::NEG_INFINITY;
        self.list_state.scroll_to(offset);
        cx.notify();
        true
    }

    /// 恢复跟随并滚到最新。
    pub fn scroll_to_end(&mut self, cx: &mut Context<Self>) {
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.list_state.scroll_to_end();
        self.last_distance = 0.0;
        self.pending_scroll = 0.0;
        self.awaiting_layout = false;
        cx.notify();
    }

    /// 鼠标滚轮 / 触控板垂直滚动（正数向下，负数向上）：
    /// - 同一帧内小步累加即时生效（0 帧延迟），超大步幅自动受 [`MAX_SCROLL_STEP_PX`] 约束分帧走完；
    /// - 反向输入立刻清除旧方向余量，手感跟手无粘滞；
    /// - 向上滚动绝不触发重接跟随，向下滚抵真实最后一行底边 ≤4px 时才重接 `FollowMode::Tail`。
    pub fn wheel_scroll(&mut self, delta: f32, cx: &mut Context<Self>) {
        if delta == 0.0 || self.list_state.item_count() == 0 {
            return;
        }
        if self.pending_scroll != 0.0 && self.pending_scroll.signum() != delta.signum() {
            self.pending_scroll = 0.0;
        }
        self.pending_scroll += delta;
        let allow_rearm = delta > 0.0;
        let used = self.layout_sync.frame_scrolled_px.get().abs();
        let budget = (MAX_SCROLL_STEP_PX - used).max(0.0);
        if budget >= 1.0 && !self.layout_sync.needs_layout.get() {
            self.step_pending_scroll_with_budget(budget);
            if self.pending_scroll != 0.0 {
                self.awaiting_layout = true;
            }
        } else {
            self.awaiting_layout = true;
        }
        let _ = self.settle(allow_rearm);
        cx.notify();
    }

    /// 按像素滚动（正数向下，供键盘 PageUp/PageDown/方向键/Space 使用）。
    /// 往上立即脱离跟随；一步超过 [`MAX_SCROLL_STEP_PX`] 的分帧走完。
    pub fn scroll_by(&mut self, delta: f32, cx: &mut Context<Self>) {
        if delta == 0.0 {
            return;
        }
        self.pending_scroll = delta;
        let used = self.layout_sync.frame_scrolled_px.get().abs();
        let budget = (MAX_SCROLL_STEP_PX - used).max(0.0);
        if budget >= 1.0 {
            self.step_pending_scroll_with_budget(budget);
        }
        // 这一步是在帧外走的：紧接着的那次 render 还没排过版，若还有余量则等排版后再走
        self.awaiting_layout = true;
        let _ = self.settle(delta > 0.0);
        cx.notify();
    }

    /// 还有没走完的分帧滚动（测试用）。
    #[cfg(test)]
    pub fn has_pending_scroll(&self) -> bool {
        self.pending_scroll != 0.0
    }

    /// 在 `budget`（≤ [`MAX_SCROLL_STEP_PX`]）内走一步待走滚动。
    fn step_pending_scroll_with_budget(&mut self, budget: f32) {
        let delta = self.pending_scroll;
        if delta == 0.0 || budget <= 0.0 {
            return;
        }
        let step = delta.clamp(-budget, budget);
        self.pending_scroll = if (delta - step).abs() < 0.5 {
            0.0
        } else {
            delta - step
        };
        if step < 0.0 {
            self.leave_follow_tail();
            self.list_state.scroll_by(px(step));
            self.layout_sync
                .frame_scrolled_px
                .set(self.layout_sync.frame_scrolled_px.get() + step);
        } else if self.list_state.is_following_tail() {
            // 跟随中已经在底，往下没得走
            self.pending_scroll = 0.0;
        } else if !self.layout_sync.needs_layout.get()
            && let Some(real_dist) = self.real_distance_from_bottom()
            && real_dist <= step + FOLLOW_REARM_PX
        {
            // 已抵达真实最后一行底边（≤4px）：直接稳贴底部并恢复跟随，不让 `scroll_by` 越过 item_count
            self.pending_scroll = 0.0;
            self.list_state.set_follow_mode(FollowMode::Tail);
            self.list_state.scroll_to_end();
            self.last_distance = 0.0;
        } else {
            self.list_state.scroll_by(px(step));
            self.layout_sync
                .frame_scrolled_px
                .set(self.layout_sync.frame_scrolled_px.get() + step);
        }
    }

    /// 滚到最顶（脱离跟随）。
    pub fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        if self.list_state.item_count() == 0 {
            return;
        }
        self.pending_scroll = 0.0;
        self.awaiting_layout = false;
        self.layout_sync.mark_mutated();
        self.leave_follow_tail();
        self.last_distance = f32::NEG_INFINITY;
        self.list_state.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        let _ = self.settle(false);
        cx.notify();
    }

    /// 是否已经贴在最顶（`item 0, offset == 0`），供 macOS 弹性回弹判边缘。
    fn is_at_top_edge(&self) -> bool {
        let top = self.list_state.logical_scroll_top();
        top.item_ix == 0 && top.offset_in_item <= px(0.5)
    }

    /// 是否已经贴在真实最底，供 macOS 弹性回弹判边缘。
    fn is_at_bottom_edge(&self) -> bool {
        self.list_state.is_following_tail()
            || self
                .real_distance_from_bottom()
                .is_some_and(|d| d <= 0.5)
    }

    /// 每次滚动之后：仅当最后一行真实底边进入视口且离底 ≤4px、朝末尾靠近时重新跟随。
    /// 只在跟随态或「回到最新」显隐变了时通知 —— 视图观察本实体，逐像素通知会让整页跟着重排。
    fn on_scrolled(&mut self, cx: &mut Context<Self>) {
        if self.settle(true) {
            cx.notify();
        }
    }

    /// [`Self::on_scrolled`] 的判定部分；返回跟随态或按钮显隐有没有变。
    ///
    /// 只有当 `allow_rearm_follow == true`、无待排版布局变更、且最后一行真实底边坐标
    /// `real_distance_from_bottom()` 可见且 ≤4px 朝底靠近时，才重新接回 `FollowMode::Tail`。
    fn settle(&mut self, allow_rearm_follow: bool) -> bool {
        let shown_before = self.jump_shown;
        let following_before = self.list_state.is_following_tail();
        // 经滚动条拖动脱离跟随时，把底层模式一并降成 Normal，堵死 gpui-fast 内部自动吸底
        if !following_before {
            self.leave_follow_tail();
        }
        let layout_ready = !self.layout_sync.needs_layout.get()
            && self.list_state.viewport_bounds().size.height > px(0.);
        if layout_ready {
            if let Some(real_dist) = self.real_distance_from_bottom() {
                if allow_rearm_follow
                    && should_rearm_follow(following_before, real_dist, self.last_distance)
                {
                    self.list_state.set_follow_mode(FollowMode::Tail);
                    self.last_distance = 0.0;
                } else {
                    self.last_distance = real_dist;
                }
            } else {
                // 最后一行已不在视口内，记录一个明确大于阈值的基准，等用户再滚近到底时可重新跟随
                self.last_distance = self.distance_from_bottom().max(self.viewport_height());
            }
        }
        self.jump_shown = self.shows_jump_button();
        self.jump_shown != shown_before || self.list_state.is_following_tail() != following_before
    }

    /// 渲染前同步：接着走完分帧滚动余量，并补判拖动滚动条后的跟随态 / 按钮显隐。
    /// 返回 `true` = 还有没走完的滚动，调用方要再请求一帧。
    pub fn sync_on_render(&mut self, allow_rearm_follow: bool) -> bool {
        if self.layout_sync.scrollbar_jumped.replace(false) {
            self.pending_scroll = 0.0;
            self.awaiting_layout = false;
            if !self.list_state.is_following_tail() {
                self.last_distance = f32::NEG_INFINITY;
            } else {
                self.last_distance = 0.0;
            }
        }
        let mut stepped_down = false;
        if std::mem::take(&mut self.awaiting_layout) || self.layout_sync.needs_layout.get() {
            // 本帧有未落地的布局变更或上一步在帧外走完：这一帧先排版，下一帧再走余量
        } else if self.pending_scroll != 0.0 {
            stepped_down = self.pending_scroll > 0.0;
            self.step_pending_scroll_with_budget(MAX_SCROLL_STEP_PX);
        }
        // 只有非向上滚动期间、且本帧无待排版变更，才允许拖滚动条到底时重接跟随
        let can_rearm = allow_rearm_follow && (stepped_down || self.pending_scroll >= 0.0);
        let _ = self.settle(can_rearm);
        self.pending_scroll != 0.0
    }

    /// 外部手势（macOS 回弹等）滚了列表本身时转告：作废未走完的分帧滚动。
    pub fn note_external_scroll(&mut self, cx: &mut Context<Self>) {
        self.pending_scroll = 0.0;
        self.awaiting_layout = false;
        self.on_scrolled(cx);
    }

    fn valid_range(&self, range: &Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.list_state.item_count()
    }
}

/// 包装 `gpui::list` 的安全滚轮层（见文件头说明）。
pub(super) fn safe_list_wheel(
    scroller: Entity<ChatScrollerState>,
    child: impl IntoElement,
    cx: &App,
) -> SafeListWheel {
    let sc = scroller.read(cx);
    let list_state = sc.list_state.clone();
    let layout_sync = Rc::clone(&sc.layout_sync);
    let scrollbar_heights = Rc::clone(&sc.scrollbar_heights);
    SafeListWheel {
        scroller,
        list_state,
        layout_sync,
        scrollbar_heights,
        child: child.into_any_element(),
    }
}

pub(super) struct SafeListWheel {
    scroller: Entity<ChatScrollerState>,
    list_state: ListState,
    layout_sync: Rc<LayoutSync>,
    scrollbar_heights: Rc<RefCell<ScrollbarHeights>>,
    child: AnyElement,
}

impl Element for SafeListWheel {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.child.prepaint(window, cx);
        // `List::prepaint` 刚刚完成视口与上下 1000px overdraw 测量：回填实测行高并解除排版屏障
        self.scrollbar_heights
            .borrow_mut()
            .sync_measured(&self.list_state);
        self.layout_sync.mark_laid_out();
        hitbox
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // 先画子元素，让内层 ChainedScroll（推理/工具内滚框）与表格横向滚轮在 Capture 阶段先注册、先响应
        self.child.paint(window, cx);
        let hitbox = hitbox.clone();
        let scroller = self.scroller.clone();
        let view = window.current_view();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                return;
            }
            let delta = event.delta.pixel_delta(px(WHEEL_LINE_PX));
            if delta.y == px(0.) || delta.x.abs() > delta.y.abs() {
                return;
            }
            // macOS 触控板像素手势顶到边界时放行给外层 ScrollBounce 做弹性回弹
            if cfg!(target_os = "macos") && matches!(event.delta, ScrollDelta::Pixels(_)) {
                let sc = scroller.read(cx);
                let at_edge = (delta.y > px(0.) && sc.is_at_top_edge())
                    || (delta.y < px(0.) && sc.is_at_bottom_edge());
                if at_edge {
                    return;
                }
            }
            scroller.update(cx, |sc, cx| sc.wheel_scroll(-f32::from(delta.y), cx));
            cx.stop_propagation();
            cx.notify(view);
        });
    }
}
