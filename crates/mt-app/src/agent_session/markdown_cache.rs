//! 聊天时间线的视图级 Markdown `TextViewState` 缓存。
//!
//! 未托管的 `TextView::markdown(id, text)` 把 `TextViewState` 存进 `window.use_keyed_state`，
//! 页签切走卸载或祖先元素路径变更时会被 GPUI 销毁；再次切回重建后，凡超过 `gpui-base`
//! 4KB 同步阈值的正文都走后台线程异步解析，首帧自然高度为 0px，导致 `gpui::list`
//! （`FollowMode::Tail`）从尾部倒推到 `item_ix = 0` 闪现会话顶部内容，或在非贴底阅读时
//! 触发 `max_offset = 0` 误重接跟随。
//!
//! 本缓存把 `Entity<TextViewState>` 保活在 `AgentSessionView` 上：
//! - **热切换**：直接复用已解析好的 `TextViewState`，首帧精确高度、零异步、零闪烁；
//! - **冷恢复 / 后台新增 >4KB 回复**：首帧用 `rendered_text().source().is_empty()` 精确判定
//!   首次异步解析未完成，渲染侧配合保守占位高度 `min_h` 与 `ListState::set_item_measurement_readiness`
//!   保护滚位不坍缩；后台解析落地触发 `observe` 回调，精确 `remeasure_items` 该行并撤掉占位；
//! - **会话内查找**：`find.rs` 与时间线共用同一份 `Entity<TextViewState>`，开关查找条也零重建。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{App, AppContext as _, Entity, SharedString, Subscription, WeakEntity};
use gpui_base::TextViewState;

use super::AgentSessionView;
use super::timeline::{RowSegment, TimelineRow, WorkLogEntry};

/// 单会话保留的最大 `TextViewState` 数量；超出后按最近使用代次淘汰最早的远古条目。
const MAX_CACHED_MARKDOWN_STATES: usize = 256;
/// 淘汰后的目标水位，避免在上限附近逐条抖动。
const EVICT_TARGET_MARKDOWN_STATES: usize = 192;
/// 视图初始化 / 冷恢复时预热的尾部行数（覆盖常规视口及少量 overdraw）。
const PREWARM_TAIL_ROWS: usize = 4;

struct MarkdownCacheEntry {
    state: Entity<TextViewState>,
    source: SharedString,
    pending_initial_parse: bool,
    last_used_epoch: u64,
    observe: Option<Subscription>,
}

#[derive(Default)]
struct MarkdownStateCache {
    entries: HashMap<SharedString, MarkdownCacheEntry>,
    epoch: u64,
}

/// 视图级 Markdown 状态缓存的共享句柄（单线程 UI 侧零锁共享给渲染闭包与 `ListState` 就绪谓词）。
#[derive(Clone)]
pub(super) struct MarkdownCacheHandle {
    inner: Rc<RefCell<MarkdownStateCache>>,
    view: WeakEntity<AgentSessionView>,
}

/// 某段非空 Markdown 是否尚在首次异步解析中（`gpui-base` 解析落地前 `document.source` 为空）。
///
/// 同步解析（≤4KB）与已落地过的文档（含后续 `set_text` / `push_str` 期间，旧文档保留在屏上）
/// `rendered_text().source()` 均非空，故无假阳性。
pub(super) fn is_initial_parse_pending(
    state: &Entity<TextViewState>,
    source: &str,
    cx: &App,
) -> bool {
    !source.is_empty() && state.read(cx).rendered_text().source().is_empty()
}

/// 一行中所有可能进入本缓存的 Markdown 段 ID（顺序与 `message_rows` / `timeline` 一致）。
fn visit_row_markdown_ids(row: &TimelineRow, mut f: impl FnMut(&str)) {
    match row {
        TimelineRow::UserBubble { key, text, .. } if !text.is_empty() => {
            f(&format!("user-md-{key}"));
        }
        TimelineRow::AssistantMessage { key, segments, .. } => match segments {
            Some(segments) => {
                for (i, seg) in segments.iter().enumerate() {
                    match seg {
                        RowSegment::Markdown(_) => f(&format!("{key}-seg{i}")),
                        RowSegment::Mermaid { .. } => f(&format!("{key}-seg{i}-src")),
                        RowSegment::Images(_) => {}
                    }
                }
            }
            None => f(key),
        },
        TimelineRow::WorkLog { entries, .. } => {
            for entry in entries {
                if let WorkLogEntry::Thinking { id, text, .. } = entry
                    && !text.trim().is_empty()
                {
                    f(&format!("think-md-{id}"));
                }
            }
        }
        TimelineRow::SubagentSummary { subagents, .. } => {
            for sub in subagents {
                if !sub.output_preview.trim().is_empty() {
                    f(&format!("sub-result-{}", sub.id));
                }
            }
        }
        _ => {}
    }
}

/// 一行中默认展开的正文段（用于新建视图时预热尾部几行，不预热折叠中的思考/子代理）。
fn visit_row_prewarm_segments(row: &TimelineRow, mut f: impl FnMut(SharedString, SharedString)) {
    match row {
        TimelineRow::UserBubble {
            key, text, content, ..
        } if !text.is_empty() => {
            f(
                SharedString::from(format!("user-md-{key}")),
                content.clone(),
            );
        }
        TimelineRow::AssistantMessage {
            key,
            content,
            segments,
            ..
        } => match segments {
            Some(segments) => {
                for (i, seg) in segments.iter().enumerate() {
                    match seg {
                        RowSegment::Markdown(text) => {
                            f(SharedString::from(format!("{key}-seg{i}")), text.clone());
                        }
                        RowSegment::Mermaid { fence, .. } => {
                            f(
                                SharedString::from(format!("{key}-seg{i}-src")),
                                fence.clone(),
                            );
                        }
                        RowSegment::Images(_) => {}
                    }
                }
            }
            None => f(SharedString::from(key.clone()), content.clone()),
        },
        _ => {}
    }
}

/// 反查某个 Markdown 段 ID 属于当前行表中的哪一行（解析落地后用于精确 `remeasure_items`）。
pub(super) fn find_row_index_for_seg(rows: &[TimelineRow], seg_id: &str) -> Option<usize> {
    for (ix, row) in rows.iter().enumerate() {
        let mut matched = false;
        visit_row_markdown_ids(row, |id| {
            if id == seg_id {
                matched = true;
            }
        });
        if matched {
            return Some(ix);
        }
    }
    None
}

impl MarkdownCacheHandle {
    pub(super) fn new(view: WeakEntity<AgentSessionView>) -> Self {
        Self {
            inner: Rc::new(RefCell::new(MarkdownStateCache::default())),
            view,
        }
    }

    /// 每次视图 `render` 开头推进一次使用代次，供 LRU 淘汰区分本帧活跃条目。
    pub(super) fn begin_frame(&self) {
        let mut guard = self.inner.borrow_mut();
        guard.epoch = guard.epoch.wrapping_add(1);
    }

    /// 取或建指定段的 `Entity<TextViewState>`，返回 `(state, pending_initial_parse)`。
    ///
    /// ⚠️ 绝不在持有 `RefCell` 借用期间调用 `cx.new` / `state.update` / `cx.observe`，
    /// 避免任何同步观察者回调导致双重借用 panic。
    pub(super) fn ensure(
        &self,
        id: &SharedString,
        text: &SharedString,
        cx: &mut App,
    ) -> (Entity<TextViewState>, bool) {
        // 1. 短借查找与续命
        let existing = {
            let mut guard = self.inner.borrow_mut();
            let epoch = guard.epoch;
            guard.entries.get_mut(id).map(|entry| {
                entry.last_used_epoch = epoch;
                let same_source = (entry.source.as_ptr() == text.as_ptr()
                    && entry.source.len() == text.len())
                    || entry.source == *text;
                (
                    entry.state.clone(),
                    same_source,
                    entry.pending_initial_parse,
                    entry.observe.is_some(),
                )
            })
        };

        if let Some((state, same_source, was_pending, has_observe)) = existing {
            if same_source {
                let pending = if was_pending {
                    let still = is_initial_parse_pending(&state, text.as_str(), cx);
                    if !still && let Some(entry) = self.inner.borrow_mut().entries.get_mut(id) {
                        entry.pending_initial_parse = false;
                    }
                    still
                } else {
                    false
                };
                return (state, pending);
            }
            // 正文变化：调 set_text（内部自动按前缀扩展走 push_str 保 stream_fade）
            state.update(cx, |s, cx| s.set_text(text.as_str(), cx));
            let pending = is_initial_parse_pending(&state, text.as_str(), cx);
            let new_observe = if pending && !has_observe {
                Some(self.observe_initial_parse(id, &state, cx))
            } else {
                None
            };
            if let Some(entry) = self.inner.borrow_mut().entries.get_mut(id) {
                entry.source = text.clone();
                entry.pending_initial_parse = pending;
                if let Some(sub) = new_observe {
                    entry.observe = Some(sub);
                }
            }
            return (state, pending);
        }

        // 2. 未命中：放借后新建 Entity<TextViewState>
        let source_text = text.clone();
        let state = cx.new(|cx| TextViewState::markdown(source_text.as_str(), cx));
        let pending = is_initial_parse_pending(&state, source_text.as_str(), cx);
        let observe = pending.then(|| self.observe_initial_parse(id, &state, cx));

        // 3. 短借写入并检查容量水位
        {
            let mut guard = self.inner.borrow_mut();
            let epoch = guard.epoch;
            guard.entries.insert(
                id.clone(),
                MarkdownCacheEntry {
                    state: state.clone(),
                    source: source_text,
                    pending_initial_parse: pending,
                    last_used_epoch: epoch,
                    observe,
                },
            );
            Self::evict_if_needed(&mut guard);
        }
        (state, pending)
    }

    fn observe_initial_parse(
        &self,
        id: &SharedString,
        state: &Entity<TextViewState>,
        cx: &mut App,
    ) -> Subscription {
        let initial_rendered = state.read(cx).rendered_text();
        let cache_weak = Rc::downgrade(&self.inner);
        let view_weak = self.view.clone();
        let seg_id = id.clone();
        cx.observe(state, move |state, cx| {
            let Some(cache) = cache_weak.upgrade() else {
                return;
            };
            let (was_pending, source) = {
                let guard = cache.borrow();
                let Some(entry) = guard.entries.get(&seg_id) else {
                    return;
                };
                (entry.pending_initial_parse, entry.source.clone())
            };
            if !was_pending {
                return;
            }
            if !is_initial_parse_pending(&state, source.as_str(), cx)
                || state.read(cx).rendered_text() != initial_rendered
            {
                if let Some(entry) = cache.borrow_mut().entries.get_mut(&seg_id) {
                    entry.pending_initial_parse = false;
                }
                let view_weak = view_weak.clone();
                let seg_id = seg_id.clone();
                cx.defer(move |cx| {
                    let _ = view_weak.update(cx, |view, cx| {
                        view.on_markdown_parse_settled(&seg_id, cx);
                    });
                });
            }
        })
    }

    fn evict_if_needed(guard: &mut MarkdownStateCache) {
        if guard.entries.len() <= MAX_CACHED_MARKDOWN_STATES {
            return;
        }
        let current_epoch = guard.epoch;
        let mut victims: Vec<(u64, SharedString)> = guard
            .entries
            .iter()
            .filter(|(_, e)| !e.pending_initial_parse && e.last_used_epoch != current_epoch)
            .map(|(k, e)| (e.last_used_epoch, k.clone()))
            .collect();
        victims.sort_by_key(|(epoch, _)| *epoch);
        let to_remove = guard
            .entries
            .len()
            .saturating_sub(EVICT_TARGET_MARKDOWN_STATES);
        for (_, key) in victims.into_iter().take(to_remove) {
            guard.entries.remove(&key);
        }
    }

    /// 预热末尾几行的默认展开正文，让冷恢复会话尽早在后台完成 >4KB Markdown 解析。
    pub(super) fn prewarm_tail(&self, rows: &[TimelineRow], cx: &mut App) {
        let start = rows.len().saturating_sub(PREWARM_TAIL_ROWS);
        for row in &rows[start..] {
            visit_row_prewarm_segments(row, |id, text| {
                let _ = self.ensure(&id, &text, cx);
            });
        }
    }

    /// 行表变更后丢弃已经不在当前行表里的过期条目（防止翻页历史 / Rewind 后残留旧实体）。
    pub(super) fn retain_for_rows(&self, rows: &[TimelineRow]) {
        let mut live: HashSet<String> = HashSet::new();
        for row in rows {
            visit_row_markdown_ids(row, |id| {
                live.insert(id.to_string());
            });
        }
        self.inner
            .borrow_mut()
            .entries
            .retain(|k, _| live.contains(k.as_ref()));
    }

    /// 检查某一行是否所有已创建的 Markdown 段都已完成首次解析（供 `ListState` 就绪谓词用）。
    pub(super) fn is_row_ready(&self, row: &TimelineRow, cx: &App) -> bool {
        let guard = self.inner.borrow();
        let mut ready = true;
        visit_row_markdown_ids(row, |id| {
            if !ready {
                return;
            }
            if let Some(entry) = guard.entries.get(id)
                && entry.pending_initial_parse
                && is_initial_parse_pending(&entry.state, entry.source.as_str(), cx)
            {
                ready = false;
            }
        });
        ready
    }

    /// 当前是否还有任何正在首次异步解析中的 Markdown 段。
    pub(super) fn has_pending(&self, cx: &App) -> bool {
        let guard = self.inner.borrow();
        guard.entries.values().any(|e| {
            e.pending_initial_parse && is_initial_parse_pending(&e.state, e.source.as_str(), cx)
        })
    }

    /// 测试用：当前缓存条目数。
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner.borrow().entries.len()
    }
}
