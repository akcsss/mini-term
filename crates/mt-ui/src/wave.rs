//! 可点击控件的「点击水波纹 + 鼠标移入选中波动」GPU 原生反馈层。
//!
//! # 设计理念
//!
//! - **零延迟响应（pointer-down）**：按下左键的同一帧即从精确点击点向外荡开清透双层水波纹
//!   （柔和内波面 + 领跑光环 + 滞后余波环），并伴随极克制的按压微沉触感；快速连点可同时
//!   叠加最多 [`MAX_RIPPLES`] 圈，互不硬切重启。
//! - **鼠标移入选中波动**：光标移入瞬间记录落点，在控件边界内荡开一道柔和的选中涟漪波
//!   （宽扁列表行/菜单项自动延展为水平舒展椭圆波，方形图标钮呈圆润扩散波），伴随贴合圆角
//!   的微光轮廓脉冲与平滑悬停底韵；移出时柔滑淡出，快速扫过列表不留硬切闪烁。
//! - **可打断**：移入中途移出或刚移出又折返，从当前显示亮度无缝反向接续，绝不跳变。
//! - **零重排、零闲置帧、不挡交互**：全部绘制走 GPUI 原生 `paint_quad` + 局部 `ContentMask`
//!   裁剪（不要求父元素加 `overflow_hidden`，子菜单/角标/悬浮标签完全不受影响）；hitbox 用
//!   `HitboxBehavior::Normal` 且监听不 `stop_propagation`；状态挂在 `window.with_element_state`
//!   随元素生命周期自动回收；只在动画进行中调用 `request_animation_frame`，静止悬停或播完后
//!   立刻回到 0 帧开销；服从 [`crate::motion::animations_enabled`] 总开关。
//! - **嵌套防双波纹**：父行与行内小按钮都挂了波纹时，点击事件在 Bubble 阶段由最内层认领并按
//!   坐标去重，点击小按钮时绝不连带把整行震出一圈波纹。

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, BorderStyle, Bounds, ContentMask, Corners, DispatchPhase, Edges, Element,
    ElementId, GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, IntoElement,
    LayoutId, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Point, Position, ScrollEvent, StatefulInteractiveElement, Style, Styled,
    Window, fill, point, px, quad, size,
};

use crate::motion::{
    Easing, WAVE_CLICK_DURATION, WAVE_HOVER_DURATION, WAVE_HOVER_IN_DURATION,
    WAVE_HOVER_OUT_DURATION, animations_enabled, ease,
};
use crate::terminal::rgb8;

/// 同一控件最多同时叠加的点击水波纹数量（快速连点互不截断）。
const MAX_RIPPLES: usize = 3;
/// 嵌套控件同一次点击去重的时间窗（同一事件同步 Bubble 派发在微秒内完成）。
const CLICK_CLAIM_WINDOW: Duration = Duration::from_millis(8);
/// 次余波环相对主波的滞后时长（毫秒）。
const ECHO_LAG_MS: f32 = 85.0;
/// 按下松手后的触感回弹时长（毫秒）。
const PRESS_RELEASE_MS: f32 = 160.0;
/// 全圆角哨兵值（绘制时自动钳到 `min(w, h) / 2`）。
const FULL_RADIUS_SENTINEL: f32 = 9999.0;

// ─── 主题配色快照 ────────────────────────────────────────────

/// 波纹与选中波动的主题底色快照（换主题 / 亮暗切换时由宿主同步一次）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavePalette {
    pub accent: Hsla,
    pub foreground: Hsla,
    pub is_light: bool,
}

impl Default for WavePalette {
    fn default() -> Self {
        Self {
            accent: rgb8(0xc8, 0x80, 0x5a),
            foreground: rgb8(0xf0, 0xec, 0xe6),
            is_light: false,
        }
    }
}

/// 最近一次被认领的点击记录：嵌套父子控件都挂波动时，无论 `WaveLayer`
/// 挂在 `.child(...)` 前还是后，始终由面积最小的最内层控件独享本次点击波纹。
struct ClickClaim {
    pos: Point<Pixels>,
    at: Instant,
    area: f32,
    owner: Weak<RefCell<WaveState>>,
}

thread_local! {
    static WAVE_PALETTE: Cell<WavePalette> = Cell::new(WavePalette::default());
    /// 最近一次被最内层 `WaveLayer` / `WaveBox` 认领的左键按下（嵌套防双波纹）。
    static LAST_CLICK_CLAIM: RefCell<Option<ClickClaim>> = const { RefCell::new(None) };
}

/// 同步当前主题的波动配色（与 `ui::set_palette` 同入口）。
pub fn set_palette(palette: WavePalette) {
    WAVE_PALETTE.with(|p| p.set(palette));
}

/// 读取当前波动配色。
pub fn palette() -> WavePalette {
    WAVE_PALETTE.with(Cell::get)
}

/// 尝试为 `owner` 认领一次点击事件；同一次点击（窗口期内同坐标）若命中嵌套父子控件：
/// - 若已认领者更小或同等面积，当前控件放弃；
/// - 若当前控件更小（更内层），自动撤销外层刚压入的波纹并由当前控件接管。
fn try_claim_click(
    pos: Point<Pixels>,
    bounds: Bounds<Pixels>,
    owner: &SharedWaveState,
    now: Instant,
) -> bool {
    let area = f32::from(bounds.size.width).max(0.0) * f32::from(bounds.size.height).max(0.0);
    LAST_CLICK_CLAIM.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(prev) = slot.as_ref()
            && now.saturating_duration_since(prev.at) < CLICK_CLAIM_WINDOW
            && (f32::from(pos.x - prev.pos.x)).abs() < 0.5
            && (f32::from(pos.y - prev.pos.y)).abs() < 0.5
        {
            if area + 1.0 >= prev.area {
                return false;
            }
            if let Some(prev_state) = prev.owner.upgrade()
                && !Rc::ptr_eq(&prev_state, owner)
            {
                prev_state.borrow_mut().revoke_click(prev.at);
            }
        }
        *slot = Some(ClickClaim {
            pos,
            at: now,
            area,
            owner: Rc::downgrade(owner),
        });
        true
    })
}

/// 按 RGB 空间混合两色（不绕色相环）。
fn mix_rgb(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let (ra, rb) = (gpui::Rgba::from(a), gpui::Rgba::from(b));
    gpui::Rgba {
        r: ra.r + (rb.r - ra.r) * t,
        g: ra.g + (rb.g - ra.g) * t,
        b: ra.b + (rb.b - ra.b) * t,
        a: 1.0,
    }
    .into()
}

fn with_alpha(color: Hsla, alpha: f32) -> Hsla {
    Hsla {
        a: alpha.clamp(0.0, 1.0),
        ..color
    }
}

/// 决定点击波纹与移入波动的基础色：调用方显式指定时用其色调，否则取强调色与前景色的温润融合。
fn resolve_tint(custom: Option<Hsla>, pal: WavePalette) -> (Hsla, Hsla) {
    match custom {
        Some(c) => (with_alpha(c, 1.0), with_alpha(c, 1.0)),
        None => {
            // 移入波动偏柔和中性并带一丝主题暖/冷强调，点击波纹强调感更清晰
            let hover_tint = mix_rgb(pal.foreground, pal.accent, 0.38);
            let click_tint = mix_rgb(pal.accent, pal.foreground, 0.25);
            (hover_tint, click_tint)
        }
    }
}

// ─── 纯数学采样（单测直打） ──────────────────────────────────

/// 点 `(ox, oy)`（相对元素左上角）到元素四顶点的最远欧氏距离。
pub fn max_corner_distance(origin: (f32, f32), width: f32, height: f32) -> f32 {
    let w = width.max(0.0);
    let h = height.max(0.0);
    let ox = origin.0.clamp(0.0, w);
    let oy = origin.1.clamp(0.0, h);
    let dx = ox.max(w - ox);
    let dy = oy.max(h - oy);
    (dx * dx + dy * dy).sqrt()
}

/// 单圈点击水波纹某一帧的视觉参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RippleFrame {
    /// 主水波半径（逻辑像素）。
    pub radius: f32,
    /// 内波面透明度（0..1）。
    pub fill_alpha: f32,
    /// 外波峰光环透明度（0..1）。
    pub ring_alpha: f32,
    /// 外波峰光环线宽（逻辑像素）。
    pub ring_width: f32,
    /// 滞后的次余波环 `(半径, 透明度)`。
    pub echo: Option<(f32, f32)>,
}

/// 计算点击水波纹在 `elapsed_ms` 处的采样参数；播完返回 `None`。
pub fn click_ripple_frame(elapsed_ms: f32, max_dist: f32, is_light: bool) -> Option<RippleFrame> {
    let total = WAVE_CLICK_DURATION.as_secs_f32() * 1000.0;
    if elapsed_ms < 0.0 || elapsed_ms >= total {
        return None;
    }
    let t = (elapsed_ms / total).clamp(0.0, 1.0);
    let target_r = (max_dist * 1.12).max(12.0);
    let start_r = (target_r * 0.10).clamp(2.0, 9.0);
    // 用柔和 EaseOut 代替暴冲 EaseOutUi，让水波从点击点匀速舒展荡开而非前 3 帧冲满边界
    let radius = start_r + (target_r - start_r) * ease(Easing::EaseOut, t);

    // 前 14% 柔和拉起形成波峰，后 86% 柔滑消散
    let env = if t < 0.14 {
        t / 0.14
    } else {
        (1.0 - (t - 0.14) / 0.86).powf(1.65)
    };
    let (fill_peak, ring_peak) = if is_light { (0.11, 0.24) } else { (0.14, 0.30) };
    let fill_alpha = fill_peak * env;
    let ring_alpha = ring_peak * env * (1.0 - 0.22 * t);
    let ring_width = 1.5 - 0.8 * t;

    // 滞后次余波环：形成柔和涟漪层叠感
    let echo_ms = elapsed_ms - ECHO_LAG_MS;
    let echo = if echo_ms > 0.0 && echo_ms < total - ECHO_LAG_MS {
        let et = (echo_ms / (total - ECHO_LAG_MS)).clamp(0.0, 1.0);
        let er = start_r * 0.7 + (target_r * 0.92 - start_r * 0.7) * ease(Easing::EaseOut, et);
        let e_env = if et < 0.16 {
            et / 0.16
        } else {
            (1.0 - (et - 0.16) / 0.84).powf(1.75)
        };
        let ea = (ring_peak * 0.52) * e_env;
        (ea > 0.004).then_some((er, ea))
    } else {
        None
    };

    Some(RippleFrame {
        radius,
        fill_alpha,
        ring_alpha,
        ring_width,
        echo,
    })
}

/// 鼠标移入选中波动某一帧的视觉参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoverWaveFrame {
    /// 波纹水平半轴（逻辑像素）。
    pub rx: f32,
    /// 波纹垂直半轴（逻辑像素）。
    pub ry: f32,
    /// 内扩散波面透明度。
    pub fill_alpha: f32,
    /// 前沿细波光环透明度。
    pub ring_alpha: f32,
    /// 控件边缘瞬时微光轮廓透明度（带轻微弹性呼吸感）。
    pub border_pulse_alpha: f32,
}

/// 计算鼠标移入选中波动在 `elapsed_ms` 处的采样参数；播完返回 `None`。
pub fn hover_wave_frame(
    elapsed_ms: f32,
    width: f32,
    height: f32,
    origin: (f32, f32),
    is_light: bool,
) -> Option<HoverWaveFrame> {
    let total = WAVE_HOVER_DURATION.as_secs_f32() * 1000.0;
    if elapsed_ms < 0.0 || elapsed_ms >= total {
        return None;
    }
    let t = (elapsed_ms / total).clamp(0.0, 1.0);
    let w = width.max(1.0);
    let h = height.max(1.0);
    let ox = origin.0.clamp(0.0, w);
    let oy = origin.1.clamp(0.0, h);
    // 用柔和 EaseOut 替代暴冲 EaseOutUi：前 4 帧不再一下撞满边缘，整圈水波从光标落点舒展荡开
    let expand = ease(Easing::EaseOut, t);

    // 宽扁条（菜单项 / 列表行 / 页签）水平方向舒展扫过，方形图标钮保持圆润扩散
    let wide = w > h * 2.0;
    let (rx, ry) = if wide {
        let max_dx = ox.max(w - ox).max(w * 0.5);
        let max_dy = oy.max(h - oy).max(h * 0.65);
        let start_rx = (h * 0.38).min(w * 0.16);
        let start_ry = h * 0.28;
        (
            start_rx + (max_dx * 1.10 - start_rx) * expand,
            start_ry + (max_dy * 1.25 - start_ry) * expand,
        )
    } else {
        let max_d = max_corner_distance((ox, oy), w, h).max(8.0);
        let start_r = (w.min(h) * 0.14).max(2.5);
        let r = start_r + (max_d * 1.08 - start_r) * expand;
        (r, r)
    };

    // 前 18% 柔和涌起亮起，后 82% 随波纹扩散缓缓融进悬停底韵
    let env = if t < 0.18 {
        t / 0.18
    } else {
        (1.0 - (t - 0.18) / 0.82).powf(1.5)
    };
    // 边缘微光随涟漪同步柔和亮起后缓缓收隐，不再突兀一闪而过
    let pulse_env = if t < 0.24 {
        ease(Easing::EaseOut, t / 0.24)
    } else {
        (1.0 - (t - 0.24) / 0.76).powf(1.65)
    };
    let (fill_peak, ring_peak, border_peak) = if is_light {
        (0.065, 0.13, 0.18)
    } else {
        (0.085, 0.17, 0.22)
    };

    Some(HoverWaveFrame {
        rx,
        ry,
        fill_alpha: fill_peak * env,
        ring_alpha: ring_peak * env,
        border_pulse_alpha: (border_peak * pulse_env).clamp(0.0, 1.0),
    })
}

/// 平滑悬停常驻微光透明度（移入柔和亮起、移出柔滑淡出）。
pub fn hover_glow_alpha(level: f32, is_light: bool) -> f32 {
    let l = level.clamp(0.0, 1.0);
    let peak = if is_light { 0.032 } else { 0.042 };
    peak * l
}

// ─── 元素级动画状态（挂在 window.with_element_state） ──────────

#[derive(Clone, Copy, Debug)]
struct ClickRipple {
    /// 点击点（相对元素左上角，像素）。
    origin: (f32, f32),
    started_at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct HoverWave {
    origin: (f32, f32),
    started_at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct HoverFade {
    from: f32,
    to: f32,
    started_at: Instant,
    duration: Duration,
}

impl HoverFade {
    fn settled(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started_at: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    fn value_at(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed >= self.duration {
            return self.to;
        }
        let t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        self.from + (self.to - self.from) * ease(Easing::EaseOut, t)
    }

    fn running_at(&self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started_at) < self.duration
    }

    fn retarget(&mut self, target: f32, now: Instant) {
        let current = self.value_at(now);
        if (target - self.to).abs() < 1e-4 {
            return;
        }
        let full = if target > current {
            WAVE_HOVER_IN_DURATION
        } else {
            WAVE_HOVER_OUT_DURATION
        };
        self.from = current;
        self.to = target;
        self.started_at = now;
        self.duration = full.mul_f32((target - current).abs().clamp(0.0, 1.0));
    }
}

#[derive(Debug)]
struct WaveState {
    hovered: bool,
    hover_fade: HoverFade,
    hover_wave: Option<HoverWave>,
    ripples: Vec<ClickRipple>,
    pressed: bool,
    released_at: Option<Instant>,
}

impl Default for WaveState {
    fn default() -> Self {
        Self {
            hovered: false,
            hover_fade: HoverFade::settled(0.0),
            hover_wave: None,
            ripples: Vec::new(),
            pressed: false,
            released_at: None,
        }
    }
}

impl WaveState {
    fn local_origin(pos: Point<Pixels>, bounds: Bounds<Pixels>) -> (f32, f32) {
        (
            f32::from(pos.x - bounds.origin.x).clamp(0.0, f32::from(bounds.size.width).max(0.0)),
            f32::from(pos.y - bounds.origin.y).clamp(0.0, f32::from(bounds.size.height).max(0.0)),
        )
    }

    fn on_hover_change(
        &mut self,
        now_hovered: bool,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        now: Instant,
    ) -> bool {
        if self.hovered == now_hovered {
            return false;
        }
        self.hovered = now_hovered;
        if now_hovered {
            self.hover_fade.retarget(1.0, now);
            self.hover_wave = Some(HoverWave {
                origin: Self::local_origin(pos, bounds),
                started_at: now,
            });
        } else {
            self.hover_fade.retarget(0.0, now);
            if self.pressed {
                self.pressed = false;
                self.released_at = Some(now);
            }
        }
        true
    }

    fn push_click(&mut self, pos: Point<Pixels>, bounds: Bounds<Pixels>, now: Instant) {
        self.ripples
            .retain(|r| now.saturating_duration_since(r.started_at) < WAVE_CLICK_DURATION);
        if self.ripples.len() >= MAX_RIPPLES {
            self.ripples.remove(0);
        }
        self.ripples.push(ClickRipple {
            origin: Self::local_origin(pos, bounds),
            started_at: now,
        });
        self.pressed = true;
        self.released_at = None;
    }

    fn revoke_click(&mut self, started_at: Instant) {
        if let Some(idx) = self
            .ripples
            .iter()
            .rposition(|r| r.started_at == started_at)
        {
            self.ripples.remove(idx);
        }
        self.pressed = false;
    }

    fn on_mouse_up(&mut self, now: Instant) -> bool {
        if !self.pressed {
            return false;
        }
        self.pressed = false;
        self.released_at = Some(now);
        true
    }

    fn press_alpha(&self, now: Instant, is_light: bool) -> f32 {
        let peak = if is_light { 0.055 } else { 0.065 };
        if self.pressed {
            return peak;
        }
        let Some(at) = self.released_at else {
            return 0.0;
        };
        let elapsed_ms = now.saturating_duration_since(at).as_secs_f32() * 1000.0;
        if elapsed_ms >= PRESS_RELEASE_MS {
            return 0.0;
        }
        let t = (elapsed_ms / PRESS_RELEASE_MS).clamp(0.0, 1.0);
        peak * (1.0 - ease(Easing::EaseOutUi, t))
    }

    fn prune_and_is_animating(&mut self, now: Instant) -> bool {
        self.ripples
            .retain(|r| now.saturating_duration_since(r.started_at) < WAVE_CLICK_DURATION);
        if self
            .hover_wave
            .is_some_and(|w| now.saturating_duration_since(w.started_at) >= WAVE_HOVER_DURATION)
        {
            self.hover_wave = None;
        }
        if self.released_at.is_some_and(|at| {
            now.saturating_duration_since(at).as_secs_f32() * 1000.0 >= PRESS_RELEASE_MS
        }) {
            self.released_at = None;
        }
        !self.ripples.is_empty()
            || self.hover_wave.is_some()
            || self.hover_fade.running_at(now)
            || self.released_at.is_some()
    }
}

type SharedWaveState = Rc<RefCell<WaveState>>;

// ─── 共用绘制与事件接线 ──────────────────────────────────────

fn clamped_radius(radius: Pixels, bounds: Bounds<Pixels>) -> Pixels {
    let half_min = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) * 0.5;
    let r = f32::from(radius);
    if r >= FULL_RADIUS_SENTINEL - 1.0 {
        px(half_min.max(0.0))
    } else {
        px(r.clamp(0.0, half_min.max(0.0)))
    }
}

fn paint_wave_effects(
    state_rc: &SharedWaveState,
    hitbox: &Hitbox,
    bounds: Bounds<Pixels>,
    radius: Pixels,
    tint: Option<Hsla>,
    clickable: bool,
    window: &mut Window,
) {
    if !animations_enabled() {
        return;
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 1.0 || h < 1.0 {
        return;
    }
    let now = Instant::now();
    let pal = palette();
    let (hover_tint, click_tint) = resolve_tint(tint, pal);
    let corner_r = clamped_radius(radius, bounds);

    // 同步本帧实际悬停状态（兜底捕获鼠标在树重建或列表滚动后离开/落入）
    let currently_hovered = hitbox.is_hovered(window);
    let mouse_pos = window.mouse_position();
    let (hover_level, hover_wave_snap, ripples_snap, press_alpha, animating) = {
        let mut st = state_rc.borrow_mut();
        st.on_hover_change(currently_hovered, mouse_pos, bounds, now);
        let animating = st.prune_and_is_animating(now);
        let hover_level = st.hover_fade.value_at(now);
        let hover_wave_snap = st.hover_wave;
        let ripples_snap = st.ripples.clone();
        let press_alpha = st.press_alpha(now, pal.is_light);
        (
            hover_level,
            hover_wave_snap,
            ripples_snap,
            press_alpha,
            animating,
        )
    };

    let glow_alpha = hover_glow_alpha(hover_level, pal.is_light);
    let has_paint = glow_alpha > 0.002
        || hover_wave_snap.is_some()
        || !ripples_snap.is_empty()
        || press_alpha > 0.002;

    if has_paint {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            // 1. 平滑悬停微光底韵
            if glow_alpha > 0.002 {
                window.paint_quad(
                    fill(bounds, with_alpha(hover_tint, glow_alpha))
                        .corner_radii(Corners::all(corner_r)),
                );
            }

            // 2. 鼠标移入选中波动（涟漪扩散 + 圆角内缘呼吸微光）
            if let Some(hw) = hover_wave_snap {
                let elapsed_ms =
                    now.saturating_duration_since(hw.started_at).as_secs_f32() * 1000.0;
                if let Some(frame) = hover_wave_frame(elapsed_ms, w, h, hw.origin, pal.is_light) {
                    let cx = f32::from(bounds.origin.x) + hw.origin.0;
                    let cy = f32::from(bounds.origin.y) + hw.origin.1;
                    let wave_bounds = Bounds::new(
                        point(px(cx - frame.rx), px(cy - frame.ry)),
                        size(px(frame.rx * 2.0), px(frame.ry * 2.0)),
                    );
                    let wave_r = px(frame.rx.min(frame.ry));
                    window.paint_quad(quad(
                        wave_bounds,
                        Corners::all(wave_r),
                        with_alpha(hover_tint, frame.fill_alpha),
                        Edges::all(px(1.0)),
                        with_alpha(hover_tint, frame.ring_alpha),
                        BorderStyle::Solid,
                    ));
                    if frame.border_pulse_alpha > 0.004 {
                        window.paint_quad(quad(
                            bounds,
                            Corners::all(corner_r),
                            gpui::transparent_black(),
                            Edges::all(px(1.0)),
                            with_alpha(hover_tint, frame.border_pulse_alpha),
                            BorderStyle::Solid,
                        ));
                    }
                }
            }

            // 3. 按下瞬间触感反馈
            if press_alpha > 0.002 {
                window.paint_quad(
                    fill(bounds, with_alpha(click_tint, press_alpha))
                        .corner_radii(Corners::all(corner_r)),
                );
            }

            // 4. 点击水波纹（主波面 + 领跑光环 + 滞后次余波环）
            for ripple in &ripples_snap {
                let elapsed_ms = now
                    .saturating_duration_since(ripple.started_at)
                    .as_secs_f32()
                    * 1000.0;
                let max_d = max_corner_distance(ripple.origin, w, h);
                if let Some(frame) = click_ripple_frame(elapsed_ms, max_d, pal.is_light) {
                    let cx = f32::from(bounds.origin.x) + ripple.origin.0;
                    let cy = f32::from(bounds.origin.y) + ripple.origin.1;
                    let r = frame.radius;
                    let main_bounds = Bounds::new(
                        point(px(cx - r), px(cy - r)),
                        size(px(r * 2.0), px(r * 2.0)),
                    );
                    window.paint_quad(quad(
                        main_bounds,
                        Corners::all(px(r)),
                        with_alpha(click_tint, frame.fill_alpha),
                        Edges::all(px(frame.ring_width)),
                        with_alpha(click_tint, frame.ring_alpha),
                        BorderStyle::Solid,
                    ));
                    if let Some((er, ea)) = frame.echo {
                        let echo_bounds = Bounds::new(
                            point(px(cx - er), px(cy - er)),
                            size(px(er * 2.0), px(er * 2.0)),
                        );
                        window.paint_quad(quad(
                            echo_bounds,
                            Corners::all(px(er)),
                            gpui::transparent_black(),
                            Edges::all(px(1.0)),
                            with_alpha(click_tint, ea),
                            BorderStyle::Solid,
                        ));
                    }
                }
            }
        });
    }

    // 只在有活跃动效时要下一帧；播完立刻停帧
    if animating {
        window.request_animation_frame();
    }

    // 挂事件监听：不拦鼠标、不吞事件，只在跨边界或点击时 notify 当前视图
    let view = window.current_view();

    {
        let st = state_rc.clone();
        let hb = hitbox.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !animations_enabled() {
                return;
            }
            let now_hovered = hb.is_hovered(window);
            let changed = st.borrow_mut().on_hover_change(
                now_hovered,
                event.position,
                bounds,
                Instant::now(),
            );
            if changed {
                cx.notify(view);
            }
        });
    }

    {
        let st = state_rc.clone();
        let hb = hitbox.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !animations_enabled() {
                return;
            }
            let now_hovered = hb.is_hovered(window);
            let changed = st.borrow_mut().on_hover_change(
                now_hovered,
                event.position,
                bounds,
                Instant::now(),
            );
            if changed {
                cx.notify(view);
            }
        });
    }

    {
        let st = state_rc.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _window, cx| {
            if phase != DispatchPhase::Capture || !animations_enabled() {
                return;
            }
            let changed = st.borrow_mut().on_hover_change(
                false,
                point(px(0.0), px(0.0)),
                bounds,
                Instant::now(),
            );
            if changed {
                cx.notify(view);
            }
        });
    }

    if clickable {
        {
            let st = state_rc.clone();
            let hb = hitbox.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !animations_enabled()
                    || !hb.is_hovered(window)
                {
                    return;
                }
                let now = Instant::now();
                if !try_claim_click(event.position, bounds, &st, now) {
                    return;
                }
                st.borrow_mut().push_click(event.position, bounds, now);
                cx.notify(view);
            });
        }
        {
            let st = state_rc.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                if st.borrow_mut().on_mouse_up(Instant::now()) {
                    cx.notify(view);
                }
            });
        }
    }
}

// ─── 子元素型波动叠加层（挂在 Stateful<Div> 上，不改返回类型） ──

/// 绝对定位铺满父控件的波动反馈叠加层。
pub struct WaveLayer {
    id: ElementId,
    radius: Pixels,
    tint: Option<Hsla>,
    clickable: bool,
}

impl WaveLayer {
    pub fn new(radius: Pixels, tint: Option<Hsla>) -> Self {
        Self {
            id: ElementId::Name("__mt_wave__".into()),
            radius,
            tint,
            clickable: true,
        }
    }

    pub fn with_id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = id.into();
        self
    }

    pub fn hover_only(mut self) -> Self {
        self.clickable = false;
        self
    }
}

/// 创建一个独立的波动子层（给无 `Stateful` 的普通 `Div` 使用，需传入局部唯一 id）。
pub fn wave_layer(id: impl Into<ElementId>, radius: Pixels, tint: Option<Hsla>) -> WaveLayer {
    WaveLayer::new(radius, tint).with_id(id)
}

pub struct WavePrepaint {
    hitbox: Hitbox,
    state: SharedWaveState,
}

impl Element for WaveLayer {
    type RequestLayoutState = ();
    type PrepaintState = WavePrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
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
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.0).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let state = match id {
            Some(gid) => window.with_element_state::<SharedWaveState, _>(gid, |prev, _| {
                let s = prev.unwrap_or_default();
                (s.clone(), s)
            }),
            None => Rc::new(RefCell::new(WaveState::default())),
        };
        WavePrepaint { hitbox, state }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        paint_wave_effects(
            &prepaint.state,
            &prepaint.hitbox,
            bounds,
            self.radius,
            self.tint,
            self.clickable,
            window,
        );
    }
}

// ─── 包装型波动元素（给无法 `.child()` 的组件如 gpui-component Button 用） ──

/// 包裹任意元素以叠加点击水波纹与鼠标移入选中波动（零布局改动）。
pub struct WaveBox {
    id: ElementId,
    child: AnyElement,
    radius: Pixels,
    tint: Option<Hsla>,
    clickable: bool,
}

/// 把任意 `IntoElement` 包上点击水波纹与移入选中波动。
pub fn wave_box(
    id: impl Into<ElementId>,
    child: impl IntoElement,
    radius: Pixels,
    tint: Option<Hsla>,
) -> WaveBox {
    WaveBox {
        id: id.into(),
        child: child.into_any_element(),
        radius,
        tint,
        clickable: true,
    }
}

impl Element for WaveBox {
    type RequestLayoutState = ();
    type PrepaintState = WavePrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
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
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let state = match id {
            Some(gid) => window.with_element_state::<SharedWaveState, _>(gid, |prev, _| {
                let s = prev.unwrap_or_default();
                (s.clone(), s)
            }),
            None => Rc::new(RefCell::new(WaveState::default())),
        };
        WavePrepaint { hitbox, state }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        paint_wave_effects(
            &prepaint.state,
            &prepaint.hitbox,
            bounds,
            self.radius,
            self.tint,
            self.clickable,
            window,
        );
    }
}

// ─── 链式扩展 Trait（与 TooltipExt 同风格） ───────────────────

/// 给任意带 `.id(...)` 的可交互容器一键挂载「点击水波纹 + 鼠标移入选中波动」。
///
/// ```ignore
/// div().id("save-btn").cursor_pointer().wave().on_click(...)
/// div().id("danger-btn").cursor_pointer().wave_tint(px(4.0), ui::color_error())
/// ```
pub trait WaveExt: StatefulInteractiveElement + ParentElement + Styled + Sized {
    /// 默认 4px 圆角、主题自适应色调的点击水波纹 + 移入选中波动。
    fn wave(self) -> Self {
        self.relative().child(WaveLayer::new(px(4.0), None))
    }

    /// 指定圆角（轮廓微光贴合控件圆角）。
    fn wave_rounded(self, radius: Pixels) -> Self {
        self.relative().child(WaveLayer::new(radius, None))
    }

    /// 全圆角胶囊 / 圆形按钮（圆角自动钳到短边一半）。
    fn wave_full(self) -> Self {
        self.relative()
            .child(WaveLayer::new(px(FULL_RADIUS_SENTINEL), None))
    }

    /// 指定圆角与专属波动色调（如危险按钮红、主按钮对比色）。
    fn wave_tint(self, radius: Pixels, tint: Hsla) -> Self {
        self.relative().child(WaveLayer::new(radius, Some(tint)))
    }
}

impl<T: StatefulInteractiveElement + ParentElement + Styled> WaveExt for T {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 最远顶点距离按实际落点算() {
        // 落在正中:到四角等距
        let d_center = max_corner_distance((50.0, 20.0), 100.0, 40.0);
        assert!((d_center - (50.0_f32.hypot(20.0))).abs() < 1e-4);
        // 落在左上角:到右下角最远
        let d_corner = max_corner_distance((0.0, 0.0), 100.0, 40.0);
        assert!((d_corner - (100.0_f32.hypot(40.0))).abs() < 1e-4);
        assert!(d_corner > d_center);
        // 越界坐标自动钳回矩形内
        assert_eq!(max_corner_distance((-20.0, -10.0), 100.0, 40.0), d_corner);
    }

    #[test]
    fn 点击水波纹单调扩散并在终态收零() {
        let max_d = 120.0;
        let early = click_ripple_frame(20.0, max_d, false).expect("起步活跃");
        let mid = click_ripple_frame(140.0, max_d, false).expect("中段活跃");
        let late = click_ripple_frame(320.0, max_d, false).expect("尾段活跃");
        assert!(early.radius < mid.radius && mid.radius < late.radius);
        assert!(mid.echo.is_some(), "中段应有滞后次余波环");
        assert!(late.fill_alpha < mid.fill_alpha, "后半程平滑淡出");
        assert!(
            click_ripple_frame(WAVE_CLICK_DURATION.as_secs_f32() * 1000.0, max_d, false).is_none(),
            "播完即停"
        );
    }

    #[test]
    fn 移入选中波动宽条呈椭圆_方钮呈圆形_播完即停() {
        let wide = hover_wave_frame(80.0, 220.0, 28.0, (20.0, 14.0), false).unwrap();
        assert!(wide.rx > wide.ry * 1.5, "宽条应水平舒展扫过: {wide:?}");
        assert!(wide.border_pulse_alpha > 0.0);

        let square = hover_wave_frame(80.0, 32.0, 32.0, (16.0, 16.0), false).unwrap();
        assert!((square.rx - square.ry).abs() < 1e-4, "方钮呈圆形扩散");

        assert!(
            hover_wave_frame(
                WAVE_HOVER_DURATION.as_secs_f32() * 1000.0,
                220.0,
                28.0,
                (20.0, 14.0),
                false,
            )
            .is_none(),
            "播完即停"
        );
    }

    #[test]
    fn 嵌套控件同坐标点击只认领最内层() {
        let t0 = Instant::now();
        let p = point(px(120.0), px(64.0));
        let outer_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(280.0), px(60.0)));
        let inner_bounds = Bounds::new(point(px(108.0), px(52.0)), size(px(24.0), px(24.0)));
        let outer: SharedWaveState = Rc::new(RefCell::new(WaveState::default()));
        let inner: SharedWaveState = Rc::new(RefCell::new(WaveState::default()));

        // 情形 1：内层先认领，外层后到 -> 外层被拒
        assert!(try_claim_click(p, inner_bounds, &inner, t0));
        inner.borrow_mut().push_click(p, inner_bounds, t0);
        assert!(!try_claim_click(
            p,
            outer_bounds,
            &outer,
            t0 + Duration::from_millis(1)
        ));
        assert_eq!(inner.borrow().ripples.len(), 1);
        assert_eq!(outer.borrow().ripples.len(), 0);

        // 情形 2：外层先认领，内层后到 -> 自动撤销外层波纹并由内层接管
        let t1 = t0 + CLICK_CLAIM_WINDOW + Duration::from_millis(5);
        assert!(try_claim_click(p, outer_bounds, &outer, t1));
        outer.borrow_mut().push_click(p, outer_bounds, t1);
        assert_eq!(outer.borrow().ripples.len(), 1);
        let t2 = t1 + Duration::from_millis(1);
        assert!(try_claim_click(p, inner_bounds, &inner, t2));
        inner.borrow_mut().push_click(p, inner_bounds, t2);
        assert_eq!(
            outer.borrow().ripples.len(),
            0,
            "外层波纹被更小内层自动撤销"
        );
        assert!(!outer.borrow().pressed);
        assert_eq!(inner.borrow().ripples.len(), 2);
    }

    #[test]
    fn 悬停渐变半路掉头不跳变() {
        let t0 = Instant::now();
        let mut fade = HoverFade::settled(0.0);
        fade.retarget(1.0, t0);
        let mid = t0 + Duration::from_millis(50);
        let shown = fade.value_at(mid);
        assert!(shown > 0.0 && shown < 1.0);
        // 半路移出：从当前显示值平滑回落
        fade.retarget(0.0, mid);
        assert!((fade.value_at(mid) - shown).abs() < 1e-5);
        assert!(!fade.running_at(mid + WAVE_HOVER_OUT_DURATION + Duration::from_millis(5)));
        assert_eq!(
            fade.value_at(mid + WAVE_HOVER_OUT_DURATION + Duration::from_millis(5)),
            0.0
        );
    }

    #[test]
    fn 连点最多叠加三圈且旧波自然淘汰() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(30.0)));
        let p = point(px(50.0), px(15.0));
        let t0 = Instant::now();
        let mut st = WaveState::default();
        for i in 0..5 {
            st.push_click(p, bounds, t0 + Duration::from_millis(i * 40));
        }
        assert_eq!(st.ripples.len(), MAX_RIPPLES);
        // 播完后全部清理，不再请求帧
        let after =
            t0 + Duration::from_millis(4 * 40) + WAVE_CLICK_DURATION + Duration::from_millis(10);
        assert!(!st.prune_and_is_animating(after));
        assert!(st.ripples.is_empty());
    }
}
