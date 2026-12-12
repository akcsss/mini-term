//! B5 隐藏桌面 E2E 发现的问题的回归测试（点图即崩、PageUp 步长、NEW 分隔线、链接 / 图片布局等）。
//!
//! 与 `e2e_fix_tests` 同一路子：尽量经真实事件链路（鼠标点击、`simulate_keystrokes`、页签切换）走到。

use super::*;
use mt_app_core::agent_session::{AgentDriverKind, DriverEvent, ToolStatus, TurnOutcome};
use mt_service::agent_session::CreateSessionRequest;

fn init_app(cx: &mut gpui::TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_component::init);
    cx.update(toast::init);
    cx.update(crate::menu::init);
    cx.update(crate::hotkeys::bind_keys);
}

fn new_session(mgr: &Arc<AgentSessionManager>, cwd: PathBuf) -> AgentSessionId {
    mgr.create_session(CreateSessionRequest {
        project_id: "p1".into(),
        driver: AgentDriverKind::ClaudeStream,
        cwd,
        worktree_branch: None,
        model: None,
        effort: None,
        permission_mode: PermissionMode::Manual,
        warm_connect: false,
        ephemeral: true,
    })
    .id
}

/// 独立视图（会话没挂进项目布局，视作可见）。
fn open_view(
    cx: &mut gpui::TestAppContext,
    cwd: PathBuf,
) -> (
    Entity<AgentSessionView>,
    &mut gpui::VisualTestContext,
    Arc<AgentSessionManager>,
    AgentSessionId,
) {
    init_app(cx);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let id = new_session(&mgr, cwd);
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    (view, vcx, mgr, id)
}

fn finished_turn(mgr: &Arc<AgentSessionManager>, id: &AgentSessionId, user: &str, answer: &str) {
    mgr.apply_driver_events_batch(
        id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: format!("t-{user}"),
                user_submission: Some(ComposerSubmission {
                    text: user.into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 1000,
            },
            DriverEvent::TextDelta {
                item_id: format!("a-{user}"),
                delta: answer.into(),
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 2000,
            },
        ],
    );
}

/// 连画几帧并让后台任务（读图、解码）跑完。
fn frames(vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>, n: usize) {
    for _ in 0..n {
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.refresh_rows_now(cx));
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
}

/// 一张 `w×h` 的纯色 PNG（每次新建目录，避免资源缓存串到别的用例）。
fn temp_png(tag: &str, name: &str, w: u32, h: u32) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-b5-e2e-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    image::RgbaImage::from_pixel(w, h, image::Rgba([40, 120, 200, 255]))
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    path
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// 最后一条助手回复所在行的 key。
fn last_assistant_key(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> String {
    view.read_with(&*vcx, |v, _| {
        v.cached_rows
            .iter()
            .rev()
            .find(|r| matches!(r, TimelineRow::AssistantMessage { .. }))
            .map(|r| r.row_key().to_string())
            .expect("有助手回复行")
    })
}

fn lightbox_index(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> Option<usize> {
    view.read_with(&*vcx, |v, cx| {
        v.media_lightbox
            .as_ref()
            .and_then(|lb| lb.read(cx).gallery_index())
    })
}

/// P0：点回复里的本地图片 → 查看器打开（以前在点击回调里 `use_asset`，debug 断言直接中止进程）；
/// 同一行两张图不随行高拉伸；查看器里 → 翻到第二张。
#[gpui::test]
fn 点回复里的图片打开查看器不崩且能翻页(cx: &mut gpui::TestAppContext) {
    let wide = temp_png("reply", "wide.png", 240, 60);
    let tall = temp_png("reply", "tall.png", 60, 180);
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    let md = format!(
        "看这两张：\n\n![宽图]({}) ![高图]({})\n\n就这些。",
        wide.display().to_string().replace('\\', "/"),
        tall.display().to_string().replace('\\', "/")
    );
    finished_turn(&mgr, &id, "截图", &md);
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 4);

    let key = last_assistant_key(vcx, &view);
    let wide_sel = leak(format!("{key}-seg1-img-0"));
    let tall_sel = leak(format!("{key}-seg1-img-1"));
    let wide_box = vcx.debug_bounds(wide_sel).expect("宽图画出来了");
    let tall_box = vcx.debug_bounds(tall_sel).expect("高图画出来了");
    // 同一行：宽图高度只由宽 × 比例定（240×60 → 60px 高），不被拉到高图的 180px
    assert!(
        (f32::from(wide_box.size.height) - 60.0).abs() <= 2.5,
        "宽图不随行高拉伸：{:?}",
        wide_box.size
    );
    assert!(
        f32::from(tall_box.size.height) > 150.0,
        "高图照原比例：{:?}",
        tall_box.size
    );

    vcx.simulate_click(wide_box.center(), gpui::Modifiers::none());
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(0), "查看器打开在第一张");

    vcx.simulate_keystrokes("right");
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(1), "→ 翻到第二张");
    vcx.simulate_keystrokes("left");
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(0), "← 翻回第一张");
}

/// P0：点输入框里的图片附件缩略图同样不崩，查看器以附件组为画廊。
#[gpui::test]
fn 点输入框附件缩略图打开查看器不崩(cx: &mut gpui::TestAppContext) {
    let a = temp_png("att", "a.png", 80, 60);
    let b = temp_png("att", "b.png", 64, 64);
    let (view, vcx, _mgr, _id) = open_view(cx, std::env::temp_dir());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            for p in [&a, &b] {
                v.attachments.push(MessageAttachment::LocalImage {
                    path: p.to_string_lossy().into_owned(),
                    name: p.file_name().unwrap().to_string_lossy().into_owned(),
                });
            }
            cx.notify();
        });
    });
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 4);
    let thumb = vcx
        .debug_bounds("agent-img-att-1")
        .expect("第二张缩略图画出来了");
    vcx.simulate_click(thumb.center(), gpui::Modifiers::none());
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(1), "从点的那张开始");
    vcx.simulate_keystrokes("left");
    frames(vcx, &view, 3);
    assert_eq!(lightbox_index(vcx, &view), Some(0), "← 翻到第一张");
}

/// 重启后（新视图、只测了视口 + 上方 overdraw）在底部按 PageUp：最终走够视口的 7/8，
/// 不能越过没测的行按 0 高落点（B5 E2E：只上翻约 437px）。
#[gpui::test]
fn 重启后底部pageup走够一屏的八分之七(cx: &mut gpui::TestAppContext) {
    init_app(cx);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let id = new_session(&mgr, std::env::temp_dir());
    for i in 0..40 {
        finished_turn(
            &mgr,
            &id,
            &format!("问题 {i}"),
            &format!("第 {i} 条回答。\n\n{}", "一段话。".repeat(30)),
        );
    }
    // 会话已有历史时才建视图 = 重启后打开
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    vcx.simulate_resize(gpui::size(px(900.0), px(900.0)));
    for _ in 0..3 {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
    let (list, viewport) = view.read_with(&*vcx, |v, cx| {
        let sc = v.scroller_state.read(cx);
        (sc.list_state().clone(), sc.viewport_height())
    });
    assert!(viewport > 300.0, "时间线有高度：{viewport}");
    assert!(list.is_following_tail(), "打开时贴底跟随");
    let top_ix = list.logical_scroll_top().item_ix;
    let before = list.bounds_for_item(top_ix).expect("顶行量过").top();

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.timeline_focus.focus(window, cx));
    });
    vcx.simulate_keystrokes("pageup");
    for _ in 0..8 {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }
    assert!(
        !view.read_with(&*vcx, |v, cx| v
            .scroller_state
            .read(cx)
            .has_pending_scroll()),
        "分帧滚动走完了"
    );
    let after = list.bounds_for_item(top_ix).expect("原顶行仍可定位").top();
    let moved = f32::from(after - before);
    let Some(ReaderScroll::By(expected)) = reader_scroll_for_key("pageup", false, false, viewport)
    else {
        panic!("pageup 有步长");
    };
    assert!(
        (moved + expected).abs() <= 2.0,
        "PageUp 走了 {moved}px，应为 {}px（视口 {viewport}）",
        -expected
    );
}

/// 只把「活动页签」那个会话视图画出来的根视图（模拟工作区：隐藏的页签不画）。
struct ActiveTabRoot {
    store: Entity<AppStore>,
    sids: Vec<AgentSessionId>,
    _sub: gpui::Subscription,
}

impl Render for ActiveTabRoot {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let shown = self
            .sids
            .iter()
            .find(|sid| store.is_agent_pane_visible(sid))
            .and_then(|sid| store.agent_view(sid).cloned());
        div().size_full().children(shown)
    }
}

/// NEW 分隔线：两个会话同在一组页签里，切到别的页签离开 → 离开期间来了新回复 → 点回来，
/// NEW 画在离开后新到的第一行前。窗口始终不激活（隐藏桌面就是这样），页签这条路要独立成立。
#[gpui::test]
fn 切页签离开再回来出new分隔线(cx: &mut gpui::TestAppContext) {
    init_app(cx);
    let root_dir = std::env::temp_dir();
    let config = mt_config::AppConfig {
        projects: vec![mt_config::ProjectConfig::new(
            "p1",
            "b5-new-proj",
            root_dir.to_string_lossy().into_owned(),
        )],
        last_active_project_id: Some("p1".into()),
        ..Default::default()
    };
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let a = new_session(&mgr, root_dir.clone());
    let b = new_session(&mgr, root_dir.clone());
    finished_turn(&mgr, &a, "第一问", "第一答。");

    let sids = vec![a.clone(), b.clone()];
    let (_root, vcx) = cx.add_window_view(|window, cx| {
        for sid in &sids {
            store.update(cx, |s, cx| {
                s.open_agent_pane("p1", sid.clone(), None, window, cx);
            });
        }
        let sub = cx.observe(&store, |_, _, cx| cx.notify());
        ActiveTabRoot {
            store: store.clone(),
            sids: sids.clone(),
            _sub: sub,
        }
    });
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    // 隐藏桌面：窗口从来不是激活的
    vcx.deactivate_window();
    let view_a = store.read_with(&*vcx, |s, _| s.agent_view(&a).unwrap().clone());
    let pane = |sid: &AgentSessionId| sid.tracker_id();
    let draw = |vcx: &mut gpui::VisualTestContext| {
        for _ in 0..3 {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        }
    };
    // 先在 A 上读到最新
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| s.activate_pane("p1", &pane(&a), window, cx));
    });
    draw(vcx);
    assert!(store.read_with(&*vcx, |s, _| s.is_agent_pane_visible(&a)));

    // 切到 B 离开
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| s.activate_pane("p1", &pane(&b), window, cx));
    });
    draw(vcx);
    assert!(
        !store.read_with(&*vcx, |s, _| s.is_agent_pane_visible(&a)),
        "A 已隐藏"
    );

    // 离开期间 A 来了新回复（与真机一样经 store 广播）
    finished_turn(&mgr, &a, "第二问", "离开期间到的回答。");
    vcx.update(|_, cx| {
        store.update(cx, |_, cx| {
            cx.emit(StoreEvent::AgentSessionsChanged);
            cx.emit(StoreEvent::AgentSessionContentChanged);
        });
    });
    draw(vcx);

    // 点回 A
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| s.activate_pane("p1", &pane(&a), window, cx));
    });
    draw(vcx);
    let rows = view_a.read_with(&*vcx, |v, _| v.cached_rows.clone());
    let divider = rows
        .iter()
        .position(|r| matches!(r, TimelineRow::NewDivider { .. }))
        .expect("回来后出 NEW 分隔线");
    let next_user = rows[divider + 1..].iter().find_map(|r| match r {
        TimelineRow::UserBubble { text, .. } => Some(text.clone()),
        _ => None,
    });
    assert_eq!(
        next_user.as_deref(),
        Some("第二问"),
        "NEW 画在离开后新到的第一行前"
    );
}

/// 同上，但用真实的工作区（`WorkbenchArea` → `TerminalArea` 叶子，带切页签过渡，旧页签在过渡里还会被画）、
/// 离开时 A 的回合正在跑（思考 + 工具，工作过程行展开着）：离开期间回合结束、工作过程折叠起来，离开时
/// 读到的那几行都不在了 —— 以前按「离开时最后一行」定锚，锚行一折叠就整个不画（B5 E2E：NEW 完全不出现）。
#[gpui::test]
fn 真实工作区里回复写到一半切走再回来出new分隔线(
    cx: &mut gpui::TestAppContext,
) {
    init_app(cx);
    let root_dir = std::env::temp_dir();
    let config = mt_config::AppConfig {
        projects: vec![mt_config::ProjectConfig::new(
            "p1",
            "b5-new-proj2",
            root_dir.to_string_lossy().into_owned(),
        )],
        last_active_project_id: Some("p1".into()),
        ..Default::default()
    };
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let terminal_area = cx.new(|cx| crate::terminal_area::TerminalArea::new(store.clone(), cx));
    let workbench = cx.new(|cx| {
        crate::workbench_area::WorkbenchArea::new(store.clone(), terminal_area.clone(), cx)
    });
    cx.update(|cx| crate::workbench_area::install(workbench.clone(), cx));
    struct Shell(Entity<crate::workbench_area::WorkbenchArea>);
    impl Render for Shell {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }
    let (_shell, vcx) = cx.add_window_view(|_, _| Shell(workbench.clone()));
    vcx.simulate_resize(gpui::size(px(1000.0), px(800.0)));
    vcx.deactivate_window();
    let mgr = store.read_with(&*vcx, |s, _| s.agent_manager());
    let a = new_session(&mgr, root_dir.clone());
    let b = new_session(&mgr, root_dir.clone());
    finished_turn(&mgr, &a, "第一问", "第一答。");
    for sid in [&a, &b] {
        vcx.update(|window, cx| {
            store.update(cx, |s, cx| {
                s.open_agent_pane("p1", sid.clone(), None, window, cx);
            });
        });
        vcx.run_until_parked();
    }
    let broadcast = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|_, cx| {
            store.update(cx, |_, cx| {
                cx.emit(StoreEvent::AgentSessionsChanged);
                cx.emit(StoreEvent::AgentSessionContentChanged);
            });
        });
    };
    let draw = |vcx: &mut gpui::VisualTestContext, n: usize| {
        for _ in 0..n {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        }
    };
    let view_a = store.read_with(&*vcx, |s, _| s.agent_view(&a).unwrap().clone());
    // 在 A 上：发了第二问，回复写了个开头
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &a.tracker_id(), window, cx)
        });
    });
    draw(vcx, 3);
    mgr.apply_driver_events_batch(
        &a,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t-2".into(),
                user_submission: Some(ComposerSubmission {
                    text: "第二问".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 3000,
            },
            DriverEvent::ThinkingDelta {
                item_id: "th-2".into(),
                delta: "想一想。".into(),
            },
            DriverEvent::ThinkingFinished {
                item_id: "th-2".into(),
                duration_ms: Some(800),
            },
            // 工具之间的过程话：回合结束后折进工作过程，不再单独成行
            DriverEvent::TextDelta {
                item_id: "a-2a".into(),
                delta: "我先看看目录。".into(),
            },
            DriverEvent::ToolStarted {
                item_id: "tool-2".into(),
                name: "Bash".into(),
                summary: "ls".into(),
                input_json: r#"{"command":"ls"}"#.into(),
                file_diff: None,
                started_at_ms: Some(3100),
                parent_tool_use_id: None,
            },
        ],
    );
    broadcast(vcx);
    draw(vcx, 3);

    // 切到 B；过渡期间 A 还在被画，同时继续收字
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &b.tracker_id(), window, cx)
        });
    });
    mgr.apply_driver_events_batch(
        &a,
        vec![DriverEvent::ToolOutputDelta {
            item_id: "tool-2".into(),
            delta: "a.txt\n".into(),
        }],
    );
    broadcast(vcx);
    draw(vcx, 2);
    vcx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    draw(vcx, 2);
    // 离开期间：回复写完
    mgr.apply_driver_events_batch(
        &a,
        vec![
            DriverEvent::ToolCompleted {
                item_id: "tool-2".into(),
                output_text: Some("a.txt\n".into()),
                file_diff: None,
                status: ToolStatus::Completed,
                exit_code: Some(0),
                duration_ms: Some(50),
            },
            DriverEvent::TextDelta {
                item_id: "a-2b".into(),
                delta: "离开期间写完的后半段。".into(),
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 5000,
            },
        ],
    );
    broadcast(vcx);
    draw(vcx, 2);
    vcx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    draw(vcx, 2);

    // 点回 A
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &a.tracker_id(), window, cx)
        });
    });
    draw(vcx, 3);
    vcx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    draw(vcx, 2);
    let rows = view_a.read_with(&*vcx, |v, _| v.cached_rows.clone());
    let divider = rows
        .iter()
        .position(|r| matches!(r, TimelineRow::NewDivider { .. }))
        .unwrap_or_else(|| {
            panic!(
                "回来后出 NEW 分隔线：{:?}",
                rows.iter()
                    .map(|r| r.row_key().to_string())
                    .collect::<Vec<_>>()
            )
        });
    assert!(
        rows[divider + 1..]
            .iter()
            .any(|r| matches!(r, TimelineRow::AssistantMessage { raw_markdown, .. } if raw_markdown.contains("后半段"))),
        "NEW 画在离开后才到的最终回复之前"
    );
}

/// 窗口失去激活时页签还显示着：记下离开；之后窗口没报激活（隐藏桌面恒为假），读者直接在会话里
/// 按了一下 —— 这一下就算回来了：离开期间到的内容上方出 NEW，但不滚（读者自己动过了）。
#[gpui::test]
fn 窗口失活后在会话里按下算回来出new分隔线(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    finished_turn(&mgr, &id, "第一问", "第一答。");
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 3);
    vcx.update(|window, _| window.activate_window());
    vcx.run_until_parked();
    vcx.deactivate_window();
    assert!(
        view.read_with(&*vcx, |v, _| v.left_at.is_some() && v.left_by_window),
        "窗口失活记下离开"
    );
    finished_turn(&mgr, &id, "第二问", "窗口失活期间到的回答。");
    frames(vcx, &view, 2);
    let has_divider = |vcx: &mut gpui::VisualTestContext| {
        view.read_with(&*vcx, |v, _| {
            v.cached_rows
                .iter()
                .any(|r| matches!(r, TimelineRow::NewDivider { .. }))
        })
    };
    assert!(!has_divider(vcx), "还没回来，不画");
    // 读者在会话里按了一下（窗口仍未激活）
    vcx.simulate_mouse_down(
        gpui::point(px(450.0), px(200.0)),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        gpui::point(px(450.0), px(200.0)),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    frames(vcx, &view, 2);
    assert!(has_divider(vcx), "按下算回来，出 NEW");
    assert!(
        view.read_with(&*vcx, |v, _| v.left_at.is_none() && !v.new_divider_arriving),
        "回来了、且读者动过不再滚"
    );
}

fn composer_notice_texts(
    vcx: &mut gpui::VisualTestContext,
    view: &Entity<AgentSessionView>,
) -> Vec<String> {
    view.read_with(&*vcx, |v, _| {
        v.composer_notices
            .ordered()
            .iter()
            .map(|n| n.text.clone())
            .collect()
    })
}

/// #11：还没有回复时 `/fork` 也列在菜单里，Enter 执行它（提示「还没有可以分叉的回复」），
/// 不会选中模糊命中的技能、也不会当消息发出去。
#[gpui::test]
fn 没有回复时输入fork回车执行分叉命令不选模糊命中的技能(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::SkillsUpdated(vec![
            mt_app_core::agent_session::SkillOption {
                name: "format-work".into(),
                description: "Format the work".into(),
                scope: "project".into(),
                ..Default::default()
            },
        ])],
    );
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 2);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    vcx.simulate_input("/fork");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let top = view.read_with(&*vcx, |v, _| {
        v.completion
            .as_ref()
            .and_then(|p| p.items.get(p.selected).map(|i| i.label.to_string()))
    });
    assert_eq!(top.as_deref(), Some("/fork"), "菜单里 /fork 排第一、选中");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let notices = composer_notice_texts(vcx, &view);
    assert!(
        notices
            .iter()
            .any(|t| t == crate::i18n::t("agentSession", "forkCommandNothing")),
        "提示还没有可以分叉的回复：{notices:?}"
    );
    let st = mgr.snapshot(&id).unwrap();
    assert!(
        st.turns.is_empty() && st.queued_prompts.is_empty(),
        "没当消息发出去"
    );
}

/// #12：模型目录里一档推理强度都没有时 `/effort high` 说清楚「当前模型没有可选的推理强度」，
/// 不再报「可选：」后面跟个空列表。
#[gpui::test]
fn 推理强度目录为空时effort命令提示没有可选档位(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    assert!(
        mgr.snapshot(&id).unwrap().available_efforts.is_empty(),
        "新会话还没有强度目录"
    );
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 2);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.focus_composer(window, cx)));
    vcx.simulate_input("/effort high");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let notices = composer_notice_texts(vcx, &view);
    assert_eq!(
        notices,
        vec![crate::i18n::t("agentSession", "hostEffortNoLevels").to_string()],
        "只提示没有可选档位"
    );
    let st = mgr.snapshot(&id).unwrap();
    assert!(
        st.turns.is_empty() && st.reasoning_effort.is_none(),
        "没发出去也没改强度"
    );
}

/// #7：约 200px 宽的面板里模型 / 强度弹层夹在面板内，左侧不伸出去被裁掉。
#[gpui::test]
fn 窄面板里模型弹层不伸出面板左侧(cx: &mut gpui::TestAppContext) {
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    let effort = |id: &str| mt_app_core::agent_session::EffortOption {
        id: id.into(),
        label: id.into(),
        description: None,
    };
    mgr.apply_driver_events_batch(
        &id,
        vec![DriverEvent::ConfigOptionsUpdated {
            model: Some("opus".into()),
            effort: Some("high".into()),
            models: Some(vec![mt_app_core::agent_session::ModelOption {
                id: "opus".into(),
                label: "Opus 5.5 with a fairly long label".into(),
                supported_efforts: vec![effort("low"), effort("high")],
                ..Default::default()
            }]),
            efforts: Some(vec![effort("low"), effort("high")]),
            permission_mode: None,
        }],
    );
    for w in [200.0_f32, 240.0, 900.0] {
        vcx.simulate_resize(gpui::size(px(w), px(600.0)));
        frames(vcx, &view, 2);
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                if !v.model_popover_open {
                    v.toggle_model_popover(window, cx);
                }
            })
        });
        frames(vcx, &view, 3);
        let pop = vcx
            .debug_bounds("agent-model-effort-popover")
            .expect("弹层画出来了");
        assert!(
            pop.left() >= px(-0.5) && pop.right() <= px(w + 0.5),
            "{w}px：弹层在面板内（{pop:?}）"
        );
        if w >= 900.0 {
            assert!(
                (f32::from(pop.size.width) - 384.0).abs() <= 0.5,
                "宽面板照常 384px：{pop:?}"
            );
        }
    }
}

/// #8：200×220 的窄矮面板里空态标题不压到顶栏右侧的按钮簇（`>_` / ⚙）下面。
#[gpui::test]
fn 窄矮面板空态标题不压到顶栏按钮(cx: &mut gpui::TestAppContext) {
    let (view, vcx, _mgr, _id) = open_view(cx, std::env::temp_dir());
    for (w, h) in [(200.0_f32, 220.0_f32), (200.0, 170.0), (240.0, 260.0)] {
        vcx.simulate_resize(gpui::size(px(w), px(h)));
        frames(vcx, &view, 4);
        frames(vcx, &view, 2);
        let actions = vcx
            .debug_bounds("agent-pane-header-actions")
            .expect("顶栏按钮簇");
        let Some(title) = vcx.debug_bounds("agent-empty-title") else {
            continue;
        };
        assert!(
            !title.intersects(&actions),
            "{w}×{h}：空态标题与按钮簇不重叠（{title:?} / {actions:?}）"
        );
        assert!(
            title.left() >= px(-0.5) && title.right() <= px(w + 0.5),
            "{w}×{h}：标题在面板内 {title:?}"
        );
    }
}

/// #14：输入框带图片附件时不算空（orca「attachments make the composer non-empty」），
/// ↑ 不翻历史、附件留着；去掉附件后 ↑ 照常取回上一条。
#[gpui::test]
fn 带附件时上键不翻历史_去掉附件后照常取回(cx: &mut gpui::TestAppContext) {
    let img = temp_png("recall", "a.png", 32, 32);
    let (view, vcx, mgr, id) = open_view(cx, std::env::temp_dir());
    finished_turn(&mgr, &id, "上一条消息", "好的。");
    vcx.simulate_resize(gpui::size(px(900.0), px(760.0)));
    frames(vcx, &view, 2);
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.attachments.push(MessageAttachment::LocalImage {
                path: img.to_string_lossy().into_owned(),
                name: "a.png".into(),
            });
            v.focus_composer(window, cx);
            cx.notify();
        })
    });
    frames(vcx, &view, 2);
    let text = |vcx: &mut gpui::VisualTestContext| {
        view.read_with(&*vcx, |v, cx| v.composer_input.read(cx).value().to_string())
    };
    vcx.simulate_keystrokes("up");
    vcx.run_until_parked();
    assert_eq!(text(vcx), "", "带附件 ↑ 不取回");
    assert_eq!(
        view.read_with(&*vcx, |v, _| v.attachments.len()),
        1,
        "附件还在"
    );

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.attachments.clear();
            cx.notify();
        })
    });
    frames(vcx, &view, 1);
    vcx.simulate_keystrokes("up");
    vcx.run_until_parked();
    assert_eq!(text(vcx), "上一条消息", "没附件时 ↑ 取回上一条");
}

#[gpui::test]
fn 两个gui会话切换时不得闪现顶部内容(cx: &mut gpui::TestAppContext) {
    init_app(cx);
    let root_dir = std::env::temp_dir();
    let config = mt_config::AppConfig {
        projects: vec![mt_config::ProjectConfig::new(
            "p1",
            "switch-flash-proj",
            root_dir.to_string_lossy().into_owned(),
        )],
        last_active_project_id: Some("p1".into()),
        terminal_animations: Some(true),
        ..Default::default()
    };
    let store = cx.new(|cx| AppStore::git_test_store(config, cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let terminal_area = cx.new(|cx| crate::terminal_area::TerminalArea::new(store.clone(), cx));
    let workbench = cx.new(|cx| {
        crate::workbench_area::WorkbenchArea::new(store.clone(), terminal_area.clone(), cx)
    });
    cx.update(|cx| crate::workbench_area::install(workbench.clone(), cx));
    struct Shell(Entity<crate::workbench_area::WorkbenchArea>);
    impl Render for Shell {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }
    let (_shell, vcx) = cx.add_window_view(|_, _| Shell(workbench.clone()));
    vcx.simulate_resize(gpui::size(px(1000.0), px(720.0)));
    let mgr = store.read_with(&*vcx, |s, _| s.agent_manager());

    // 造 3 轮长中文回复（每条 > 4KB UTF-8，模拟真实 AI 会话）
    let long_answer = |tag: &str, i: usize| {
        format!(
            "## {tag} 第 {i} 轮分析\n\n{}",
            "这是一段真实长度的中文回复正文，用来模拟代码分析、方案对比与修改说明，确保单条回复超过四千字节。\n\n"
                .repeat(40)
        )
    };
    assert!(long_answer("A", 1).len() > 4096);
    let a = new_session(&mgr, root_dir.clone());
    let b = new_session(&mgr, root_dir.clone());
    let c = new_session(&mgr, root_dir.clone());
    for i in 1..=3 {
        finished_turn(&mgr, &a, &format!("A-问题-{i}"), &long_answer("A", i));
        finished_turn(&mgr, &b, &format!("B-问题-{i}"), &long_answer("B", i));
        finished_turn(&mgr, &c, &format!("C-问题-{i}"), &long_answer("C", i));
    }

    let draw_only = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    };
    let draw_once = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    };
    let snap_scroll = |vcx: &mut gpui::VisualTestContext, view: &Entity<AgentSessionView>| {
        view.read_with(&*vcx, |v, cx| {
            let sc = v.scroller_state.read(cx);
            let list = sc.list_state();
            let top = list.logical_scroll_top();
            let b0 = list
                .bounds_for_item(0)
                .map(|r| (f32::from(r.top()), f32::from(r.size.height)));
            let last_ix = list.item_count().saturating_sub(1);
            let blast = list
                .bounds_for_item(last_ix)
                .map(|r| (f32::from(r.top()), f32::from(r.size.height)));
            (
                top.item_ix,
                f32::from(top.offset_in_item),
                f32::from(list.max_offset_for_scrollbar().y),
                list.is_following_tail(),
                b0,
                blast,
            )
        })
    };

    // 打开 A 与 B 两个同级页签；C 作为冷恢复 tab（视图未建）挂进布局
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.open_agent_pane("p1", a.clone(), None, window, cx);
        });
    });
    for _ in 0..4 {
        draw_once(vcx);
    }

    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.open_agent_pane("p1", b.clone(), Some(a.tracker_id()), window, cx);
        });
    });
    for _ in 0..4 {
        draw_once(vcx);
    }
    // 推进时钟让开 tab 过渡动画彻底结束
    vcx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    draw_once(vcx);
    draw_once(vcx);

    // 把 C 作为未物化视图的冷 tab 放进同组布局
    vcx.update(|_window, cx| {
        store.update(cx, |s, cx| {
            let mut layout = s
                .project_state("p1")
                .unwrap()
                .active_layout()
                .unwrap()
                .clone();
            let pane_c =
                mt_app_core::tree::PaneState::new_agent(c.clone(), Some("claude"), "C", None);
            if let mt_app_core::tree::SplitNode::Leaf { panes, .. } = &mut layout {
                panes.push(pane_c);
            }
            s.set_test_layout("p1", layout, cx);
        });
    });
    draw_once(vcx);

    let view_a = store.read_with(&*vcx, |s, _| s.agent_view(&a).unwrap().clone());
    let view_b = store.read_with(&*vcx, |s, _| s.agent_view(&b).unwrap().clone());

    let before_a = snap_scroll(vcx, &view_a);
    let before_b = snap_scroll(vcx, &view_b);
    assert!(
        before_a.0 > 0 && before_a.4.is_none(),
        "A 切走前应停在底部：{before_a:?}"
    );
    assert!(
        before_b.0 > 0 && before_b.4.is_none(),
        "B 当前应停在底部：{before_b:?}"
    );
    assert!(
        view_a.read_with(&*vcx, |v, _| v.markdown_cache.len()) > 0,
        "A 应已将渲染过的 Markdown 正文保活进视图级缓存"
    );

    // 场景 1：热切换 B -> A（开动效 + >4KB），首帧目标 A 与退场旧 B 均不得坍缩或闪顶
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &a.tracker_id(), window, cx);
        });
    });
    draw_only(vcx);
    let sa_f1 = snap_scroll(vcx, &view_a);
    let sb_f1 = snap_scroll(vcx, &view_b);
    assert!(
        sa_f1.0 > 0 && sa_f1.4.is_none() && sa_f1.5.is_some_and(|(_, h)| h > 500.0),
        "B->A 动效首帧目标 A 不得坍缩或闪顶：{sa_f1:?}"
    );
    assert!(
        sb_f1.0 > 0 && sb_f1.4.is_none() && sb_f1.5.is_some_and(|(_, h)| h > 500.0),
        "B->A 动效首帧退场旧 B 不得坍缩或闪顶：{sb_f1:?}"
    );
    // 等真实过渡时间走完（TERMINAL_SWAP 220ms），确认切回稳态那一帧同样零坍缩、零闪顶
    std::thread::sleep(std::time::Duration::from_millis(260));
    draw_only(vcx);
    let swap_after = terminal_area.read_with(&*vcx, |t, _| t.tab_swap_old_pane_ids().len());
    assert_eq!(swap_after, 0, "超过过渡时长后 tab_swap 应自动收掉回到稳态");
    let sa_steady = snap_scroll(vcx, &view_a);
    assert!(
        sa_steady.0 > 0 && sa_steady.4.is_none() && sa_steady.5.is_some_and(|(_, h)| h > 500.0),
        "B->A 过渡结束切回稳态那帧 A 不得闪顶：{sa_steady:?}"
    );
    vcx.run_until_parked();

    // 场景 2：关动效后热切换 A -> B（纯 unmount/remount，无 tab_swap 包装），首帧不闪顶
    vcx.update(|_window, cx| {
        store.update(cx, |s, cx| {
            s.patch_config(|c| c.terminal_animations = Some(false), cx);
        });
    });
    draw_once(vcx);
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &b.tracker_id(), window, cx);
        });
    });
    draw_only(vcx);
    let sb_noanim_f1 = snap_scroll(vcx, &view_b);
    assert!(
        sb_noanim_f1.0 > 0
            && sb_noanim_f1.4.is_none()
            && sb_noanim_f1.5.is_some_and(|(_, h)| h > 500.0),
        "无动效 A->B 首帧 B 不得闪顶：{sb_noanim_f1:?}"
    );
    vcx.run_until_parked();

    // 场景 3：切到从未画过的冷恢复会话 C（>4KB），后台解析完成前的首帧也不得闪顶，落地后稳在底部
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &c.tracker_id(), window, cx);
        });
    });
    draw_only(vcx);
    let view_c = store.read_with(&*vcx, |s, _| s.agent_view(&c).unwrap().clone());
    let sc_cold_f1 = snap_scroll(vcx, &view_c);
    assert!(
        sc_cold_f1.0 > 0 && sc_cold_f1.4.is_none() && sc_cold_f1.3,
        "冷恢复 B->C 首帧（解析完成前）C 不得闪现顶部：{sc_cold_f1:?}"
    );
    vcx.run_until_parked();
    draw_once(vcx);
    let sc_cold_settled = snap_scroll(vcx, &view_c);
    assert!(
        sc_cold_settled.0 > 0
            && sc_cold_settled.4.is_none()
            && sc_cold_settled.3
            && sc_cold_settled.5.is_some_and(|(_, h)| h > 500.0),
        "冷恢复 C 解析完成后应稳停在底部真实高度：{sc_cold_settled:?}"
    );

    // 场景 4：用户在 A 中向上滚离底部（非 follow_tail），切走再切回后首帧与稳态均保持原位
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &a.tracker_id(), window, cx);
        });
    });
    draw_once(vcx);
    vcx.update(|_window, cx| {
        view_a.update(cx, |v, cx| {
            v.scroller_state.update(cx, |sc, cx| {
                sc.scroll_to_offset(
                    gpui::ListOffset {
                        item_ix: 5,
                        offset_in_item: px(200.0),
                    },
                    cx,
                );
            });
        });
    });
    draw_once(vcx);
    let sa_mid_before = snap_scroll(vcx, &view_a);
    assert_eq!(sa_mid_before.0, 5);
    assert!(!sa_mid_before.3, "上滚后应脱离贴底跟随");

    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &b.tracker_id(), window, cx);
        });
    });
    draw_once(vcx);
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.activate_pane("p1", &a.tracker_id(), window, cx);
        });
    });
    draw_only(vcx);
    let sa_mid_f1 = snap_scroll(vcx, &view_a);
    assert_eq!(sa_mid_f1.0, 5, "非贴底切回首帧不应闪到顶部：{sa_mid_f1:?}");
    assert!(
        !sa_mid_f1.3,
        "非贴底切回首帧不应被误重接跟随：{sa_mid_f1:?}"
    );
    vcx.run_until_parked();
    draw_once(vcx);
    let sa_mid_settled = snap_scroll(vcx, &view_a);
    assert_eq!(
        sa_mid_settled.0, 5,
        "非贴底切回稳态应保留原阅读行：{sa_mid_settled:?}"
    );
    assert!(
        !sa_mid_settled.3,
        "非贴底切回稳态应继续保持非跟随：{sa_mid_settled:?}"
    );

    // 场景 5：后台隐藏期间 B 收到一条新的 >4KB 回复，再切回 B 时首帧不得闪顶
    finished_turn(&mgr, &b, "B-后台新问题", &long_answer("B-后台", 4));
    vcx.update(|window, cx| {
        store.update(cx, |s, cx| {
            s.patch_config(|c| c.chat_mark_new_messages = Some(false), cx);
            s.activate_pane("p1", &b.tracker_id(), window, cx);
        });
    });
    draw_only(vcx);
    let sb_bg_f1 = snap_scroll(vcx, &view_b);
    assert!(
        sb_bg_f1.0 > 0 && sb_bg_f1.4.is_none(),
        "后台新增 >4KB 回复后切回 B，首帧不得闪顶：{sb_bg_f1:?}"
    );
    vcx.run_until_parked();
    draw_once(vcx);
    let sb_bg_settled = snap_scroll(vcx, &view_b);
    assert!(
        sb_bg_settled.0 > 0
            && sb_bg_settled.4.is_none()
            && sb_bg_settled.5.is_some_and(|(_, h)| h > 500.0),
        "后台新增回复解析落地后 B 应稳在底部：{sb_bg_settled:?}"
    );
}

#[gpui::test]
fn 时间线向上滚轮不跳块不撞墙且尾部更新不跳底(cx: &mut gpui::TestAppContext) {
    init_app(cx);
    let store = cx.new(|cx| AppStore::git_test_store(mt_config::AppConfig::default(), cx));
    cx.update(|cx| AppStore::set_global(store.clone(), cx));
    let mgr = store.read_with(cx, |s, _| s.agent_manager());
    let id = new_session(&mgr, std::env::temp_dir());

    let rich_answer = |i: usize| {
        format!(
            "## 第 {i} 轮验证结果\n\n{}\n\n```powershell\ncd D:\\Git\\mini-term\\.worktrees\\gui-pane-preview\n$env:MT_APP_DATA_DIR=\"$env:LOCALAPPDATA\\mini-term-gpui-dev\"\ncargo run -p mt-app\n```\n\n如果你看实机效果后想微调字号、留白、元素配色，告诉我即可。\n",
            "这是一段真实长度的中文回复正文，用来模拟代码分析、方案对比与修改说明，确保单条回复超过四千字节。\n\n"
                .repeat(40)
        )
    };
    for i in 1..=8 {
        finished_turn(
            &mgr,
            &id,
            &format!("第 {i} 轮问题：还有个新问题，在当前会话中处理"),
            &rich_answer(i),
        );
    }

    let draw = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    };

    // 1. 逐格向上滚轮：每格精准移动 60px（3 行 × 20px），不跳块、不丢距离、不误重接跟随
    let (view, vcx) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    vcx.simulate_resize(gpui::size(px(1000.0), px(720.0)));
    for _ in 0..4 {
        draw(vcx);
    }
    let vp_center = view.read_with(&*vcx, |v, cx| {
        v.scroller_state
            .read(cx)
            .list_state()
            .viewport_bounds()
            .center()
    });
    for step in 1..=22 {
        let (before_ix, before_top) = view.read_with(&*vcx, |v, cx| {
            let l = v.scroller_state.read(cx).list_state();
            let ix = l.logical_scroll_top().item_ix;
            (ix, l.bounds_for_item(ix).map(|r| f32::from(r.top())))
        });
        vcx.simulate_event(gpui::ScrollEvent {
            position: vp_center,
            delta: gpui::ScrollDelta::Lines(gpui::point(0.0, 3.0)),
            ..Default::default()
        });
        draw(vcx);
        let (follow, after_top) = view.read_with(&*vcx, |v, cx| {
            let l = v.scroller_state.read(cx).list_state();
            (
                l.is_following_tail(),
                l.bounds_for_item(before_ix).map(|r| f32::from(r.top())),
            )
        });
        assert!(!follow, "向上滚轮第 {step} 步不得重接跟随");
        if let (Some(a), Some(b)) = (before_top, after_top) {
            assert!(
                ((b - a) - 60.0).abs() <= 1.5,
                "向上滚轮第 {step} 步实际位移 {:.1}px，应为 60px（不得跳块或卡顿）",
                b - a
            );
        }
    }

    // 2. 单帧超大滚轮（500px / 600px）：无论顶部是否测过、中部是否未测，都绝不跳过中间大块或撞空气墙
    for top_premeasured in [false, true] {
        let (v, vc) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        vc.simulate_resize(gpui::size(px(1000.0), px(720.0)));
        for _ in 0..4 {
            draw(vc);
        }
        if top_premeasured {
            vc.update(|_, cx| {
                v.update(cx, |v, cx| {
                    v.scroller_state.update(cx, |sc, cx| sc.scroll_to_top(cx));
                });
            });
            for _ in 0..2 {
                draw(vc);
            }
            vc.update(|_, cx| {
                v.update(cx, |v, cx| {
                    v.scroller_state.update(cx, |sc, cx| sc.scroll_to_end(cx));
                });
            });
            for _ in 0..3 {
                draw(vc);
            }
        }
        vc.update(|_, cx| {
            v.update(cx, |v, cx| {
                v.scroller_state.update(cx, |sc, cx| {
                    sc.scroll_to_offset(
                        gpui::ListOffset {
                            item_ix: 23,
                            offset_in_item: px(450.0),
                        },
                        cx,
                    );
                });
            });
        });
        draw(vc);
        let vp = v.read_with(&*vc, |v, cx| {
            v.scroller_state
                .read(cx)
                .list_state()
                .viewport_bounds()
                .center()
        });
        vc.simulate_event(gpui::ScrollEvent {
            position: vp,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(600.0))),
            ..Default::default()
        });
        for _ in 0..3 {
            draw(vc);
        }
        let after = v.read_with(&*vc, |v, cx| v.scroller_state.read(cx).logical_scroll_top());
        assert!(
            (19..=22).contains(&after.item_ix),
            "top_premeasured={top_premeasured}: 从 (23, 450px) 向上滚 600px 应落在相邻的 item 20 附近，绝不跳到顶部或卡死在 23：{after:?}"
        );
    }

    // 3. 拖动滚动条：首帧即估算全量总高、拖到 0% 直达 item 0、拖到 50% 落入中部历史、拖到 100% 恢复跟随
    {
        use gpui_base::ScrollbarHandle as _;

        let (v, vc) = cx.add_window_view(|window, cx| {
            AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
        });
        vc.simulate_resize(gpui::size(px(1000.0), px(720.0)));
        for _ in 0..4 {
            draw(vc);
        }
        let handle = v.read_with(&*vc, |v, cx| v.scroller_state.read(cx).scrollbar_handle());
        let content_h = f32::from(handle.content_size().height);
        assert!(
            content_h > 3000.0,
            "首帧滚动条总高应包含未测历史行估算，不应只按可见行虚短：{content_h}"
        );

        // 拖到 0% -> item 0
        vc.update(|_, cx| {
            handle.start_drag();
            handle.set_offset(gpui::point(px(0.0), px(0.0)));
            handle.end_drag();
            v.update(cx, |_, cx| cx.notify());
        });
        draw(vc);
        let (top, follow) = v.read_with(&*vc, |v, cx| {
            let sc = v.scroller_state.read(cx);
            (sc.logical_scroll_top(), sc.is_following_tail())
        });
        assert_eq!(top.item_ix, 0, "拖滚动条到 0% 应真正到达第一项：{top:?}");
        assert!(!follow, "拖到顶部应脱离贴底跟随");

        // 拖到 50% -> 落入中部历史行
        let cur_max =
            f32::from(handle.content_size().height - handle.viewport_bounds().size.height);
        vc.update(|_, cx| {
            handle.start_drag();
            handle.set_offset(gpui::point(px(0.0), px(-(cur_max * 0.5))));
            handle.end_drag();
            v.update(cx, |_, cx| cx.notify());
        });
        draw(vc);
        let mid = v.read_with(&*vc, |v, cx| v.scroller_state.read(cx).logical_scroll_top());
        assert!(
            (4..=20).contains(&mid.item_ix),
            "拖滚动条到 50% 应落入中部历史行：{mid:?}"
        );

        // 拖到 100% -> 恢复贴底跟随
        let cur_max =
            f32::from(handle.content_size().height - handle.viewport_bounds().size.height);
        vc.update(|_, cx| {
            handle.start_drag();
            handle.set_offset(gpui::point(px(0.0), px(-cur_max)));
            handle.end_drag();
            v.update(cx, |_, cx| cx.notify());
        });
        draw(vc);
        assert!(
            v.read_with(&*vc, |v, cx| v.scroller_state.read(cx).is_following_tail()),
            "拖滚动条到 100% 应恢复贴底跟随"
        );
    }

    // 4. 滚离底部阅读期间，尾部来新流式回合、回合完成（ActivityLine 消失 + 上轮按钮显隐变化），
    //    既不得跳回页面底部，也不得把当前正在看的长回复 offset_in_item 清零弹飞到顶部
    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TurnStarted {
                turn_id: "t-stream".into(),
                user_submission: Some(ComposerSubmission {
                    text: "新问题".into(),
                    ..ComposerSubmission::default()
                }),
                now_ms: 3000,
            },
            DriverEvent::TextDelta {
                item_id: "a-stream".into(),
                delta: "流式回复开始...".into(),
            },
        ],
    );
    let (v3, vc3) = cx.add_window_view(|window, cx| {
        AgentSessionView::new(id.clone(), store.clone(), mgr.clone(), window, cx)
    });
    vc3.simulate_resize(gpui::size(px(1000.0), px(720.0)));
    for _ in 0..4 {
        draw(vc3);
    }
    let vp3 = v3.read_with(&*vc3, |v, cx| {
        v.scroller_state
            .read(cx)
            .list_state()
            .viewport_bounds()
            .center()
    });
    for _ in 0..5 {
        vc3.simulate_event(gpui::ScrollEvent {
            position: vp3,
            delta: gpui::ScrollDelta::Lines(gpui::point(0.0, 3.0)),
            ..Default::default()
        });
        draw(vc3);
    }
    let before_finish = v3.read_with(&*vc3, |v, cx| {
        let sc = v.scroller_state.read(cx);
        (sc.logical_scroll_top(), sc.is_following_tail())
    });
    assert!(!before_finish.1);
    assert_eq!(before_finish.0.item_ix, 23);
    assert!(f32::from(before_finish.0.offset_in_item) > 500.0);

    mgr.apply_driver_events_batch(
        &id,
        vec![
            DriverEvent::TextDelta {
                item_id: "a-stream".into(),
                delta: format!("\n\n{}", "补充内容。".repeat(200)),
            },
            DriverEvent::TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                cost_usd: None,
                now_ms: 4000,
            },
        ],
    );
    vc3.update(|_, cx| {
        v3.update(cx, |v, cx| v.sync_rows_from_manager(cx));
    });
    draw(vc3);
    draw(vc3);
    let after_finish = v3.read_with(&*vc3, |v, cx| {
        let sc = v.scroller_state.read(cx);
        (sc.logical_scroll_top(), sc.is_following_tail())
    });
    assert!(
        !after_finish.1,
        "尾部回合完成不得把非贴底读者拉回页面底部：{after_finish:?}"
    );
    assert_eq!(
        after_finish.0.item_ix, before_finish.0.item_ix,
        "尾部回合完成不得改变当前阅读行：{before_finish:?} -> {after_finish:?}"
    );
    assert!(
        (f32::from(after_finish.0.offset_in_item) - f32::from(before_finish.0.offset_in_item))
            .abs()
            <= 2.0,
        "尾部回合完成不得清零当前长回复的 offset_in_item：{before_finish:?} -> {after_finish:?}"
    );

    // 5. 向下滚轮真正滚回最后一行底边时，正常恢复 FollowMode::Tail 且收起「回到最新」按钮
    for _ in 0..30 {
        vc3.simulate_event(gpui::ScrollEvent {
            position: vp3,
            delta: gpui::ScrollDelta::Lines(gpui::point(0.0, -3.0)),
            ..Default::default()
        });
        draw(vc3);
        if v3.read_with(&*vc3, |v, cx| v.scroller_state.read(cx).is_following_tail()) {
            break;
        }
    }
    let (rearmed, shows_jump) = v3.read_with(&*vc3, |v, cx| {
        let sc = v.scroller_state.read(cx);
        (sc.is_following_tail(), sc.shows_jump_button())
    });
    assert!(rearmed, "主动向下滚到底应正常重新接回贴底跟随");
    assert!(!shows_jump, "回到最底后「回到最新」按钮应收起");
}
