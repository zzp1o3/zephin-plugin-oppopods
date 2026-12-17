//! 桌面右下角连接 / 低电量 Toast（按上游 OppoPodsManager ToastWindow + ToastManager 行为重写）：
//! 360px 宽，贴工作区右下角，从右侧滑入淡入 0.4s、停留后滑出淡出 0.4s；
//! 已连接显示耳机型号 + 左耳/充电盒/右耳三格电量与充电闪电；低电量/极低电量在电量卡上覆盖提示；
//! 断开显示设备名 + 「连接已断开」。无工具栏、无标题栏、不抢焦点。

use std::process::{Child, Command, Stdio};
use std::time::Instant;

use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Shape, Stroke};
use serde_json::Value;
use zephin_oppopods_ui::panel_ui::{paint_battery_ring, BatteryRingStyle};

use crate::protocol::BatteryLevel;

pub const WIDTH: f32 = 360.0;
pub const GAP: f32 = 4.0;
const ENTER_SECS: f32 = 0.4;
const EXIT_SECS: f32 = 0.4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Battery,
    Disconnected,
    LowBattery,
    CriticalBattery,
}

impl ToastKind {
    pub fn key(self) -> &'static str {
        match self {
            ToastKind::Battery => "battery",
            ToastKind::Disconnected => "disconnected",
            ToastKind::LowBattery => "low",
            ToastKind::CriticalBattery => "critical",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "disconnected" => ToastKind::Disconnected,
            "low" => ToastKind::LowBattery,
            "critical" => ToastKind::CriticalBattery,
            _ => ToastKind::Battery,
        }
    }

    /// 窗口逻辑高度（窗口即卡片，无透明外扩留白）。
    pub fn height(self) -> f32 {
        match self {
            ToastKind::Disconnected => 100.0,
            _ => 150.0,
        }
    }
}

pub struct ToastPayload {
    pub kind: ToastKind,
    pub title: String,
    pub duration_ms: u64,
    pub left: Option<BatteryLevel>,
    pub right: Option<BatteryLevel>,
    pub case: Option<BatteryLevel>,
}

fn encode_level(level: Option<BatteryLevel>) -> String {
    match level {
        Some(l) => format!("{}:{}", l.percent, if l.charging { 1 } else { 0 }),
        None => "-".to_string(),
    }
}

fn parse_level(s: &str) -> Option<BatteryLevel> {
    let (pct, chg) = s.split_once(':')?;
    let percent = pct.parse::<u8>().ok()?;
    Some(BatteryLevel {
        percent,
        charging: chg == "1",
    })
}

/// 由后台线程拉起独立 Toast 进程；`bottom_offset` 为其下方已存在的 Toast 总高度（逻辑像素）。
pub fn spawn(exe: &std::path::Path, payload: &ToastPayload, bottom_offset: f32) -> Option<Child> {
    if exe.as_os_str().is_empty() {
        return None;
    }
    let mut cmd = Command::new(exe);
    cmd.args([
        "--toast",
        payload.kind.key(),
        &payload.title,
        &payload.duration_ms.to_string(),
        &format!("{bottom_offset:.1}"),
        &encode_level(payload.left),
        &encode_level(payload.right),
        &encode_level(payload.case),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().ok()
}

struct ToastApp {
    kind: ToastKind,
    title: String,
    duration: f32,
    left: Option<BatteryLevel>,
    right: Option<BatteryLevel>,
    case: Option<BatteryLevel>,
    born: Instant,
    dark: bool,
    window_title: String,
    border_fixed: bool,
}

/// DWM 会给所有顶层窗口画 1px 高光边框（深色主题下呈灰白线），需要显式关掉。
#[cfg(windows)]
fn strip_window_border(title: &str) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
        DWMWA_WINDOW_CORNER_PREFERENCE,
    };
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())) else {
            return false;
        };
        let none = DWMWA_COLOR_NONE;
        let ok = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &none as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok();
        // 卡片圆角由自己绘制，关掉系统圆角避免方角处的高光
        let no_round = 1u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &no_round as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        ok
    }
}

#[cfg(not(windows))]
fn strip_window_border(_title: &str) -> bool {
    true
}

fn with_a(c: Color32, a: f32) -> Color32 {
    let a = (a.clamp(0.0, 1.0) * c.a() as f32).round() as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn cubic_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn cubic_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

fn paint_bolt(painter: &egui::Painter, rect: Rect, color: Color32) {
    let pts = [
        (0.55, 0.0),
        (0.02, 0.62),
        (0.40, 0.62),
        (0.28, 1.0),
        (0.98, 0.38),
        (0.58, 0.38),
        (0.76, 0.0),
    ];
    let points: Vec<Pos2> = pts
        .iter()
        .map(|(x, y)| {
            Pos2::new(
                rect.left() + x * rect.width(),
                rect.top() + y * rect.height(),
            )
        })
        .collect();
    painter.add(Shape::Path(egui::epaint::PathShape {
        points,
        closed: true,
        fill: color,
        stroke: Stroke::NONE.into(),
    }));
}

fn draw_battery_pill(
    painter: &egui::Painter,
    rect: Rect,
    label: &str,
    level: Option<BatteryLevel>,
    pill_bg: Color32,
    text: Color32,
    muted: Color32,
    green: Color32,
    red: Color32,
    accent: Color32,
    time: f64,
) {
    painter.rect_filled(rect, CornerRadius::same(10), pill_bg);
    let ring_r = (rect.height() * 0.30).clamp(20.0, 27.0);
    let ring_cy = rect.top() + 10.0 + ring_r;
    let center = Pos2::new(rect.center().x, ring_cy);
    let track = Color32::from_rgba_unmultiplied(
        muted.r(),
        muted.g(),
        muted.b(),
        (muted.a() as f32 * 0.35).round() as u8,
    );
    let style = BatteryRingStyle {
        track,
        accent,
        success: green,
        danger: red,
        text,
        muted,
    };
    let percent = level.map(|l| l.percent);
    let charging = level.map(|l| l.charging).unwrap_or(false);
    paint_battery_ring(painter, center, ring_r, percent, charging, &style, 1.0, time);
    let label_galley =
        painter.layout_no_wrap(label.to_string(), FontId::proportional(12.0), muted);
    painter.galley(
        Pos2::new(
            rect.center().x - label_galley.size().x * 0.5,
            ring_cy + ring_r + 5.0,
        ),
        label_galley,
        muted,
    );
}

impl eframe::App for ToastApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.border_fixed {
            self.border_fixed = strip_window_border(&self.window_title);
        }
        let elapsed = self.born.elapsed().as_secs_f32();
        let total = ENTER_SECS + self.duration + EXIT_SECS;
        if elapsed >= total {
            // 立即退出进程，避免透明窗口在动画结束后多留一帧才被销毁
            std::process::exit(0);
        }
        ctx.request_repaint();

        let dark = self.dark;
        let (card_base, _border_base, pill_base, text_base, muted_base) = if dark {
            (
                Color32::from_rgb(0x1C, 0x1C, 0x1E),
                Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 0x18),
                Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 0x1F),
                Color32::from_rgba_unmultiplied(0xF5, 0xFF, 0xFF, 0xF5),
                Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 0x99),
            )
        } else {
            (
                Color32::from_rgb(0xF5, 0xF5, 0xF5),
                Color32::from_rgba_unmultiplied(0, 0, 0, 0x15),
                Color32::from_rgba_unmultiplied(0, 0, 0, 0x0A),
                Color32::from_rgb(0x22, 0x22, 0x22),
                Color32::from_rgb(0x66, 0x66, 0x66),
            )
        };
        let green = Color32::from_rgb(0x4C, 0xD9, 0x64);
        let amber = Color32::from_rgb(0xFF, 0xB0, 0x20);
        let red = Color32::from_rgb(0xFF, 0x45, 0x3A);
        let crit_hint = if dark {
            Color32::from_rgb(0xFF, 0x80, 0x78)
        } else {
            Color32::from_rgb(0x99, 0x45, 0x3A)
        };
        let low_hint = if dark { muted_base } else { Color32::from_rgb(0x66, 0x66, 0x66) };
        let dis_text = if dark {
            Color32::from_rgb(0xFF, 0x80, 0x78)
        } else {
            Color32::from_rgb(0x99, 0x45, 0x3A)
        };

        // 入场/出场：整体透明度 + 卡片从右侧 28px 滑入/滑出
        let enter_t = cubic_out(elapsed / ENTER_SECS);
        let exit_t = cubic_out(((elapsed - ENTER_SECS - self.duration) / EXIT_SECS).clamp(0.0, 1.0));
        let alpha = (enter_t * (1.0 - exit_t)).clamp(0.0, 1.0);
        let slide = 28.0 * (1.0 - enter_t) + 28.0 * exit_t;

        // 窗口尺寸就等于卡片尺寸：不再外扩一圈透明留白，也不画投影，
        // 避免多个 Toast 堆叠时那层透明背景在收回时慢一拍。
        let full = ui.max_rect();
        let card = full.translate(egui::vec2(slide, 0.0));
        let radius = CornerRadius::same(14);
        // 点击弹窗 → 请求宿主打开 OPPO 耳机扩展的「控制面板」标签页，然后自行关闭。
        let hit = ui.interact(card, egui::Id::unique("oppo_toast_click"), egui::Sense::click());
        if hit.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if hit.clicked() {
            let _ = zephin_core::inbox::push("plugin_page", "com.zephin.oppopods/panel");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let painter = ui.painter_at(card.intersect(full));

        painter.rect_filled(card, radius, with_a(card_base, alpha));

        let text = with_a(text_base, alpha);
        let muted = with_a(muted_base, alpha);
        let pill_bg = with_a(pill_base, alpha);

        if self.kind == ToastKind::Disconnected {
            let title_galley =
                painter.layout_no_wrap(self.title.clone(), FontId::proportional(15.0), text);
            let dot = 8.0_f32;
            let row_w = dot + 8.0 + title_galley.size().x;
            let x0 = card.center().x - row_w / 2.0;
            let header_y = card.top() + 18.0;
            painter.circle_filled(
                Pos2::new(x0 + dot / 2.0, header_y + 10.0),
                4.0,
                with_a(red, alpha),
            );
            painter.galley(
                Pos2::new(x0 + dot + 8.0, header_y),
                title_galley,
                text,
            );
            let body_galley =
                painter.layout_no_wrap("连接已断开".to_string(), FontId::proportional(17.0), with_a(dis_text, alpha));
            painter.galley(
                Pos2::new(
                    card.center().x - body_galley.size().x / 2.0,
                    header_y + 20.0 + 8.0,
                ),
                body_galley,
                with_a(dis_text, alpha),
            );
        } else {
            // 标题：绿点 + 设备/型号名
            let title_galley =
                painter.layout_no_wrap(self.title.clone(), FontId::proportional(15.0), text);
            let dot = 8.0_f32;
            let row_w = dot + 8.0 + title_galley.size().x;
            let x0 = card.center().x - row_w / 2.0;
            let header_y = card.top() + 16.0;
            painter.circle_filled(
                Pos2::new(x0 + dot / 2.0, header_y + 10.0),
                4.0,
                with_a(green, alpha),
            );
            painter.galley(
                Pos2::new(x0 + dot + 8.0, header_y),
                title_galley,
                text,
            );

            // 三格电量：左耳 / 充电盒 / 右耳（与上游 XAML 列顺序一致）
            let pills_top = card.top() + 16.0 + 20.0 + 14.0;
            let pills_bottom = card.bottom() - 16.0;
            let inner_left = card.left() + 18.0;
            let inner_right = card.right() - 18.0;
            let gap = 8.0_f32;
            let pill_w = ((inner_right - inner_left) - gap * 2.0) / 3.0;
            let pill_h = (pills_bottom - pills_top).max(40.0);
            let entries = [
                ("左耳", self.left),
                ("充电盒", self.case),
                ("右耳", self.right),
            ];
            let accent = with_a(Color32::from_rgb(0x3A, 0x8D, 0xFF), alpha);
            for (i, (label, level)) in entries.iter().enumerate() {
                let rect = Rect::from_min_size(
                    Pos2::new(inner_left + i as f32 * (pill_w + gap), pills_top),
                    egui::vec2(pill_w, pill_h),
                );
                draw_battery_pill(
                    &painter,
                    rect,
                    label,
                    *level,
                    pill_bg,
                    text,
                    muted,
                    with_a(green, alpha),
                    with_a(red, alpha),
                    accent,
                    elapsed as f64,
                );
            }

            // 低电量 / 极低电量遮罩
            if matches!(self.kind, ToastKind::LowBattery | ToastKind::CriticalBattery) {
                let hold_ms = ((self.duration * 1000.0 - 1500.0).clamp(800.0, 2000.0)) as f32 / 1000.0;
                let hold_end = ENTER_SECS + hold_ms;
                let fade_end = hold_end + 0.5;
                let ov = if elapsed < hold_end {
                    1.0
                } else if elapsed < fade_end {
                    1.0 - cubic_in_out((elapsed - hold_end) / 0.5)
                } else {
                    0.0
                };
                if ov > 0.001 {
                    painter.rect_filled(card, radius, with_a(card_base, alpha * ov));
                    let (head_text, hint_text, color, hint_color) = if self.kind == ToastKind::LowBattery {
                        ("低电量", "建议尽快充电", amber, low_hint)
                    } else {
                        ("电量极低", "请立即充电", red, crit_hint)
                    };
                    let head_galley =
                        painter.layout_no_wrap(head_text.to_string(), FontId::proportional(23.0), with_a(color, alpha * ov));
                    let hint_galley =
                        painter.layout_no_wrap(hint_text.to_string(), FontId::proportional(13.0), with_a(hint_color, alpha * ov));
                    let bolt_sz = 18.0_f32;
                    let head_row_w = bolt_sz + 6.0 + head_galley.size().x;
                    let total_h = head_galley.size().y + 6.0 + hint_galley.size().y;
                    let top = card.center().y - total_h / 2.0;
                    let hx = card.center().x - head_row_w / 2.0;
                    paint_bolt(
                        &painter,
                        Rect::from_min_size(
                            Pos2::new(hx, top + (head_galley.size().y - bolt_sz) / 2.0),
                            egui::vec2(bolt_sz, bolt_sz),
                        ),
                        with_a(color, alpha * ov),
                    );
                    painter.galley(
                        Pos2::new(hx + bolt_sz + 6.0, top),
                        head_galley.clone(),
                        with_a(color, alpha * ov),
                    );
                    painter.galley(
                        Pos2::new(card.center().x - hint_galley.size().x / 2.0, top + head_galley.size().y + 6.0),
                        hint_galley,
                        with_a(hint_color, alpha * ov),
                    );
                }
            }
        }

        // 不绘制描边：深色/浅色主题下都会呈现明显白边，上游 Toast 亦无边框
    }
}

pub fn run_toast(args: &[String]) -> i32 {
    let kind = ToastKind::parse(args.first().map(String::as_str).unwrap_or("battery"));
    let title = args.get(1).cloned().unwrap_or_else(|| "OPPO 耳机".into());
    let duration_ms: u64 = args
        .get(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(5000)
        .clamp(1000, 15000);
    let bottom_offset: f32 = args
        .get(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let left = args.get(4).and_then(|s| parse_level(s));
    let right = args.get(5).and_then(|s| parse_level(s));
    let case = args.get(6).and_then(|s| parse_level(s));
    let height = kind.height();
    let (wx, wy, ww, wh, scale) = zephin_core::win::monitor_work_area_at_point(0, 0);
    let scale = if scale > 0.1 { scale } else { 1.0 };
    let pos = Pos2::new(
        wx as f32 / scale + ww as f32 / scale - WIDTH,
        wy as f32 / scale + wh as f32 / scale - height - bottom_offset,
    );
    // 每个 Toast 进程标题唯一，便于首帧精确定位自己的 HWND 去掉 DWM 边框
    let window_title = format!("OPPO 耳机通知-{}", std::process::id());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(window_title.clone())
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false)
            .with_position(pos)
            .with_inner_size([WIDTH, height])
            .with_active(false),
        ..Default::default()
    };
    let dark = zephin_ui::theme::system_prefers_dark();
    let app = ToastApp {
        kind,
        title,
        duration: duration_ms as f32 / 1000.0,
        left,
        right,
        case,
        born: Instant::now(),
        dark,
        window_title: window_title.clone(),
        border_fixed: false,
    };
    match eframe::run_native(
        &window_title,
        options,
        Box::new(move |cc| {
            zephin_ui::theme::apply_theme(&cc.egui_ctx, dark);
            zephin_ui::theme::install_fonts(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    ) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[allow(dead_code)]
fn _serde_value_unused(_: Option<Value>) {}
