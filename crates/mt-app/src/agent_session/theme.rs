//! 原生聊天界面设计 token（对标 orca `main.css` / `native-chat-appearance-style.ts` 混色公式，
//! 源色取 mini-term 当前主题）。
//!
//! 所有表面底色、边框与文字层级均由当前主题前景 `fg` 与背景 `bg` 按固定比例推导（文字与边框
//! 用 `fg` 的 alpha 叠在画布上，等价于 CSS `color-mix(in srgb, fg P%, canvas)`），从而在亮色、
//! 暗色及任意外置主题包下自动与终端区视觉统一；当存在外置主题包背景图时，主画布遵循终端区
//! 单层着色约定保持通透，并对气泡 / 输入卡 / 浮层保底不透明度（≥80% 对比可读性）。
//!
//! orca 在「终端配色」模式下的混比（相对画布，`native-chat-appearance-style.ts:330-388`）：
//! accent（悬停 / 选中底）9%、muted 7%、popover 与 card 4%、border 与 input 7%、ring 44%；
//! **primary = 强调前景（单色）**、primary-foreground = 画布。选中 / 激活态因此是前景单色，
//! 不再用主题 accent 着色（B1 R5#16）。

use gpui::{Hsla, Rgba, px};
use mt_app_core::agent_session::{
    ChatContentWidth, ChatTypeScale, chat_contrast_mix, chat_strong_mix,
};
use mt_ui::theme_bridge::{ChatAccentMode, ChatThemePack, ChatUserStyle, ThemeSurfaceStyle};

use crate::ui;

/// 在 sRGB 空间把 `fg` 按 `fg_ratio`（0.0–1.0）混入 `bg`（等价于 CSS `color-mix(in srgb, fg P%, bg)`）。
pub(super) fn mix_srgb(bg: Hsla, fg: Hsla, fg_ratio: f32) -> Hsla {
    let t = fg_ratio.clamp(0.0, 1.0);
    let b: Rgba = bg.into();
    let f: Rgba = fg.into();
    let mixed = Rgba {
        r: b.r * (1.0 - t) + f.r * t,
        g: b.g * (1.0 - t) + f.g * t,
        b: b.b * (1.0 - t) + f.b * t,
        a: 1.0,
    };
    mixed.into()
}

/// 字体阶梯、间距单位与列宽布局参数（orca `native-chat-appearance.css:1-19`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChatTypography {
    /// 正文字号（默认 13px，范围 12–28px）。
    pub body_px: f32,
    /// UI 行高 = round(正文×20/13)（13px 时 20px）。
    pub line_height_px: f32,
    /// 正文散文行高（= 行高 × 用户的行高系数；缺省系数时等于 `line_height_px`）。
    pub prose_line_height_px: f32,
    /// UI 控件基准字号：正文缺省 13 时 14px，否则 clamp(正文, 12, 20)。
    pub ui_px: f32,
    /// 次级 / 小字：min(正文, UI×12/14)。
    pub xs_px: f32,
    /// 极小徽章 / 分组标题：min(正文, UI×11/14)。
    pub xxs_px: f32,
    /// 最小字：max(9, UI×10/14)。
    pub xxxs_px: f32,
    /// 代码块与行内代码字号（独立设置，默认 12px）。
    pub code_px: f32,
    /// 一个 spacing 单位 = UI / 3.5（UI 14px 时 4px），间距、图标随它整体缩放。
    pub spacing_px: f32,
    /// 内容列最大宽（`None` = Full）。
    pub max_width_px: Option<f32>,
    /// 时间线外层左右留白（不含内容列自己的 5px；rail 显示时 9 单位，否则按视口宽 3 / 4 单位，
    /// 由视图按 `transcript_inset_x_px` 每帧写入）。
    pub inset_x_px: f32,
}

impl ChatTypography {
    /// 只给正文字号与列宽时，代码字号与行高取缺省（测试用）。
    #[cfg(test)]
    pub fn resolve(font_size: u32, width: ChatContentWidth) -> Self {
        Self::with(
            font_size,
            mt_app_core::agent_session::CHAT_CODE_FONT_SIZE_DEFAULT,
            mt_app_core::agent_session::CHAT_LINE_HEIGHT_DEFAULT,
            width,
        )
    }

    pub fn with(
        font_size: u32,
        code_font_size: u32,
        line_height: f32,
        width: ChatContentWidth,
    ) -> Self {
        Self::from_scale(
            ChatTypeScale::resolve(font_size, code_font_size, line_height),
            width,
        )
    }

    pub fn from_scale(scale: ChatTypeScale, width: ChatContentWidth) -> Self {
        Self {
            body_px: scale.body_px,
            line_height_px: scale.line_height_px,
            prose_line_height_px: scale.prose_line_height_px,
            ui_px: scale.ui_px,
            xs_px: scale.xs_px,
            xxs_px: scale.xxs_px,
            xxxs_px: scale.xxxs_px,
            code_px: scale.code_px,
            spacing_px: scale.spacing_px,
            max_width_px: width.max_width_px(),
            inset_x_px: scale.space(3.0),
        }
    }

    /// 换上本帧的时间线外层留白（见 [`Self::inset_x_px`]）。
    pub fn with_inset(mut self, inset_x_px: f32) -> Self {
        self.inset_x_px = inset_x_px;
        self
    }

    /// 回到纯逻辑层的字号阶梯（骨架几何计算用）。
    pub fn scale(self) -> ChatTypeScale {
        ChatTypeScale {
            body_px: self.body_px,
            ui_px: self.ui_px,
            xs_px: self.xs_px,
            xxs_px: self.xxs_px,
            xxxs_px: self.xxxs_px,
            code_px: self.code_px,
            line_height_px: self.line_height_px,
            prose_line_height_px: self.prose_line_height_px,
            spacing_px: self.spacing_px,
        }
    }

    pub fn body_size(self) -> gpui::Pixels {
        px(self.body_px)
    }

    /// 正文散文行高（消息段落与列表）。
    pub fn body_line_height(self) -> gpui::Pixels {
        px(self.prose_line_height_px)
    }

    pub fn ui_size(self) -> gpui::Pixels {
        px(self.ui_px)
    }

    pub fn xs_size(self) -> gpui::Pixels {
        px(self.xs_px)
    }

    pub fn xxs_size(self) -> gpui::Pixels {
        px(self.xxs_px)
    }

    pub fn code_size(self) -> gpui::Pixels {
        px(self.code_px)
    }

    /// `units` 个 spacing 单位（Tailwind `p-3` = 3 单位）。
    pub fn sp(self, units: f32) -> gpui::Pixels {
        px(units * self.spacing_px)
    }

    /// 以缺省字号（UI 14px）写的定值 px 按当前字号等比换算。
    pub fn scaled(self, px_at_default: f32) -> gpui::Pixels {
        px(px_at_default * self.spacing_px / 4.0)
    }
}

/// 原生聊天全套配色 token。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChatTokens {
    pub is_dark: bool,
    pub has_bg_art: bool,
    /// 主画布底色：暗色 fg 5% 轻混入，亮色即背景（透明背景下不叠实底）。
    pub canvas_bg: Hsla,
    /// 画布的不透明实色（primary-foreground、覆盖按钮底的圆形衬底用）。
    pub canvas_solid: Hsla,
    pub header_bg: Hsla,
    /// 正文文字（fg 88%，随对比度设置在 56/64%–100% 之间变化）。
    pub text_body: Hsla,
    /// 强调 / 标题文字（正文 + 10，封顶 100%）。
    pub text_strong: Hsla,
    /// muted-foreground（fg 62%）。
    pub text_muted: Hsla,
    /// faint：muted 再按亮 100% / 暗 83% 混入画布（≈ fg 62% / 51%）。
    pub text_subtle: Hsla,
    /// hint：faint 再按亮 72% / 暗 67% 混入画布（≈ fg 45% / 34%，对 composer 底保 3:1）。
    pub text_hint: Hsla,
    /// 代码文字（fg 85%）。
    pub code_fg: Hsla,
    /// 用户气泡底 / 边（亮 4%/7%，暗 7%/6%）。
    pub user_bubble_bg: Hsla,
    pub user_bubble_border: Hsla,
    /// 折叠渐变底部融合色。
    pub user_bubble_fade: Hsla,
    /// 代码块底 / 边（亮 2%/7%，暗 3.5%/7%）。
    pub code_bg: Hsla,
    pub code_border: Hsla,
    /// 代码块头部底色。
    pub code_header_bg: Hsla,
    /// 行内代码底 / 边（亮 4%/9%，暗 6%/8%）。
    pub inline_code_bg: Hsla,
    pub inline_code_border: Hsla,
    /// 输入卡底（暗 4%，亮 = 画布）/ 恒定边框（亮 11% / 暗 9%，聚焦不变色）。
    pub composer_bg: Hsla,
    pub composer_border: Hsla,
    /// card / popover 底（4%）。
    pub card_bg: Hsla,
    pub popover_bg: Hsla,
    /// muted 底（7%）。
    pub muted_bg: Hsla,
    /// border / input（7%）。
    pub border_soft: Hsla,
    pub border_card: Hsla,
    /// accent（悬停 / 选中底，9%）。
    pub hover_bg: Hsla,
    pub pill_bg: Hsla,
    /// ring（44%）与聚焦描边（fg 50%）。
    pub ring: Hsla,
    pub focus_ring: Hsla,
    /// 提问卡选项边框（亮 16% / 暗 12%）。
    pub question_option_border: Hsla,
    /// 原生提问卡外框：orca `NativeChatQuestionCard` 的 `border-primary/28`（primary 28%）。
    pub question_card_border: Hsla,
    /// 提问卡头部色带：orca `bg-primary/9`（primary 9%）。
    pub question_band: Hsla,
    /// orca `bg-chat-foreground/5`：quiet 审批卡次按钮、选项瓦片、手填框、记录行工具 chip 的底。
    pub chip_bg: Hsla,
    /// orca `hover:bg-foreground/8`：选项瓦片悬停。
    pub chip_hover_bg: Hsla,
    /// orca `chat-foreground/10`：quiet 按钮悬停、记录行 / 回执的左边线。
    pub quiet_hover_bg: Hsla,
    /// orca `ring-foreground/45` / `outline-foreground/45`：选中瓦片内描边、键盘焦点外描边。
    pub option_ring: Hsla,
    /// orca `bg-status-success/16`：「Recommended」胶囊底。
    pub success_soft_bg: Hsla,
    /// orca `bg-primary/90`：实心主按钮悬停（primary 90%）。
    pub primary_hover: Hsla,
    /// orca `text-destructive/70`：失败工具行的图标。
    pub error_icon: Hsla,
    /// orca diff 行悬停 `hover:bg-accent/20`（accent 9% × 20%）。
    pub row_hover_bg: Hsla,
    /// orca 输入框上方任务清单的底 `bg-muted/30`（muted 7% × 30%）。
    pub task_dock_bg: Hsla,
    /// 全屏 sheet 底（暗 3%，亮 = 画布）。
    pub sheet_bg: Hsla,
    /// 选区底：链接蓝按亮 30% / 暗 40% 混入画布。
    pub selection_bg: Hsla,
    /// 链接色（主题蓝混 70%）。
    pub link: Hsla,
    /// 警告 / 未读 / diff 增删：语义色 70% 混入前景。
    pub chat_warning: Hsla,
    pub unread: Hsla,
    pub diff_added: Hsla,
    pub diff_removed: Hsla,
    /// 查找高亮 / 当前项（黄 50% / 橙 60%）。
    pub search_match_bg: Hsla,
    pub search_current_bg: Hsla,
    /// primary（单色强调前景或主题 accent）与其上的文字色。
    pub accent: Hsla,
    pub primary_fg: Hsla,
    /// 选中底（= accent 9% 或主题 accent 淡底）。
    pub accent_subtle: Hsla,
    /// 主题自己的强调色（只留给确需品牌色的地方）。
    pub theme_accent: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
    pub attention: Hsla,
    // ─── 主题包扩展风格与几何 ───
    /// 用户消息呈现风格（右对齐气泡 / 左竖线卡片 / 全宽通栏条）。
    pub user_style: ChatUserStyle,
    /// 是否启用了主题强调色模式（`chat.accentMode == "themed"`）。
    pub themed_accent: bool,
    /// 用户消息正文色（默认 = `text_strong`，可由 `chat.userBubbleText` 覆盖）。
    pub user_bubble_text: Hsla,
    /// `Stripe` 风格用户消息左侧竖条色。
    pub user_stripe_accent: Hsla,
    /// 助手正文可选轻衬底与边框（`None` = 保持透明流式无框）。
    pub assistant_surface_bg: Option<Hsla>,
    pub assistant_surface_border: Option<Hsla>,
    /// 输入卡聚焦态边框色（`monochrome` 模式等于恒定 `composer_border`；`themed` 模式自动或按声明高亮）。
    pub composer_focus_border: Hsla,
    /// 输入卡提醒光晕色（`composer_glow_shadow` 用）。
    pub composer_glow: Hsla,
    /// 额度条常规进度填充色。
    pub progress_fill: Hsla,
    /// 上下文环常规进度弧色。
    pub ring_accent: Hsla,
    /// 阴影强度倍率（来自 `effects.shadowStrength`，0.0 扁平 ~ 1.8 强影）。
    pub shadow_strength: f32,
    /// 几何圆角阶梯（px）：气泡 / 输入卡 / 代码块 / 交互卡 / 控件 / 弹层。
    pub bubble_radius: f32,
    pub composer_radius: f32,
    pub code_radius: f32,
    pub card_radius: f32,
    pub control_radius: f32,
    pub popover_radius: f32,
}

/// 在 `canvas_solid` 与 `opaque_fg` 中挑选相对 `bg` WCAG 对比度更高的前景色，
/// 防止主题强调色偏亮或偏暗时按钮文字/图标糊掉。
fn best_contrast_fg(bg: Hsla, a: Hsla, b: Hsla) -> Hsla {
    if crate::theme::contrast(bg, a) >= crate::theme::contrast(bg, b) {
        a
    } else {
        b
    }
}

/// 按外置背景图与覆盖色规则解析表面色：
/// - 无覆盖时使用推导色 `derived`，有图时套 `default_art_alpha`（或 `pack_surface_alpha`）；
/// - 有覆盖色时：无图原样用（或补不透明），有图时若覆盖色不透明则套表面不透明度，若自带透明度则保底 `>= 0.72` 可读。
fn resolve_surface(
    override_color: Option<Hsla>,
    derived_solid: Hsla,
    has_bg_art: bool,
    default_art_alpha: f32,
    pack_surface_alpha: Option<f32>,
) -> Hsla {
    let art_alpha = pack_surface_alpha.unwrap_or(default_art_alpha);
    match override_color {
        Some(c) => {
            if has_bg_art {
                if c.a >= 0.999 {
                    Hsla { a: art_alpha, ..c }
                } else {
                    Hsla {
                        a: c.a.clamp(0.55, 1.0),
                        ..c
                    }
                }
            } else {
                c
            }
        }
        None => Hsla {
            a: if has_bg_art { art_alpha } else { 1.0 },
            ..derived_solid
        },
    }
}

impl ChatTokens {
    /// 从当前 mini-term 主题色盘推导整套聊天配色 token（缺省对比度，测试用）。
    #[cfg(test)]
    pub fn resolve(has_bg_art: bool) -> Self {
        Self::resolve_with(
            has_bg_art,
            mt_app_core::agent_session::CHAT_CONTRAST_DEFAULT,
        )
    }

    /// 从当前 mini-term 主题色盘与外置主题包扩展样式推导整套聊天配色 token，带对比度设置（50–150）。
    pub fn resolve_with(has_bg_art: bool, contrast: u32) -> Self {
        let fg = ui::text_primary();
        let bg = ui::bg_base();
        let is_dark = bg.l < 0.5;
        let extras = ui::theme_extras();
        Self::from_theme_with_pack(
            ThemeSources {
                fg,
                bg,
                accent: ui::accent(),
                link_blue: ui::color_info(),
                success: ui::color_success(),
                warning: ui::color_warning(),
                error: ui::color_error(),
                attention: ui::color_attention(),
            },
            is_dark,
            has_bg_art,
            contrast,
            extras.from_pack.then_some(extras.chat),
            extras.surface,
        )
    }

    #[cfg(test)]
    pub fn from_theme(src: ThemeSources, is_dark: bool, has_bg_art: bool, contrast: u32) -> Self {
        Self::from_theme_with_pack(
            src,
            is_dark,
            has_bg_art,
            contrast,
            None,
            ThemeSurfaceStyle::default(),
        )
    }

    pub fn from_theme_with_pack(
        src: ThemeSources,
        is_dark: bool,
        has_bg_art: bool,
        contrast: u32,
        pack: Option<ChatThemePack>,
        surface_style: ThemeSurfaceStyle,
    ) -> Self {
        let opaque_bg = Hsla { a: 1.0, ..src.bg };
        let opaque_fg = Hsla { a: 1.0, ..src.fg };
        let opaque_accent = Hsla {
            a: 1.0,
            ..src.accent
        };
        let fg_at = |p: f32| ui::with_alpha(opaque_fg, p);
        let pick = |light: f32, dark: f32| if is_dark { dark } else { light };

        let canvas_solid = if is_dark {
            mix_srgb(opaque_bg, opaque_fg, 0.05)
        } else {
            opaque_bg
        };

        let pack_ref = pack.unwrap_or_default();
        let themed = pack.is_some() && pack_ref.accent_mode == ChatAccentMode::Themed;
        let pack_surface_alpha = pack.and_then(|p| p.surface_opacity);

        // 透明外置背景图模式下，TerminalArea 根容器已铺一层半透明 `ui::bg_terminal()`：
        // 默认主画布不叠加额外不透明底（仅暗色叠极轻 3% 前景轻纱，与实装版同通透度）；
        // 仅当主题包显式声明 `chat.canvasBg` 或 `chat.canvasOpacity` 时才叠附加氛围层。
        let canvas_bg = match (pack_ref.canvas_bg, pack_ref.canvas_opacity) {
            (Some(c), Some(op)) => Hsla {
                a: if has_bg_art { op } else { c.a },
                ..c
            },
            (Some(c), None) => {
                if has_bg_art && c.a >= 0.999 {
                    Hsla { a: 0.14, ..c }
                } else {
                    c
                }
            }
            (None, Some(op)) => {
                if has_bg_art {
                    Hsla {
                        a: op,
                        ..canvas_solid
                    }
                } else if is_dark {
                    fg_at(0.05)
                } else {
                    gpui::transparent_black()
                }
            }
            (None, None) => {
                if has_bg_art {
                    if is_dark {
                        fg_at(0.03)
                    } else {
                        gpui::transparent_black()
                    }
                } else if is_dark {
                    // TerminalArea 已铺 bg_terminal()，无背景图时同样叠一层 5% fg 达成 orca 暗色 canvas 效果
                    fg_at(0.05)
                } else {
                    gpui::transparent_black()
                }
            }
        };

        let solid = |p: f32| mix_srgb(canvas_solid, opaque_fg, p);
        let surface = |color: Hsla, art_alpha: f32| Hsla {
            a: if has_bg_art {
                pack_surface_alpha.unwrap_or(art_alpha)
            } else {
                1.0
            },
            ..color
        };

        let body_mix = chat_contrast_mix(contrast, !is_dark) / 100.0;
        let strong_mix = chat_strong_mix(body_mix * 100.0) / 100.0;
        let muted = 0.62;
        let faint = muted * pick(1.0, 0.83);
        let hint = faint * pick(0.72, 0.67);

        let text_strong = fg_at(strong_mix);
        let user_bubble_solid = solid(pick(0.04, 0.07));
        let user_bubble_bg = resolve_surface(
            pack_ref.user_bubble_bg,
            user_bubble_solid,
            has_bg_art,
            0.84,
            pack_surface_alpha,
        );
        let user_bubble_fade = Hsla {
            a: 1.0,
            ..user_bubble_bg
        };
        let user_bubble_border = pack_ref
            .user_bubble_border
            .unwrap_or_else(|| fg_at(pick(0.07, 0.06)));
        let user_bubble_text = pack_ref.user_bubble_text.unwrap_or(text_strong);

        let assistant_surface_bg = pack_ref.assistant_surface_bg.map(|c| {
            if has_bg_art && c.a >= 0.999 {
                Hsla {
                    a: pack_surface_alpha.unwrap_or(0.84),
                    ..c
                }
            } else {
                c
            }
        });
        let assistant_surface_border = pack_ref.assistant_surface_border;

        let code_bg = resolve_surface(
            pack_ref.code_bg,
            solid(pick(0.02, 0.035)),
            has_bg_art,
            0.82,
            pack_surface_alpha,
        );
        let code_header_bg = resolve_surface(
            pack_ref.code_header_bg,
            solid(pick(0.035, 0.055)),
            has_bg_art,
            0.86,
            pack_surface_alpha,
        );
        let code_border = pack_ref.code_border.unwrap_or_else(|| fg_at(0.07));
        let inline_code_bg = resolve_surface(
            pack_ref.inline_code_bg,
            solid(pick(0.04, 0.06)),
            has_bg_art,
            0.82,
            pack_surface_alpha,
        );
        let inline_code_border = pack_ref
            .inline_code_border
            .unwrap_or_else(|| fg_at(pick(0.09, 0.08)));

        let composer_bg = resolve_surface(
            pack_ref.composer_bg,
            if is_dark { solid(0.04) } else { opaque_bg },
            has_bg_art,
            0.86,
            pack_surface_alpha,
        );
        let composer_border = pack_ref
            .composer_border
            .unwrap_or_else(|| fg_at(pick(0.11, 0.09)));
        let composer_focus_border = pack_ref.composer_focus_border.unwrap_or_else(|| {
            if themed {
                ui::with_alpha(opaque_accent, pick(0.62, 0.56))
            } else {
                composer_border
            }
        });
        let composer_glow = pack_ref.composer_glow.unwrap_or_else(|| {
            if themed {
                opaque_accent
            } else {
                text_strong
            }
        });

        let card_bg = resolve_surface(
            pack_ref.card_bg,
            solid(0.04),
            has_bg_art,
            0.86,
            pack_surface_alpha,
        );
        let border_card = pack_ref.card_border.unwrap_or_else(|| fg_at(0.07));
        let popover_bg = resolve_surface(
            pack_ref.popover_bg,
            solid(0.04),
            has_bg_art,
            0.94,
            pack_surface_alpha.map(|a| a.max(0.92)),
        );

        let semantic = |color: Hsla| mix_srgb(opaque_fg, Hsla { a: 1.0, ..color }, 0.70);

        let accent = if themed {
            opaque_accent
        } else {
            fg_at(strong_mix)
        };
        let primary_fg = if themed {
            best_contrast_fg(opaque_accent, canvas_solid, opaque_fg)
        } else {
            canvas_solid
        };
        let primary_hover = if themed {
            ui::with_alpha(opaque_accent, 0.88)
        } else {
            fg_at(strong_mix * 0.90)
        };
        let accent_subtle = if themed {
            ui::with_alpha(opaque_accent, pick(0.13, 0.16))
        } else {
            fg_at(0.09)
        };
        let ring = if themed {
            ui::with_alpha(opaque_accent, 0.52)
        } else {
            fg_at(0.44)
        };
        let focus_ring = if themed {
            ui::with_alpha(opaque_accent, 0.62)
        } else {
            fg_at(0.50)
        };
        let question_card_border = pack_ref.question_card_border.unwrap_or_else(|| {
            if themed {
                ui::with_alpha(opaque_accent, 0.36)
            } else {
                fg_at(strong_mix * 0.28)
            }
        });
        let question_band = pack_ref.question_band_bg.unwrap_or_else(|| {
            if themed {
                ui::with_alpha(opaque_accent, pick(0.09, 0.12))
            } else {
                fg_at(strong_mix * 0.09)
            }
        });
        let progress_fill = pack_ref.progress_fill.unwrap_or_else(|| {
            if themed {
                ui::with_alpha(opaque_accent, 0.78)
            } else {
                ui::with_alpha(text_strong, 0.48)
            }
        });
        let ring_accent = pack_ref.progress_fill.unwrap_or_else(|| {
            if themed {
                ui::with_alpha(opaque_accent, 0.82)
            } else {
                fg_at(muted)
            }
        });
        let user_stripe_accent = pack_ref.user_bubble_border.unwrap_or_else(|| {
            if themed {
                opaque_accent
            } else {
                fg_at(muted)
            }
        });

        let base_r = surface_style.surface_radius;
        let derive_r = |explicit: Option<f32>, factor: f32, max: f32, default: f32| -> f32 {
            explicit
                .or_else(|| base_r.map(|r| (r * factor).round().clamp(0.0, max)))
                .unwrap_or(default)
        };

        Self {
            is_dark,
            has_bg_art,
            canvas_bg,
            canvas_solid,
            header_bg: gpui::transparent_black(),
            text_body: fg_at(body_mix),
            text_strong,
            text_muted: fg_at(muted),
            text_subtle: fg_at(faint),
            text_hint: fg_at(hint),
            code_fg: fg_at(0.85),
            user_bubble_bg,
            user_bubble_border,
            user_bubble_fade,
            code_bg,
            code_border,
            code_header_bg,
            inline_code_bg,
            inline_code_border,
            composer_bg,
            composer_border,
            card_bg,
            popover_bg,
            muted_bg: fg_at(0.07),
            border_soft: fg_at(0.07),
            border_card,
            hover_bg: fg_at(0.09),
            pill_bg: fg_at(0.07),
            ring,
            focus_ring,
            question_option_border: fg_at(pick(0.16, 0.12)),
            question_card_border,
            question_band,
            chip_bg: fg_at(0.05),
            chip_hover_bg: fg_at(0.08),
            quiet_hover_bg: fg_at(0.10),
            option_ring: if themed {
                ui::with_alpha(opaque_accent, 0.55)
            } else {
                fg_at(0.45)
            },
            success_soft_bg: ui::with_alpha(
                Hsla {
                    a: 1.0,
                    ..src.success
                },
                0.16,
            ),
            primary_hover,
            error_icon: ui::with_alpha(
                Hsla {
                    a: 1.0,
                    ..src.error
                },
                0.70,
            ),
            row_hover_bg: fg_at(0.09 * 0.20),
            task_dock_bg: fg_at(0.07 * 0.30),
            sheet_bg: surface(if is_dark { solid(0.03) } else { opaque_bg }, 0.92),
            selection_bg: pack_ref.selection_bg.unwrap_or_else(|| {
                mix_srgb(
                    canvas_solid,
                    Hsla {
                        a: 1.0,
                        ..if themed { opaque_accent } else { src.link_blue }
                    },
                    pick(0.30, 0.40),
                )
            }),
            link: pack_ref.link.unwrap_or_else(|| {
                if themed {
                    semantic(opaque_accent)
                } else {
                    semantic(src.link_blue)
                }
            }),
            chat_warning: semantic(src.warning),
            unread: if themed {
                semantic(opaque_accent)
            } else {
                semantic(src.link_blue)
            },
            diff_added: semantic(src.success),
            diff_removed: semantic(src.error),
            search_match_bg: pack_ref.search_match_bg.unwrap_or(Hsla {
                a: 0.50,
                ..mt_ui::rgb8(0xf5, 0xc5, 0x18)
            }),
            search_current_bg: pack_ref.search_current_bg.unwrap_or(Hsla {
                a: 0.60,
                ..mt_ui::rgb8(0xf0, 0x88, 0x3e)
            }),
            accent,
            primary_fg,
            accent_subtle,
            theme_accent: src.accent,
            success: src.success,
            warning: src.warning,
            error: src.error,
            attention: src.attention,
            user_style: pack_ref.user_style,
            themed_accent: themed,
            user_bubble_text,
            user_stripe_accent,
            assistant_surface_bg,
            assistant_surface_border,
            composer_focus_border,
            composer_glow,
            progress_fill,
            ring_accent,
            shadow_strength: surface_style.shadow_strength,
            bubble_radius: derive_r(pack_ref.bubble_radius, 1.2, 24.0, 12.0),
            composer_radius: derive_r(pack_ref.composer_radius, 1.35, 24.0, 14.0),
            code_radius: derive_r(pack_ref.code_radius, 0.8, 18.0, 8.0),
            card_radius: derive_r(pack_ref.card_radius, 0.85, 18.0, 8.0),
            control_radius: derive_r(pack_ref.control_radius, 0.6, 12.0, 6.0),
            popover_radius: derive_r(None, 1.0, 20.0, 10.0),
        }
    }
}

/// 推导 token 用到的主题源色。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ThemeSources {
    pub fg: Hsla,
    pub bg: Hsla,
    pub accent: Hsla,
    pub link_blue: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
    pub attention: Hsla,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(fg: Hsla, bg: Hsla) -> ThemeSources {
        ThemeSources {
            fg,
            bg,
            accent: mt_ui::rgb8(0xc8, 0x80, 0x5a),
            link_blue: mt_ui::rgb8(0x44, 0x93, 0xf8),
            success: mt_ui::rgb8(0x81, 0xb8, 0x8b),
            warning: mt_ui::rgb8(0xea, 0xb3, 0x08),
            error: mt_ui::rgb8(0xc7, 0x4e, 0x39),
            attention: mt_ui::rgb8(0xf0, 0x88, 0x3e),
        }
    }

    fn dark_src() -> ThemeSources {
        sources(mt_ui::rgb8(0xf0, 0xec, 0xe6), mt_ui::rgb8(0x08, 0x07, 0x06))
    }

    fn light_src() -> ThemeSources {
        sources(mt_ui::rgb8(0x0a, 0x0a, 0x0a), mt_ui::rgb8(0xff, 0xff, 0xff))
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.005
    }

    #[test]
    fn orca_mix_formula_derives_light_and_dark_tokens() {
        let dark = ChatTokens::from_theme(dark_src(), true, false, 100);
        assert!(dark.user_bubble_bg.l > mt_ui::rgb8(0x08, 0x07, 0x06).l);
        assert!(close(dark.text_body.a, 0.88));
        assert!(close(dark.text_strong.a, 0.98));
        assert!(close(dark.text_muted.a, 0.62));
        assert!(close(dark.text_subtle.a, 0.62 * 0.83));
        assert!(close(dark.text_hint.a, 0.62 * 0.83 * 0.67));
        assert!(close(dark.code_fg.a, 0.85));
        assert!(close(dark.composer_border.a, 0.09));
        assert!(close(dark.hover_bg.a, 0.09));
        assert!(close(dark.border_soft.a, 0.07));
        assert!(close(dark.ring.a, 0.44));
        assert!(close(dark.focus_ring.a, 0.50));
        assert!(close(dark.question_option_border.a, 0.12));
        // primary 是单色强调前景，primary-foreground 是画布
        assert!(close(dark.accent.a, 0.98));
        assert_eq!(
            dark.accent.h,
            ui::with_alpha(mt_ui::rgb8(0xf0, 0xec, 0xe6), 1.0).h
        );
        assert_eq!(dark.primary_fg, dark.canvas_solid);

        let light = ChatTokens::from_theme(light_src(), false, false, 100);
        assert!(light.user_bubble_bg.l < 1.0);
        assert!(close(light.composer_border.a, 0.11));
        assert!(close(light.text_subtle.a, 0.62));
        assert!(close(light.text_hint.a, 0.62 * 0.72));
        // 亮色 composer 底就是画布
        assert_eq!(
            light.composer_bg,
            ui::with_alpha(mt_ui::rgb8(0xff, 0xff, 0xff), 1.0)
        );

        // 透明背景图下保持 ≥80% 卡片与输入卡不透明度
        let glass = ChatTokens::from_theme(dark_src(), true, true, 100);
        assert!(glass.user_bubble_bg.a >= 0.80);
        assert!(glass.composer_bg.a >= 0.80);
    }

    #[test]
    fn 交互卡与工具行token按orca混比推导() {
        let dark = ChatTokens::from_theme(dark_src(), true, false, 100);
        // primary/N 跟着单色强调前景（strong 98%）走
        assert!(close(dark.question_card_border.a, 0.98 * 0.28));
        assert!(close(dark.question_band.a, 0.98 * 0.09));
        assert!(close(dark.primary_hover.a, 0.98 * 0.90));
        assert_eq!(dark.question_band.h, dark.accent.h);
        assert!(close(dark.chip_bg.a, 0.05));
        assert!(close(dark.chip_hover_bg.a, 0.08));
        assert!(close(dark.quiet_hover_bg.a, 0.10));
        assert!(close(dark.option_ring.a, 0.45));
        assert!(close(dark.row_hover_bg.a, 0.018));
        assert!(close(dark.task_dock_bg.a, 0.021));
        // 语义色只调透明度，色相不变
        assert!(close(dark.success_soft_bg.a, 0.16));
        assert_eq!(dark.success_soft_bg.h, dark.success.h);
        assert!(close(dark.error_icon.a, 0.70));
        assert_eq!(dark.error_icon.h, dark.error.h);
        // 对比度调低时 primary 系一起变淡
        let soft = ChatTokens::from_theme(dark_src(), true, false, 50);
        assert!(close(soft.question_band.a, 0.66 * 0.09));
    }

    #[test]
    fn 对比度只调正文与强调两档() {
        let soft = ChatTokens::from_theme(dark_src(), true, false, 50);
        assert!(close(soft.text_body.a, 0.56));
        assert!(close(soft.text_strong.a, 0.66));
        assert!(close(soft.text_muted.a, 0.62));
        let sharp = ChatTokens::from_theme(light_src(), false, false, 150);
        assert!(close(sharp.text_body.a, 1.0));
        assert!(close(sharp.text_strong.a, 1.0));
        let soft_light = ChatTokens::from_theme(light_src(), false, false, 50);
        assert!(close(soft_light.text_body.a, 0.64));
    }

    /// 12-10 E2E：代码块里参数名 / 类型名几乎看不见。高亮表里**每一个**名字（gpui-component
    /// `HIGHLIGHT_NAMES` 全集，外加 tree-sitter 常见的带后缀名，经前缀回落到同一组），在内置
    /// 亮暗两套主题下、会话代码块 / 行内代码 / 代码块头三种底与文档页底上，对比度都 ≥4.5；
    /// 注释、标点、运算符、补全提示放宽到 ≥3（理由见 `crate::theme::CODE_FAINT_MIN_CONTRAST`）。
    #[test]
    fn 代码高亮每个名字在亮暗代码底上都读得清() {
        use crate::theme::{
            CODE_FAINT_MIN_CONTRAST, CODE_TEXT_MIN_CONTRAST, contrast, faint_highlight_name,
            highlight_theme_for,
        };
        use mt_ui::theme_bridge::Appearance;
        const NAMES: &[&str] = &[
            "attribute",
            "boolean",
            "comment",
            "comment.doc",
            "constant",
            "constructor",
            "embedded",
            "emphasis",
            "emphasis.strong",
            "enum",
            "function",
            "hint",
            "keyword",
            "label",
            "link_text",
            "link_uri",
            "number",
            "operator",
            "predictive",
            "preproc",
            "primary",
            "property",
            "punctuation",
            "punctuation.bracket",
            "punctuation.delimiter",
            "punctuation.list_marker",
            "punctuation.special",
            "string",
            "string.escape",
            "string.regex",
            "string.special",
            "string.special.symbol",
            "tag",
            "tag.doctype",
            "text.code.span",
            "text.literal",
            "title",
            "type",
            "variable",
            "variable.special",
            "variant",
            // tree-sitter 查询里常见、表里没有、靠前缀回落的名字（`pub fn add(a: i32, b: i32)`
            // 的参数名就是 `variable.parameter`，`i32` 是 `type.builtin`）
            "variable.parameter",
            "variable.builtin",
            "variable.member",
            "type.builtin",
            "function.method",
            "function.builtin",
            "function.macro",
            "keyword.function",
            "keyword.modifier",
            "constant.builtin",
            "string.documentation",
            "comment.line",
        ];
        for (appearance, palette) in [
            (Appearance::Dark, crate::ui::Palette::dark()),
            (Appearance::Light, crate::ui::Palette::light()),
        ] {
            let is_dark = matches!(appearance, Appearance::Dark);
            let chat = ChatTokens::from_theme(
                ThemeSources {
                    fg: palette.text_primary,
                    bg: palette.bg_base,
                    accent: palette.accent,
                    link_blue: palette.color_info,
                    success: palette.color_success,
                    warning: palette.color_warning,
                    error: palette.color_error,
                    attention: palette.color_attention,
                },
                is_dark,
                false,
                mt_app_core::agent_session::CHAT_CONTRAST_DEFAULT,
            );
            let surfaces = [
                ("代码块", chat.code_bg),
                ("行内代码", chat.inline_code_bg),
                ("代码块头", chat.code_header_bg),
                ("文档页", palette.bg_base),
            ];
            let theme = highlight_theme_for(&palette, appearance);
            for name in NAMES {
                let Some(color) = theme.style.syntax.style(name).and_then(|s| s.color) else {
                    panic!("{appearance:?}：高亮名 {name} 没有配色，会回落到组件库的默认色");
                };
                let min = if faint_highlight_name(name) {
                    CODE_FAINT_MIN_CONTRAST
                } else {
                    CODE_TEXT_MIN_CONTRAST
                };
                for (what, bg) in surfaces {
                    let ratio = contrast(color, bg);
                    assert!(
                        ratio >= min,
                        "{appearance:?}：{name} 在{what}底上对比度 {ratio:.2} < {min}"
                    );
                }
            }
        }
    }

    #[test]
    fn typography_scales_and_clamps_properly() {
        let def = ChatTypography::resolve(13, ChatContentWidth::Comfortable);
        assert_eq!(def.body_px, 13.0);
        assert_eq!(def.line_height_px, 20.0);
        assert_eq!(def.ui_px, 14.0);
        assert_eq!(def.code_px, 12.0);
        assert_eq!(def.max_width_px, Some(736.0));
        assert_eq!(def.sp(3.0), px(12.0));
        assert_eq!(def.scaled(32.0), px(32.0));

        let wide = ChatTypography::with(16, 14, 1.8, ChatContentWidth::Wide);
        assert_eq!(wide.body_px, 16.0);
        assert_eq!(wide.code_px, 14.0);
        assert_eq!(wide.prose_line_height_px, (16.0f32 * 1.8).round());
        assert_eq!(wide.max_width_px, Some(960.0));

        let full = ChatTypography::resolve(99, ChatContentWidth::Full);
        assert_eq!(full.body_px, 28.0);
        assert_eq!(full.ui_px, 20.0);
        assert_eq!(full.max_width_px, None);
        assert_eq!(full.scale().spacing_px, 20.0 / 3.5);
    }

    #[test]
    fn 主题包_chat_与圆角材质覆盖正确推导且保持对比度() {
        let pack = ChatThemePack {
            accent_mode: ChatAccentMode::Themed,
            user_style: ChatUserStyle::Stripe,
            surface_opacity: Some(0.88),
            user_bubble_bg: Some(mt_ui::rgb8(0x1e, 0x2a, 0x42)),
            user_bubble_border: Some(mt_ui::rgb8(0x75, 0xd9, 0xff)),
            composer_focus_border: Some(mt_ui::rgb8(0x75, 0xd9, 0xff)),
            composer_glow: Some(mt_ui::rgb8(0xcb, 0xb0, 0xf7)),
            bubble_radius: Some(6.0),
            ..Default::default()
        };
        let surface = ThemeSurfaceStyle {
            surface_radius: Some(5.0),
            shadow_strength: 1.25,
            ..Default::default()
        };
        let tokens = ChatTokens::from_theme_with_pack(
            dark_src(),
            true,
            true,
            100,
            Some(pack),
            surface,
        );
        assert!(tokens.themed_accent);
        assert_eq!(tokens.user_style, ChatUserStyle::Stripe);
        // themed 模式下主按钮色切为主题 accent，按钮前景色与主色保持 ≥ 4.5 对比度
        assert_eq!(tokens.accent.h, dark_src().accent.h);
        assert!(
            crate::theme::contrast(tokens.accent, tokens.primary_fg) >= 4.5,
            "主题色主按钮文字必须清晰可读"
        );
        // 带图时套 chat.surfaceOpacity
        assert!(close(tokens.user_bubble_bg.a, 0.88));
        assert_eq!(tokens.user_bubble_fade.a, 1.0);
        assert_eq!(tokens.composer_focus_border, mt_ui::rgb8(0x75, 0xd9, 0xff));
        assert_eq!(tokens.composer_glow, mt_ui::rgb8(0xcb, 0xb0, 0xf7));
        // 显式 bubble_radius 优先，未显式声明的按 surface_radius=5px 派生
        assert_eq!(tokens.bubble_radius, 6.0);
        assert_eq!(tokens.composer_radius, 7.0);
        assert_eq!(tokens.code_radius, 4.0);
        assert_eq!(tokens.control_radius, 3.0);
        assert!(close(tokens.shadow_strength, 1.25));

        // 浅色主题配极亮 accent 时 primary_fg 应自动切换成深色前景而不是白底
        let bright_yellow_light = ThemeSources {
            accent: mt_ui::rgb8(0xff, 0xe0, 0x40),
            ..light_src()
        };
        let light_tokens = ChatTokens::from_theme_with_pack(
            bright_yellow_light,
            false,
            false,
            100,
            Some(ChatThemePack {
                accent_mode: ChatAccentMode::Themed,
                ..Default::default()
            }),
            ThemeSurfaceStyle::default(),
        );
        assert!(
            crate::theme::contrast(light_tokens.accent, light_tokens.primary_fg) >= 4.5,
            "浅色背景 + 亮黄强调色必须选深色字保证可读性"
        );
    }
}
