//! 主题包背景图渲染(补上 [`crate::theme_bridge`] 里那条 TODO)。
//!
//! # 原版怎么铺的
//!
//! `src/utils/themePackManager.ts:462-471` —— 图挂在 `#root` 的 inline background 上:
//!
//! ```css
//! background-image: linear-gradient(<dim>, <dim>), url("<图>");
//! background-size: cover;
//! background-position: <focusX>% <focusY>%;
//! background-repeat: no-repeat;
//! ```
//!
//! 三条语义要照搬:
//!
//! 1. **cover**:按「容器/图片宽高比」取较大的缩放系数,溢出的那一维被裁掉;
//! 2. **focus 是百分比定位**,不是平移量 —— CSS 的 `background-position: X% Y%` 意思是
//!    「图片自身 X% 处对齐容器 X% 处」,换算出来的偏移是 `(容器 - 缩放后) * focus`。
//!    focus=0.5 才是居中;gpui 自带的 [`gpui::ObjectFit::Cover`] **恒定居中**,
//!    所以这里没法直接用它,得自己算 bounds;
//! 3. **压暗层与图合成在同一个 background 上**:先画图,再在**同一块 bounds** 上盖一层
//!    `art.dim` 的纯色 quad(`dim` 已经含 alpha,由 `backgroundDim` 算好)。
//!
//! # 挂在哪
//!
//! 原版是**窗口级**(`#root`),整个三栏都透着同一张图;终端只是因为
//! 「默认背景不发 quad」+ 半透明的 `TerminalTheme::background` 而透出来。
//! 所以推荐接法也是窗口级:
//!
//! ```ignore
//! // mt-app 的根容器,**第一个 child**(要在三栏之下)
//! use mt_ui::background::background_art;
//! let art = store.read(cx).background_art().cloned();   // AppStore 已备好这个口
//! div().size_full().relative()
//!     .when_some(art, |this, art| {
//!         this.child(div().absolute().inset_0().child(background_art(art)))
//!     })
//!     .child(three_columns)
//! ```
//!
//! 只想让终端区有图(任务书里那条)时用 [`crate::TerminalView::set_background_art`],
//! 它会把这一层画在 grid **底下**、hitbox 之外,不影响任何输入。
//!
//! ⚠️ **overdraw**:窗口级铺一张 + 每个终端再铺一张 = 同一块像素画两遍图两遍纱罩,
//! 而且两层纱罩会把 dim 平方。两者**二选一**,别同时开。

use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use gpui::{
    App, Bounds, ContentMask, Corners, DevicePixels, Element, GlobalElementId, ImageAssetLoader,
    InspectorElementId, LayoutId, Pixels, RenderImage, Resource, Size, Style, Window, fill,
    linear_color_stop, linear_gradient, point, px, size,
};

use crate::theme_bridge::BackgroundArt;

/// 铺放方式。`Cover` 取较大系数(裁边),`Contain` 取较小系数(留白)。
/// 两者只差一个 `max`/`min` —— 原版只用 `cover`,`Contain` 备着给设置页的预览缩略图。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Cover,
    Contain,
}

/// 图片在容器里的落位。**纯函数,单测钉在这上面**。
///
/// `focus` 是 CSS `background-position` 的百分比语义(0..1),会被钳到 0..1。
/// 图片尺寸为 0(还没解码出来 / 坏图)时原样返回容器 bounds。
pub fn fit_bounds(
    container: Bounds<Pixels>,
    image: Size<DevicePixels>,
    focus: (f32, f32),
    fit: Fit,
) -> Bounds<Pixels> {
    let (iw, ih) = (
        u32::from(image.width) as f32,
        u32::from(image.height) as f32,
    );
    let (cw, ch) = (
        f32::from(container.size.width),
        f32::from(container.size.height),
    );
    if iw <= 0.0 || ih <= 0.0 || cw <= 0.0 || ch <= 0.0 {
        return container;
    }
    let (sx, sy) = (cw / iw, ch / ih);
    let scale = match fit {
        Fit::Cover => sx.max(sy),
        Fit::Contain => sx.min(sy),
    };
    let (w, h) = (iw * scale, ih * scale);
    let (fx, fy) = (focus.0.clamp(0.0, 1.0), focus.1.clamp(0.0, 1.0));
    Bounds::new(
        point(
            px(f32::from(container.origin.x) + (cw - w) * fx),
            px(f32::from(container.origin.y) + (ch - h) * fy),
        ),
        size(px(w), px(h)),
    )
}

/// 背景图 + 压暗纱罩。铺满自己的 bounds。
///
/// 图片走 gpui 的资产系统异步解码([`ImageAssetLoader`] + `Resource::Path`,
/// 直接读磁盘,不经 http),**首帧多半还没解码好** —— 那一帧什么都不画,
/// 解码完 gpui 会自己重绘一次。所以别在这层加「加载中」占位:
/// 主题刚切过去闪一个灰块比什么都不闪更难看。
#[derive(Clone)]
pub struct BackgroundArtElement {
    art: BackgroundArt,
    fit: Fit,
    /// 额外的整体透明度(0..1)。设置页做小预览时可以调低。
    opacity: f32,
    source: ArtSource,
}

/// 位图从哪来。
#[derive(Clone)]
enum ArtSource {
    /// 按 `art.image` 走资源系统取原图(窗口级背景)
    Original,
    /// 调用方备好的位图(见 [`BackgroundArtElement::prepared_image`]);`None` = 还没好
    Prepared(Option<Arc<RenderImage>>),
}

/// 解码期静态模糊背景图缓存键（`blur_tenths` = 逻辑 px × 10，避免 f32 无法 Hash）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BlurredBgKey {
    path: Arc<Path>,
    blur_tenths: u16,
}

/// 窗口背景图在 `backgroundBlur > 0` 时使用的异步预模糊资产：
/// 后台解码原图 → 限幅降采样（长边 ≤ 1280px）→ 两趟滑窗盒模糊（近似高斯）→ 缓存，
/// 渲染期零逐帧模糊开销。
enum BlurredBackgroundAsset {}

impl gpui::Asset for BlurredBackgroundAsset {
    type Source = BlurredBgKey;
    type Output = Option<Arc<RenderImage>>;

    fn load(
        key: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let decode = <ImageAssetLoader as gpui::Asset>::load(Resource::Path(key.path.clone()), cx);
        let blur_px = f32::from(key.blur_tenths) / 10.0;
        async move {
            let full = decode.await.ok()?;
            blur_render_image(&full, blur_px)
        }
    }
}

/// 预模糊背景图的最大边长（px）：模糊图不需要 4K 纹理，降采样后既快又省显存，
/// 保持原始宽高比所以 [`fit_bounds`] 的 cover + focus 裁切完全一致。
const BLUR_MAX_DIM: u32 = 1280;

fn blur_render_image(full: &RenderImage, blur_px: f32) -> Option<Arc<RenderImage>> {
    let size = full.size(0);
    let src_w = u32::try_from(size.width.0).ok()?;
    let src_h = u32::try_from(size.height.0).ok()?;
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let src = full.as_bytes(0)?;
    let max_side = src_w.max(src_h);
    let scale = if max_side > BLUR_MAX_DIM {
        BLUR_MAX_DIM as f32 / max_side as f32
    } else {
        1.0
    };
    let dst_w = ((src_w as f32 * scale).round() as u32).max(1) as usize;
    let dst_h = ((src_h as f32 * scale).round() as u32).max(1) as usize;
    let mut buf = downscale_bgra(src, src_w as usize, src_h as usize, dst_w, dst_h);
    // 盒模糊两趟等效标准差约为 1.15 * radius，且降采样图再放大到屏幕会按 1/scale 放大模糊感；
    // 按 0.5 系数折算，使声明的 backgroundBlur 数值贴近 CSS blur(Npx) 的直观观感。
    let passes = if blur_px <= 1.5 { 1 } else { 2 };
    let radius = ((blur_px * scale * 0.5).round() as usize).clamp(1, 16);
    box_blur_bgra(&mut buf, dst_w, dst_h, radius, passes);
    for px_bytes in buf.as_chunks_mut::<4>().0 {
        px_bytes[3] = 0xFF;
    }
    let img = image::RgbaImage::from_raw(dst_w as u32, dst_h as u32, buf)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
}

/// 纯 Rust 双线性降采样（BGRA 4 字节像素，零 unsafe，保持原始比例）。
fn downscale_bgra(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let mut dst = vec![0u8; dw * dh * 4];
    let sx_ratio = sw as f32 / dw as f32;
    let sy_ratio = sh as f32 / dh as f32;
    for y in 0..dh {
        let fy = (y as f32 + 0.5) * sy_ratio - 0.5;
        let y0 = (fy.floor() as isize).clamp(0, sh as isize - 1) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..dw {
            let fx = (x as f32 + 0.5) * sx_ratio - 0.5;
            let x0 = (fx.floor() as isize).clamp(0, sw as isize - 1) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = (fx - x0 as f32).clamp(0.0, 1.0);

            let i00 = (y0 * sw + x0) * 4;
            let i10 = (y0 * sw + x1) * 4;
            let i01 = (y1 * sw + x0) * 4;
            let i11 = (y1 * sw + x1) * 4;
            let out = (y * dw + x) * 4;
            for c in 0..3 {
                let top = src[i00 + c] as f32 * (1.0 - wx) + src[i10 + c] as f32 * wx;
                let bot = src[i01 + c] as f32 * (1.0 - wx) + src[i11 + c] as f32 * wx;
                dst[out + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
            dst[out + 3] = 0xFF;
        }
    }
    dst
}

/// 就地滑窗盒模糊（BGRA，每趟横竖各一遍，两趟近似高斯；边缘复制不发暗）。
fn box_blur_bgra(buf: &mut [u8], w: usize, h: usize, radius: usize, passes: usize) {
    if w == 0 || h == 0 || radius == 0 || passes == 0 {
        return;
    }
    let mut tmp = vec![0u8; buf.len()];
    for _ in 0..passes {
        blur_line(buf, &mut tmp, w, h, radius, |x, y| (y * w + x) * 4);
        blur_line(&tmp, buf, h, w, radius, |y, x| (y * w + x) * 4);
    }
}

fn blur_line(
    src: &[u8],
    dst: &mut [u8],
    len: usize,
    lanes: usize,
    radius: usize,
    index: impl Fn(usize, usize) -> usize,
) {
    let count = (2 * radius + 1) as u32;
    let clamp = |i: isize| i.clamp(0, len as isize - 1) as usize;
    for lane in 0..lanes {
        let mut acc = [0u32; 3];
        for i in -(radius as isize)..=(radius as isize) {
            let p = index(clamp(i), lane);
            acc[0] += src[p] as u32;
            acc[1] += src[p + 1] as u32;
            acc[2] += src[p + 2] as u32;
        }
        for x in 0..len {
            let q = index(x, lane);
            dst[q] = (acc[0] / count) as u8;
            dst[q + 1] = (acc[1] / count) as u8;
            dst[q + 2] = (acc[2] / count) as u8;
            let add = index(clamp(x as isize + radius as isize + 1), lane);
            let sub = index(clamp(x as isize - radius as isize), lane);
            for c in 0..3 {
                acc[c] += src[add + c] as u32;
                acc[c] -= src[sub + c] as u32;
            }
        }
    }
}

impl BackgroundArtElement {
    pub fn new(art: BackgroundArt) -> Self {
        Self {
            art,
            fit: Fit::Cover,
            opacity: 1.0,
            source: ArtSource::Original,
        }
    }

    /// 画调用方给的位图,不按 `art.image` 取原图。`None` = 还没备好,那一帧
    /// 什么都不画(口径同上)。
    ///
    /// 给设置页的皮肤卡片用:卡片只有两三百像素宽,原图动辄 2560×1440
    /// (解出来 15 MB 内存 + 同样大的显存),卡片换成按显示尺寸缩的缩略图
    /// (缩略图的生成与释放在 mt-app 那边)。铺法(cover + focus + 纱罩)不变 ——
    /// 缩略图与原图同宽高比,[`fit_bounds`] 算出来的落位一样。
    pub fn prepared_image(mut self, image: Option<Arc<RenderImage>>) -> Self {
        self.source = ArtSource::Prepared(image);
        self
    }

    pub fn fit(mut self, fit: Fit) -> Self {
        self.fit = fit;
        self
    }

    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// 解码好的位图。没好返回 `None`(见结构体注释)。
    fn image(&self, window: &mut Window, cx: &mut App) -> Option<Arc<RenderImage>> {
        if let ArtSource::Prepared(image) = &self.source {
            return image.clone();
        }
        if self.art.blur > 0.05 {
            let key = BlurredBgKey {
                path: Arc::from(self.art.image.as_path()),
                blur_tenths: (self.art.blur.clamp(0.0, 24.0) * 10.0).round() as u16,
            };
            return window
                .use_asset::<BlurredBackgroundAsset>(&key, cx)
                .flatten();
        }
        let resource = Resource::Path(self.art.image.clone().into());
        window
            .use_asset::<ImageAssetLoader>(&resource, cx)
            .and_then(|r| r.ok())
    }

    /// 在给定 bounds 上画一层。给 [`crate::TerminalElement`] 这类**已经有自己的
    /// Element** 的宿主内联调用,免得多套一层布局节点。
    pub fn paint_into(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let Some(data) = self.image(window, cx) else {
            return;
        };
        let img_bounds = fit_bounds(bounds, data.size(0), self.art.focus, self.fit);
        let mut dim = self.art.dim;
        dim.a *= self.opacity;
        let dim_bottom = self.art.dim_bottom.map(|mut c| {
            c.a *= self.opacity;
            c
        });
        // 裁到容器内:cover 一定有一维溢出,不裁会糊到邻居身上
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if window
                .paint_image(bounds, img_bounds, Corners::default(), data, 0, false)
                .is_err()
            {
                return;
            }
            // 纱罩与图合成在同一块 bounds 上；支持纯色或自顶向下的双色渐变纱罩
            match dim_bottom {
                Some(bottom) if dim.a > 0.0 || bottom.a > 0.0 => {
                    window.paint_quad(fill(
                        bounds,
                        linear_gradient(
                            180.0,
                            linear_color_stop(dim, 0.0),
                            linear_color_stop(bottom, 1.0),
                        ),
                    ));
                }
                _ if dim.a > 0.0 => {
                    window.paint_quad(fill(bounds, dim));
                }
                _ => {}
            }
        });
    }
}

impl Element for BackgroundArtElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.).into();
        style.size.height = gpui::relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.paint_into(bounds, window, cx);
    }
}

/// 便捷构造:`div().absolute().inset_0().child(background_art(art))`。
pub fn background_art(art: BackgroundArt) -> BackgroundArtElement {
    BackgroundArtElement::new(art)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.0), px(0.0)), size(px(w), px(h)))
    }

    fn img(w: u32, h: u32) -> Size<DevicePixels> {
        size(DevicePixels(w as i32), DevicePixels(h as i32))
    }

    fn tuple(b: Bounds<Pixels>) -> (f32, f32, f32, f32) {
        (
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height),
        )
    }

    #[test]
    fn cover_取较大系数_溢出的一维被裁() {
        // 容器 400x300(4:3),图 800x800(1:1)→ 按宽缩不够高,取按高的系数 300/800
        let b = fit_bounds(container(400.0, 300.0), img(800, 800), (0.5, 0.5), Fit::Cover);
        let (x, y, w, h) = tuple(b);
        assert!((w - 400.0).abs() < 0.01 && (h - 400.0).abs() < 0.01, "{w}x{h}");
        // focus 0.5 = 居中:横向刚好,纵向各溢出 50
        assert!((x - 0.0).abs() < 0.01 && (y + 50.0).abs() < 0.01, "({x},{y})");
    }

    #[test]
    fn focus_是百分比定位_不是平移量() {
        // 同上,focus 纵向 0 = 图的顶边对齐容器顶边
        let b = fit_bounds(container(400.0, 300.0), img(800, 800), (0.5, 0.0), Fit::Cover);
        assert!((tuple(b).1 - 0.0).abs() < 0.01);
        // focus 纵向 1 = 图的底边对齐容器底边
        let b = fit_bounds(container(400.0, 300.0), img(800, 800), (0.5, 1.0), Fit::Cover);
        let (_, y, _, h) = tuple(b);
        assert!((y + h - 300.0).abs() < 0.01, "底边应贴容器底,实际 y={y} h={h}");
    }

    #[test]
    fn focus_越界被钳住() {
        // theme_bridge 那边已经钳过一次,这里是第二道 —— 越界会把图整个推出可视区
        let a = fit_bounds(container(400.0, 300.0), img(800, 800), (0.5, 9.0), Fit::Cover);
        let b = fit_bounds(container(400.0, 300.0), img(800, 800), (0.5, 1.0), Fit::Cover);
        assert_eq!(tuple(a), tuple(b));
    }

    #[test]
    fn contain_取较小系数_四周留白() {
        let b = fit_bounds(container(400.0, 300.0), img(800, 800), (0.5, 0.5), Fit::Contain);
        let (x, y, w, h) = tuple(b);
        assert!((w - 300.0).abs() < 0.01 && (h - 300.0).abs() < 0.01, "{w}x{h}");
        assert!((x - 50.0).abs() < 0.01 && y.abs() < 0.01, "({x},{y})");
    }

    #[test]
    fn 容器带原点偏移时跟着走() {
        let c = Bounds::new(point(px(100.0), px(40.0)), size(px(400.0), px(300.0)));
        let b = fit_bounds(c, img(400, 300), (0.5, 0.5), Fit::Cover);
        assert_eq!(tuple(b), (100.0, 40.0, 400.0, 300.0));
    }

    #[test]
    fn 图片或容器为零时不算数() {
        let c = container(400.0, 300.0);
        assert_eq!(tuple(fit_bounds(c, img(0, 0), (0.5, 0.5), Fit::Cover)), tuple(c));
        let zero = container(0.0, 0.0);
        assert_eq!(
            tuple(fit_bounds(zero, img(10, 10), (0.5, 0.5), Fit::Cover)),
            tuple(zero)
        );
    }

    #[test]
    fn 背景图盒模糊与降采样保持纯色不变() {
        let src = [40u8, 80, 120, 255].repeat(16);
        let scaled = downscale_bgra(&src, 4, 4, 2, 2);
        assert_eq!(scaled.len(), 16);
        for px in scaled.as_chunks::<4>().0 {
            assert_eq!(px, &[40, 80, 120, 255]);
        }
        let mut buf = scaled;
        box_blur_bgra(&mut buf, 2, 2, 2, 2);
        for px in buf.as_chunks::<4>().0 {
            assert_eq!(&px[..3], &[40, 80, 120]);
        }
    }
}
