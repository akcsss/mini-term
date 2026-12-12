//! 时间线投影行的最小变化区间计算（无 GPUI 依赖）。
//!
//! 配合 `gpui_component::message_scroller::MessageScrollerState` 的
//! `splice` / `remeasure_items`，避免每次增量刷新都整表重测，同时保证
//! 中间行（如工具卡状态变化、展开详情）也能精准触发重测而不被裁切。

use std::ops::Range;

/// 将旧投影行与新投影行比对后得出的最小结构补丁（先把首尾 `row_key` 相同的行剥离出 `splice`，
/// 只对真正增删或换 key 的中间片段做 `splice`，避免把仅改了属性/按钮显隐的同行卷进 `splice`
/// 而清零其 `offset_in_item` 和已测高度）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowPatch {
    /// 真正需要结构增删/换键的最小切片 `(old_range, new_count)`。
    pub splice: Option<(Range<usize>, usize)>,
    /// 执行完 `splice` 后，按**新行表下标**需要重测高度的区间（`row_key` 未变、内容有变）。
    pub remeasure: Vec<Range<usize>>,
}

impl RowPatch {
    pub fn is_empty(&self) -> bool {
        self.splice.is_none() && self.remeasure.is_empty()
    }
}

/// 计算从 `old` 到 `new` 的最小结构补丁：
/// 1. 剥离内容完全一致的最长前缀与后缀；
/// 2. 在剩余变化区间内，再按 `row_key()` 剥离键一致的前缀与后缀，使 `splice` 收敛到真正增删/换键
///    的最小核心区间，同行内容更新只走 `remeasure` 以保留滚动锚点与 `offset_in_item`。
pub fn plan_row_patch<T: KeyedRow>(old: &[T], new: &[T]) -> RowPatch {
    let old_len = old.len();
    let new_len = new.len();

    let mut eq_prefix = 0usize;
    let min_len = old_len.min(new_len);
    while eq_prefix < min_len && old[eq_prefix] == new[eq_prefix] {
        eq_prefix += 1;
    }
    if eq_prefix == old_len && eq_prefix == new_len {
        return RowPatch::default();
    }

    let mut eq_suffix = 0usize;
    let max_eq_suffix = (old_len - eq_prefix).min(new_len - eq_prefix);
    while eq_suffix < max_eq_suffix && old[old_len - 1 - eq_suffix] == new[new_len - 1 - eq_suffix]
    {
        eq_suffix += 1;
    }

    let old_diff_end = old_len - eq_suffix;
    let new_diff_end = new_len - eq_suffix;

    // 在差异区间内继续按 row_key 对齐前缀
    let mut key_prefix = eq_prefix;
    let max_key_prefix = old_diff_end.min(new_diff_end);
    while key_prefix < max_key_prefix && old[key_prefix].row_key() == new[key_prefix].row_key() {
        key_prefix += 1;
    }

    // 在剩余区间内继续按 row_key 对齐后缀
    let mut key_suffix = 0usize;
    let max_key_suffix = (old_diff_end - key_prefix).min(new_diff_end - key_prefix);
    while key_suffix < max_key_suffix
        && old[old_diff_end - 1 - key_suffix].row_key()
            == new[new_diff_end - 1 - key_suffix].row_key()
    {
        key_suffix += 1;
    }

    let splice_old_start = key_prefix;
    let splice_old_end = old_diff_end - key_suffix;
    let splice_new_start = key_prefix;
    let splice_new_end = new_diff_end - key_suffix;

    let splice = if splice_old_start < splice_old_end || splice_new_start < splice_new_end {
        Some((
            splice_old_start..splice_old_end,
            splice_new_end - splice_new_start,
        ))
    } else {
        None
    };

    let mut remeasure = Vec::new();
    // 收集 key 未变但内容实际改变的精确区间（按新行表下标）
    let mut push_changed_runs = |old_base: usize, new_base: usize, len: usize| {
        let mut i = 0usize;
        while i < len {
            if old[old_base + i] != new[new_base + i] {
                let start = i;
                i += 1;
                while i < len && old[old_base + i] != new[new_base + i] {
                    i += 1;
                }
                remeasure.push((new_base + start)..(new_base + i));
            } else {
                i += 1;
            }
        }
    };
    push_changed_runs(eq_prefix, eq_prefix, key_prefix - eq_prefix);
    push_changed_runs(splice_old_end, splice_new_end, key_suffix);

    RowPatch { splice, remeasure }
}

/// 将旧投影行与新投影行比对后得出的最小更新操作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowDiff {
    /// 行数与每行内容完全一致，无需触碰虚拟列表。
    Unchanged,
    /// 行数不变且对应位置的稳定键相同，仅 `range` 内的行内容有变化，只需重测高度。
    Remeasure(Range<usize>),
    /// 增删行或行身份发生变化，需要将旧切片 `old_range` 替换为 `new_count` 行。
    Splice {
        old_range: Range<usize>,
        new_count: usize,
    },
}

/// 具备稳定行标识（key）的投影行，供最小区间比对区分「同行更新」与「结构变更」。
pub trait KeyedRow: PartialEq {
    fn row_key(&self) -> &str;
}

/// 计算从 `old` 到 `new` 的最小变化区间。
///
/// 算法：先求最长相等前缀与最长相等后缀（严格内容相等 `PartialEq`）；
/// - 若完全一致则返回 `Unchanged`；
/// - 若中间段长度相等且每个位置的 `row_key()` 一一相同，则返回 `Remeasure(start..end)`
///   以保留滚动锚点；
/// - 否则返回 `Splice { old_range, new_count }`。
pub fn diff_keyed_rows<T: KeyedRow>(old: &[T], new: &[T]) -> RowDiff {
    let old_len = old.len();
    let new_len = new.len();

    let mut prefix = 0usize;
    let min_len = old_len.min(new_len);
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }

    if prefix == old_len && prefix == new_len {
        return RowDiff::Unchanged;
    }

    let mut suffix = 0usize;
    let max_suffix = (old_len - prefix).min(new_len - prefix);
    while suffix < max_suffix && old[old_len - 1 - suffix] == new[new_len - 1 - suffix] {
        suffix += 1;
    }

    let old_end = old_len - suffix;
    let new_end = new_len - suffix;
    let old_span = old_end - prefix;
    let new_span = new_end - prefix;

    if old_span == new_span && (prefix..old_end).all(|i| old[i].row_key() == new[i].row_key()) {
        RowDiff::Remeasure(prefix..old_end)
    } else {
        RowDiff::Splice {
            old_range: prefix..old_end,
            new_count: new_span,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Row(&'static str, &'static str);

    impl KeyedRow for Row {
        fn row_key(&self) -> &str {
            self.0
        }
    }

    #[test]
    fn unchanged_returns_noop() {
        let a = vec![Row("u1", "hi"), Row("a1", "ok")];
        assert_eq!(diff_keyed_rows(&a, &a), RowDiff::Unchanged);
    }

    #[test]
    fn tail_streaming_updates_only_last_row() {
        let old = vec![Row("u1", "hi"), Row("t1", "hel")];
        let new = vec![Row("u1", "hi"), Row("t1", "hello")];
        assert_eq!(diff_keyed_rows(&old, &new), RowDiff::Remeasure(1..2));
    }

    #[test]
    fn middle_tool_status_change_remeasures_exact_middle_row() {
        let old = vec![
            Row("u1", "run"),
            Row("w1", "running"),
            Row("a1", "stream"),
            Row("f1", "footer"),
        ];
        let new = vec![
            Row("u1", "run"),
            Row("w1", "completed"),
            Row("a1", "stream"),
            Row("f1", "footer"),
        ];
        assert_eq!(diff_keyed_rows(&old, &new), RowDiff::Remeasure(1..2));
    }

    #[test]
    fn append_new_rows_produces_tail_splice() {
        let old = vec![Row("u1", "hi")];
        let new = vec![Row("u1", "hi"), Row("a1", "yo"), Row("f1", "done")];
        assert_eq!(
            diff_keyed_rows(&old, &new),
            RowDiff::Splice {
                old_range: 1..1,
                new_count: 2,
            }
        );
    }

    #[test]
    fn prepend_history_produces_head_splice() {
        let old = vec![Row("u2", "later"), Row("a2", "reply")];
        let new = vec![
            Row("u1", "earlier"),
            Row("a1", "old"),
            Row("u2", "later"),
            Row("a2", "reply"),
        ];
        assert_eq!(
            diff_keyed_rows(&old, &new),
            RowDiff::Splice {
                old_range: 0..0,
                new_count: 2,
            }
        );
    }

    #[test]
    fn key_replacement_with_same_len_uses_splice() {
        let old = vec![Row("u1", "hi"), Row("tail", "abc")];
        let new = vec![Row("u1", "hi"), Row("block-0", "abc")];
        assert_eq!(
            diff_keyed_rows(&old, &new),
            RowDiff::Splice {
                old_range: 1..2,
                new_count: 1,
            }
        );
    }

    #[test]
    fn clear_all_rows_splices_full_range() {
        let old = vec![Row("u1", "hi"), Row("a1", "ok")];
        let new: Vec<Row> = vec![];
        assert_eq!(
            diff_keyed_rows(&old, &new),
            RowDiff::Splice {
                old_range: 0..2,
                new_count: 0,
            }
        );
    }

    #[test]
    fn patch_preserves_same_key_prefix_when_tail_row_removed() {
        // 典型回合结束：前面第 8 轮回复仅改了按钮显隐（row_key 没变），末尾删掉 1 条 ActivityLine
        let old = vec![
            Row("u8", "q8"),
            Row("a8", "always_visible=true"),
            Row("u9", "q9"),
            Row("a9", "streaming"),
            Row("act9", "working"),
        ];
        let new = vec![
            Row("u8", "q8"),
            Row("a8", "always_visible=false"),
            Row("u9", "q9"),
            Row("a9", "finished"),
        ];
        let patch = plan_row_patch(&old, &new);
        assert_eq!(
            patch.splice,
            Some((4..5, 0)),
            "只应 splice 真正消失的 act9，绝不把 a8 卷进 splice 清零其滚动偏移"
        );
        assert_eq!(patch.remeasure, vec![1..2, 3..4]);
    }

    #[test]
    fn patch_splits_same_key_suffix_when_middle_row_inserted() {
        let old = vec![Row("u1", "a"), Row("a1", "v1"), Row("a2", "v1")];
        let new = vec![
            Row("u1", "a"),
            Row("new", "inserted"),
            Row("a1", "v2"),
            Row("a2", "v1"),
        ];
        let patch = plan_row_patch(&old, &new);
        assert_eq!(patch.splice, Some((1..1, 1)));
        assert_eq!(patch.remeasure, vec![2..3]);
    }
}
