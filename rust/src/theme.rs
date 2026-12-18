//! 配色与主题。
//!
//! 颜色不是随手挑的：文字与背景的对比度都按 WCAG 计算过（正文 ≥ 4.5:1，
//! 次要文字 ≥ 4.5:1，弱化文字 ≥ 4.5:1），风险等级另用「色块 + 文字」双编码，
//! 不单靠色相区分——红/橙/绿对红绿色弱用户本来就难分辨。
//!
//! 深色与浅色是两套各自选定的色阶，不是把一套反相。

use egui::{Color32, Rounding, Shadow, Stroke, Visuals};

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

#[derive(Clone, Copy)]
pub struct Palette {
    /// 窗口最底层背景
    pub page: Color32,
    /// 面板背景（顶栏、状态栏、内容区）
    pub panel: Color32,
    /// 卡片、表格、对话框
    pub card: Color32,
    /// 表格斑马纹
    pub stripe: Color32,
    /// 表头底色
    pub header_bg: Color32,
    /// 表格中「已勾选」行的底色。浅色底 + 深色文字，
    /// 不能用 selection.bg_fill（那是深蓝，会把整行文字盖住）。
    pub row_selected: Color32,
    /// 禁用控件底色与文字
    pub disabled_bg: Color32,
    pub disabled_ink: Color32,
    /// 分隔线 / 边框
    pub line: Color32,
    /// 正文
    pub ink: Color32,
    /// 次要文字
    pub secondary: Color32,
    /// 弱化文字（表头、说明）
    pub muted: Color32,
    /// 主操作填充色（配白字）
    pub accent: Color32,
    /// 主色作为文字时的取值（比填充色亮/暗一档，保证可读）
    pub accent_text: Color32,
    /// 主色的浅色底
    pub accent_soft: Color32,
    pub on_accent: Color32,
    /// 危险操作填充色（配白字）
    pub danger: Color32,
    pub danger_text: Color32,
    pub on_danger: Color32,
    /// 普通控件（按钮、输入框）的底色
    pub control: Color32,
    pub control_hover: Color32,
    pub control_active: Color32,
    /// 风险等级的文字色与底色，顺序为 低/中/高
    pub risk: [Color32; 3],
    pub risk_bg: [Color32; 3],
    pub shadow: Shadow,
}

impl Palette {
    pub const fn dark() -> Self {
        Self {
            page: rgb(0x0f1012),
            panel: rgb(0x16181c),
            card: rgb(0x1c1f24),
            stripe: rgb(0x20252b),
            header_bg: rgb(0x2a3038),
            row_selected: rgb(0x233650),
            disabled_bg: rgb(0x23282f),
            disabled_ink: rgb(0x6b7480),
            line: rgb(0x2a2e35),
            ink: rgb(0xe8eaed),
            secondary: rgb(0xa9b0ba),
            muted: rgb(0x8d95a1),
            accent: rgb(0x2a6bc4),
            accent_text: rgb(0x6da7ec),
            accent_soft: rgb(0x1d2e44),
            on_accent: Color32::WHITE,
            danger: rgb(0xc62828),
            danger_text: rgb(0xf0736e),
            on_danger: Color32::WHITE,
            control: rgb(0x242a31),
            control_hover: rgb(0x2c333b),
            control_active: rgb(0x333b44),
            risk: [rgb(0x4fc94f), rgb(0xf5b83d), rgb(0xf78d88)],
            risk_bg: [rgb(0x253e2c), rgb(0x433b29), rgb(0x422e31)],
            shadow: Shadow {
                offset: egui::vec2(0.0, 6.0),
                blur: 24.0,
                spread: 0.0,
                color: Color32::from_black_alpha(120),
            },
        }
    }

    pub const fn light() -> Self {
        Self {
            page: rgb(0xeef2f6),
            panel: rgb(0xffffff),
            card: rgb(0xffffff),
            stripe: rgb(0xf6f8fa),
            header_bg: rgb(0xe9eef3),
            row_selected: rgb(0xe3ecf7),
            disabled_bg: rgb(0xeef1f4),
            disabled_ink: rgb(0x7b8494),
            line: rgb(0xdfe5ea),
            ink: rgb(0x1a1d21),
            secondary: rgb(0x4d545c),
            muted: rgb(0x667085),
            accent: rgb(0x1f5fae),
            accent_text: rgb(0x1a56a8),
            accent_soft: rgb(0xeaf2fb),
            on_accent: Color32::WHITE,
            danger: rgb(0xc62828),
            danger_text: rgb(0xb3261e),
            on_danger: Color32::WHITE,
            control: rgb(0xffffff),
            control_hover: rgb(0xf4f6f8),
            control_active: rgb(0xeaeef2),
            risk: [rgb(0x0b6b34), rgb(0x8a5200), rgb(0xb3261e)],
            risk_bg: [rgb(0xe8f5ec), rgb(0xfdf3e3), rgb(0xfdecea)],
            shadow: Shadow {
                offset: egui::vec2(0.0, 2.0),
                blur: 10.0,
                spread: 0.0,
                color: Color32::from_black_alpha(18),
            },
        }
    }
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette::dark()
    } else {
        Palette::light()
    }
}

/// 应用主题。egui 0.29 会优先跟随系统主题，必须显式设置 ThemePreference，
/// 否则系统是浅色时自定义的深色视觉会被覆盖。
pub fn apply(ctx: &egui::Context, dark: bool) {
    ctx.set_theme(if dark {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });
    ctx.set_visuals(build(palette(dark), dark));
}

fn build(p: Palette, dark: bool) -> Visuals {
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    v.override_text_color = Some(p.ink);
    v.panel_fill = p.panel;
    v.window_fill = p.card;
    v.faint_bg_color = p.stripe;
    v.extreme_bg_color = if dark { rgb(0x121417) } else { rgb(0xf8fafc) };
    v.code_bg_color = p.accent_soft;
    v.hyperlink_color = p.accent_text;
    v.warn_fg_color = p.risk[1];
    v.error_fg_color = p.danger_text;

    v.window_rounding = Rounding::same(10.0);
    v.menu_rounding = Rounding::same(8.0);
    v.window_shadow = p.shadow;
    v.popup_shadow = p.shadow;
    v.window_stroke = Stroke::new(1.0_f32, p.line);

    v.selection.bg_fill = p.accent;
    v.selection.stroke = Stroke::new(1.0_f32, p.on_accent);

    v.striped = true;
    v.slider_trailing_fill = true;

    // 不可交互的容器（Frame::group、卡片）走这一档。
    v.widgets.noninteractive.bg_fill = p.card;
    v.widgets.noninteractive.weak_bg_fill = p.card;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.line);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.ink);
    v.widgets.noninteractive.rounding = Rounding::same(8.0);
    v.widgets.noninteractive.expansion = 0.0;

    for (w, fill) in [
        (&mut v.widgets.inactive, p.control),
        (&mut v.widgets.hovered, p.control_hover),
        (&mut v.widgets.active, p.control_active),
        (&mut v.widgets.open, p.control_active),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0_f32, p.line);
        w.fg_stroke = Stroke::new(1.0_f32, p.ink);
        w.rounding = Rounding::same(6.0);
        w.expansion = 0.0;
    }
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.muted.gamma_multiply(0.55));
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent_text.gamma_multiply(0.6));
    // 轻微外扩是 egui 惯用的悬停反馈。
    v.widgets.hovered.expansion = 1.0;

    v
}

/// 在现有视觉风格上再覆盖一层排版与间距。
pub fn apply_typography(ctx: &egui::Context) {
    use egui::{FontFamily, FontId, TextStyle};
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::new(20.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 4.0);
        style.spacing.interact_size.y = 22.0;
        style.spacing.menu_margin = egui::Margin::same(6.0);
        style.spacing.scroll.floating = true;
        style.spacing.scroll.bar_width = 9.0;
        style.spacing.scroll.floating_width = 9.0;
        style.spacing.scroll.dormant_handle_opacity = 0.35;
        style.spacing.scroll.dormant_background_opacity = 0.0;
        style.visuals.menu_rounding = Rounding::same(8.0);
    });
}

/// 卡片式容器：填充 + 细边框 + 圆角。
pub fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::none()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.line))
        .rounding(Rounding::same(8.0))
        .inner_margin(egui::Margin::symmetric(12.0, 10.0))
}

/// 主操作按钮（白字 + 主色底）。
pub fn primary_button(p: &Palette, text: impl Into<String>, enabled: bool) -> egui::Button<'static> {
    let (fill, ink) = if enabled {
        (p.accent, p.on_accent)
    } else {
        (p.disabled_bg, p.disabled_ink)
    };
    egui::Button::new(egui::RichText::new(text.into()).color(ink))
        .fill(fill)
        .rounding(Rounding::same(6.0))
}

/// 危险操作按钮（白字 + 红色底）。
pub fn danger_button(p: &Palette, text: impl Into<String>, enabled: bool) -> egui::Button<'static> {
    let (fill, ink) = if enabled {
        (p.danger, p.on_danger)
    } else {
        (p.disabled_bg, p.disabled_ink)
    };
    egui::Button::new(egui::RichText::new(text.into()).color(ink))
        .fill(fill)
        .rounding(Rounding::same(6.0))
}

/// 风险等级徽章：色块 + 文字，颜色只做辅助编码。
pub fn risk_badge(ui: &mut egui::Ui, p: &Palette, risk: crate::core::Risk) {
    let i = match risk {
        crate::core::Risk::Low => 0,
        crate::core::Risk::Medium => 1,
        crate::core::Risk::High => 2,
    };
    egui::Frame::none()
        .fill(p.risk_bg[i])
        .rounding(Rounding::same(9.0))
        .inner_margin(egui::Margin::symmetric(7.0, 1.0))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(risk.label())
                    .color(p.risk[i])
                    .size(12.0)
                    .strong(),
            );
        });
}

/// 细比例条，用于「占比」这类单一量级的比较。
pub fn proportion_bar(ui: &mut egui::Ui, p: &Palette, frac: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 6.0), egui::Sense::hover());
    let r = Rounding::same(3.0);
    ui.painter().rect_filled(rect, r, p.stripe);
    let w = (rect.width() * frac.clamp(0.0, 1.0)).max(2.0);
    if frac > 0.0 {
        let mut fill = rect;
        fill.set_width(w);
        ui.painter().rect_filled(fill, r, p.accent_text);
    }
}
