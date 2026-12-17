//! OPPO 耳机控制面板的纯 UI 渲染（宿主内嵌标签页与独立预览窗口共用）。

use eframe::egui::{
    self, Color32, FontId, Pos2, Rect, RichText, Sense, Shape, Stroke,
};
use serde_json::{json, Value};
use zephin_ui::theme::palette;
use zephin_ui::widgets::{card, ink_switch, section_label, tilt_slider, SoftButton};

#[derive(Clone, Copy)]
pub struct BatteryRingStyle {
    pub track: Color32,
    pub accent: Color32,
    pub success: Color32,
    pub danger: Color32,
    pub text: Color32,
    pub muted: Color32,
}

fn alpha_color(c: Color32, a: f32) -> Color32 {
    let a = (a.clamp(0.0, 1.0) * c.a() as f32).round() as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// 平滑闪电图标（圆润填充）。
pub fn paint_smooth_bolt(painter: &egui::Painter, rect: Rect, color: Color32) {
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }
    let pts = [
        (0.58, 0.02),
        (0.06, 0.60),
        (0.42, 0.60),
        (0.30, 0.98),
        (0.96, 0.38),
        (0.58, 0.38),
        (0.78, 0.02),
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
        stroke: Stroke::new(1.0, color).into(),
    }));
}

/// 圆环电量指示：外圈显示电量百分比弧线，中心放数值；充电时圆环绿色脉冲，
/// 数值右侧附带平滑闪电图标。
pub fn paint_battery_ring(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    percent: Option<u8>,
    charging: bool,
    style: &BatteryRingStyle,
    alpha: f32,
    time: f64,
) {
    let thickness = (radius * 0.20).clamp(3.0, 7.5);
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(thickness, alpha_color(style.track, alpha)),
    );
    if let Some(pct) = percent {
        let frac = (pct as f32 / 100.0).clamp(0.0, 1.0);
        let arc_color = if charging {
            style.success
        } else if pct <= 20 {
            style.danger
        } else {
            style.accent
        };
        if charging {
            let pulse = (0.5 + 0.5 * (time * 4.0).sin()) as f32;
            painter.circle_stroke(
                center,
                radius,
                Stroke::new(
                    thickness + 2.0,
                    alpha_color(style.success, alpha * (0.16 + 0.24 * pulse)),
                ),
            );
        }
        if frac > 0.0001 {
            if frac >= 0.999 {
                painter.circle_stroke(
                    center,
                    radius,
                    Stroke::new(thickness, alpha_color(arc_color, alpha)),
                );
            } else {
                let start = -std::f32::consts::FRAC_PI_2;
                let sweep = frac * std::f32::consts::TAU;
                let steps = ((sweep / 0.12).ceil() as usize).max(4);
                let mut pts = Vec::with_capacity(steps + 1);
                for i in 0..=steps {
                    let a = start + sweep * (i as f32 / steps as f32);
                    pts.push(Pos2::new(
                        center.x + radius * a.cos(),
                        center.y + radius * a.sin(),
                    ));
                }
                let color = alpha_color(arc_color, alpha);
                let stroke = Stroke::new(thickness, color);
                painter.add(Shape::line(pts.clone(), stroke));
                if let Some(first) = pts.first() {
                    painter.circle_filled(*first, thickness * 0.5, color);
                }
                if let Some(last) = pts.last() {
                    painter.circle_filled(*last, thickness * 0.5, color);
                }
            }
        }
        // 中心数值 +（充电时）平滑闪电
        let max_w = radius * 1.55;
        let mut font_size = (radius * 0.46).clamp(10.0, 21.0);
        let mut galley = painter.layout_no_wrap(
            format!("{pct}%"),
            FontId::proportional(font_size),
            alpha_color(style.text, alpha),
        );
        while galley.size().x > max_w && font_size > 8.0 {
            font_size -= 0.5;
            galley = painter.layout_no_wrap(
                format!("{pct}%"),
                FontId::proportional(font_size),
                alpha_color(style.text, alpha),
            );
        }
        let bolt_sz = if charging {
            (font_size * 0.82).clamp(8.0, 15.0)
        } else {
            0.0
        };
        let gap = if charging { 2.0 } else { 0.0 };
        let total_w = galley.size().x + gap + bolt_sz;
        let left = center.x - total_w * 0.5;
        let top = center.y - galley.size().y * 0.5;
        painter.galley(Pos2::new(left, top), galley.clone(), style.text);
        if charging {
            let bolt_rect = Rect::from_min_size(
                Pos2::new(left + galley.size().x + gap, center.y - bolt_sz * 0.5),
                egui::vec2(bolt_sz, bolt_sz),
            );
            paint_smooth_bolt(painter, bolt_rect, alpha_color(style.success, alpha));
        }
    } else {
        let galley = painter.layout_no_wrap(
            "--".to_string(),
            FontId::proportional((radius * 0.42).clamp(10.0, 18.0)),
            alpha_color(style.muted, alpha),
        );
        painter.galley(
            Pos2::new(
                center.x - galley.size().x * 0.5,
                center.y - galley.size().y * 0.5,
            ),
            galley.clone(),
            alpha_color(style.muted, alpha),
        );
    }
}

fn chip_sized(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    enabled: bool,
    min_width: f32,
    height: f32,
) -> egui::Response {
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);
    let base_fill = if dark {
        Color32::from_rgb(46, 49, 60)
    } else {
        Color32::from_rgb(230, 236, 246)
    };
    let text = if selected {
        RichText::new(label).color(pal.on_accent)
    } else {
        RichText::new(label)
    };
    let mut button = SoftButton::new(text)
        .small()
        .min_size(egui::vec2(min_width, height))
        .corner_radius(8)
        .fill(if selected { pal.accent } else { base_fill });
    if selected {
        button = button.stroke(Stroke::new(1.0, pal.accent));
    }
    ui.add_enabled(enabled, button)
}

#[derive(Clone, Debug)]
pub struct EqEditor {
    id: u8,
    name: String,
    frequencies: Vec<u16>,
    gains: Vec<f32>,
    min_gain: f32,
    max_gain: f32,
    existing: bool,
    source_name: String,
}

fn chip(ui: &mut egui::Ui, label: &str, selected: bool, enabled: bool) -> egui::Response {
    chip_sized(ui, label, selected, enabled, 0.0, 30.0)
}

fn wear_text(key: &str) -> &'static str {
    match key {
        "worn" => "佩戴",
        "removed" => "摘下",
        "in_case" => "入盒",
        "disconnected" => "已断连",
        _ => "未知",
    }
}

fn valid_eq_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 24
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ('\u{4e00}'..='\u{9fa5}').contains(&c))
}


struct Renderer<'a> {
    editing_eq: &'a mut Option<EqEditor>,
}

impl<'a> Renderer<'a> {
    fn draw_header(
        &mut self,
        ui: &mut egui::Ui,
        state: &Value,
        dark: &bool,
        pal: &zephin_ui::theme::Palette,
        actions: &mut Vec<(String, Value)>,
    ) {
        let connected = state["connected"].as_bool().unwrap_or(false);
        let connecting = state["connecting"].as_bool().unwrap_or(false);
        let device_name = state["device_name"].as_str().unwrap_or("");
        let title = if connected && !device_name.is_empty() {
            device_name.to_string()
        } else {
            "OPPO 耳机".to_string()
        };
        let status_text = state["status_text"].as_str().unwrap_or("");
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(title).size(21.0).strong().color(pal.text));
                ui.horizontal(|ui| {
                    let dot_color = if connected {
                        pal.success
                    } else if connecting {
                        pal.accent
                    } else {
                        pal.muted
                    };
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 4.0, dot_color);
                    ui.label(RichText::new(status_text).small().color(pal.muted));
                });
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if connected {
                    if ui.add(SoftButton::new("断开").small()).clicked() {
                        actions.push(("disconnect".into(), Value::Null));
                    }
                } else {
                    if ui.add(SoftButton::new("刷新").small()).clicked() {
                        actions.push(("refresh".into(), Value::Null));
                    }
                }
            });
        });

        // 设备选择
        let devices = state["devices"].as_array().cloned().unwrap_or_default();
        let active = state["active_address"].as_str().unwrap_or("");
        if !devices.is_empty() || connected {
            let current_label = devices
                .iter()
                .find(|d| d["address"].as_str() == Some(active))
                .and_then(|d| d["name"].as_str())
                .map(str::to_string)
                .or_else(|| {
                    if connected && !device_name.is_empty() {
                        Some(device_name.to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "选择设备".to_string());
            ui.horizontal(|ui| {
                ui.label(RichText::new("设备").small().color(pal.muted));
                egui::ComboBox::from_id_salt("oppo_device_select")
                    .selected_text(current_label)
                    .width(ui.available_width() - 12.0)
                    .show_ui(ui, |ui| {
                        for dev in &devices {
                            let address = dev["address"].as_str().unwrap_or("");
                            let name = dev["name"].as_str().unwrap_or(address);
                            let selected = address == active;
                            let label = if dev["address"].as_str() == Some(active) && connected {
                                format!("{name}（已连接）")
                            } else if dev["connected"].as_bool().unwrap_or(false) {
                                format!("{name}（已连接）")
                            } else {
                                format!("{name}（已配对）")
                            };
                            if ui.selectable_label(selected, label).clicked() && !selected {
                                actions.push(("connect".into(), json!({ "address": address })));
                            }
                        }
                    });
            });
        }
        let _ = dark;
    }

    fn draw_disconnected(
        &mut self,
        ui: &mut egui::Ui,
        state: &Value,
        dark: &bool,
        pal: &zephin_ui::theme::Palette,
        actions: &mut Vec<(String, Value)>,
    ) {
        card(ui, |ui| {
            section_label(ui, "状态");
            let members = state["devices"].as_array().map(|a| a.len()).unwrap_or(0);
            ui.label(
                RichText::new(if members == 0 {
                    "请先将耳机与电脑通过蓝牙配对，插件会自动识别已配对的 OPPO / OnePlus / realme 耳机。"
                } else {
                    "已发现配对设备，可在上方设备列表中选择连接（未连接设备会主动建立 RFCOMM 通道）。"
                })
                .color(pal.muted),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add(SoftButton::new("重新检测").small()).clicked() {
                    actions.push(("refresh".into(), Value::Null));
                }
            });
        });
        let _ = (dark, actions);
    }

    fn draw_battery(
        &mut self,
        ui: &mut egui::Ui,
        state: &Value,
        dark: &bool,
        pal: &zephin_ui::theme::Palette,
    ) {
        card(ui, |ui| {
            section_label(ui, "电量");
            let battery = &state["battery"];
            let parts = [
                ("左耳", &battery["left"]),
                ("右耳", &battery["right"]),
                ("充电盒", &battery["case"]),
            ];
            let style = BatteryRingStyle {
                track: pal.border,
                accent: pal.accent,
                success: pal.success,
                danger: pal.danger,
                text: pal.text,
                muted: pal.muted,
            };
            let time = ui.input(|i| i.time);
            let mut any_charging = false;
            ui.columns(3, |cols| {
                for (i, (label, level)) in parts.iter().enumerate() {
                    let col = &mut cols[i];
                    let percent = level["percent"].as_u64().map(|v| v as u8);
                    let charging = level["charging"].as_bool().unwrap_or(false);
                    if charging {
                        any_charging = true;
                    }
                    col.vertical_centered(|ui| {
                        ui.label(RichText::new(*label).small().color(pal.muted));
                        ui.add_space(2.0);
                        let ring_sz = (ui.available_width() - 12.0).clamp(68.0, 96.0);
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(ring_sz, ring_sz),
                            Sense::hover(),
                        );
                        let radius = ring_sz * 0.5 - 6.0;
                        paint_battery_ring(
                            ui.painter(),
                            rect.center(),
                            radius,
                            percent,
                            charging,
                            &style,
                            1.0,
                            time,
                        );
                        ui.add_space(4.0);
                        if percent.is_none() {
                            ui.label(RichText::new("不在位").small().color(pal.muted));
                        } else {
                            ui.label(RichText::new(" ").small());
                        }
                    });
                }
            });
            if any_charging {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(80));
            }
            let wear = &state["wear"];
            let left_wear = wear["left"].as_str().unwrap_or("unknown");
            let right_wear = wear["right"].as_str().unwrap_or("unknown");
            ui.add_space(4.0);
            ui.separator();
            let identity = &state["identity"];
            let model = identity["model_name"].as_str().unwrap_or("");
            let known = identity["known_model"].as_bool().unwrap_or(false);
            let firmware = identity["firmware"].as_str().unwrap_or("");
            let codec = identity["codec"].as_str().unwrap_or("");
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "佩戴：左耳 {} · 右耳 {}",
                        wear_text(left_wear),
                        wear_text(right_wear)
                    ))
                    .small()
                    .color(pal.muted),
                );
            });
            let mut meta: Vec<String> = Vec::new();
            if !model.is_empty() {
                meta.push(if known {
                    model.to_string()
                } else {
                    format!("{model}（未识别型号）")
                });
            }
            if !firmware.is_empty() {
                meta.push(format!("固件 {firmware}"));
            }
            if !codec.is_empty() {
                meta.push(format!("编码 {codec}"));
            }
            if !meta.is_empty() {
                ui.label(RichText::new(meta.join(" · ")).small().color(pal.muted));
            }
        });
        let _ = dark;
    }

    fn draw_noise(
        &mut self,
        ui: &mut egui::Ui,
        state: &Value,
        _dark: &bool,
        pal: &zephin_ui::theme::Palette,
        actions: &mut Vec<(String, Value)>,
    ) {
        let options = state["noise_options"].as_array().cloned().unwrap_or_default();
        if options.is_empty() {
            return;
        }
        let current_mode = state["noise"]["mode"].as_str().unwrap_or("Unknown");
        let current_label = state["noise"]["mode_label"].as_str().unwrap_or("");
        let smart_level = state["noise"]["smart_level"].as_str().unwrap_or("");
        let smart_label = state["noise"]["smart_level_label"].as_str().unwrap_or("");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_label(ui, "降噪控制");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let text = if !smart_label.is_empty() && smart_level == current_mode {
                        format!("{current_label} · {smart_label}")
                    } else if !smart_level.is_empty() {
                        format!("{current_label} · {smart_label}")
                    } else {
                        current_label.to_string()
                    };
                    ui.label(RichText::new(text).small().color(pal.muted));
                });
            });
            let key_eq = |a: &str, b: &str| !a.is_empty() && a == b;
            // 模式行：等宽均匀分布
            let mode_count = options.len().max(1);
            let gap = 8.0_f32;
            let mode_w = ((ui.available_width() - gap * (mode_count as f32 - 1.0))
                / mode_count as f32)
                .max(72.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for opt in &options {
                    let key = opt["key"].as_str().unwrap_or("");
                    let label = opt["label"].as_str().unwrap_or(key);
                    let idx = opt["protocol_index"].as_u64().unwrap_or(0) as u8;
                    let children = opt["children"].as_array().cloned().unwrap_or_default();
                    let selected = if children.is_empty() {
                        key_eq(current_mode, key)
                    } else {
                        key_eq(current_mode, key)
                            || key_eq(smart_level, key)
                            || children.iter().any(|c| {
                                let ck = c["key"].as_str().unwrap_or("");
                                key_eq(current_mode, ck) || key_eq(smart_level, ck)
                            })
                    };
                    if chip_sized(ui, label, selected, true, mode_w, 34.0).clicked() {
                        let send_idx = if children.is_empty() {
                            idx
                        } else {
                            children
                                .first()
                                .and_then(|c| c["protocol_index"].as_u64())
                                .map(|v| v as u8)
                                .unwrap_or(idx)
                        };
                        actions.push(("set_noise".into(), json!({ "protocol_index": send_idx })));
                    }
                }
            });
            // 当前激活分组的子模式
            for opt in &options {
                let children = opt["children"].as_array().cloned().unwrap_or_default();
                if children.is_empty() {
                    continue;
                }
                let key = opt["key"].as_str().unwrap_or("");
                let active = key_eq(current_mode, key)
                    || key_eq(smart_level, key)
                    || children.iter().any(|c| {
                        let ck = c["key"].as_str().unwrap_or("");
                        key_eq(current_mode, ck) || key_eq(smart_level, ck)
                    });
                if !active {
                    continue;
                }
                // 档位行：左侧标签固定宽度，右侧子模式按钮等宽均匀分布
                let label_w = 68.0_f32;
                let gap = 8.0_f32;
                let child_count = children.len().max(1) as f32;
                let remaining = (ui.available_width() - label_w - gap).max(80.0);
                let child_w = ((remaining - gap * (child_count - 1.0)) / child_count).max(56.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    ui.add_sized(
                        [label_w, 32.0],
                        egui::Label::new(
                            RichText::new(format!("{}档位", opt["label"].as_str().unwrap_or("")))
                                .small()
                                .color(pal.muted),
                        ),
                    );
                    for child in &children {
                        let ck = child["key"].as_str().unwrap_or("");
                        let cl = child["label"].as_str().unwrap_or(ck);
                        let cidx = child["protocol_index"].as_u64().unwrap_or(0) as u8;
                        let c_selected = key_eq(smart_level, ck)
                            || (smart_level.is_empty() && key_eq(current_mode, ck));
                        if chip_sized(ui, cl, c_selected, true, child_w, 32.0).clicked() {
                            actions.push((
                                "set_noise".into(),
                                json!({ "protocol_index": cidx }),
                            ));
                        }
                    }
                });
                break;
            }
        });
    }

    fn draw_spatial(
        &mut self,
        ui: &mut egui::Ui,
        state: &Value,
        _dark: &bool,
        pal: &zephin_ui::theme::Palette,
        actions: &mut Vec<(String, Value)>,
    ) {
        if !state["spatial"]["supported"].as_bool().unwrap_or(false) {
            return;
        }
        let mode = state["spatial"]["mode"].as_str().unwrap_or("unknown");
        card(ui, |ui| {
            section_label(ui, "空间音频");
            ui.horizontal_wrapped(|ui| {
                for (key, label) in [
                    ("off", "关闭"),
                    ("fixed", "固定"),
                    ("head_tracking", "头部跟踪"),
                ] {
                    if chip(ui, label, mode == key, true).clicked() && mode != key {
                        actions.push(("set_spatial".into(), json!({ "mode": key })));
                    }
                }
            });
            let _ = pal;
        });
    }

    fn draw_controls(
        &mut self,
        ui: &mut egui::Ui,
        state: &Value,
        _dark: &bool,
        pal: &zephin_ui::theme::Palette,
        actions: &mut Vec<(String, Value)>,
    ) {
        let controls = state["controls"].as_array().cloned().unwrap_or_default();
        if controls.is_empty() {
            return;
        }
        card(ui, |ui| {
            section_label(ui, "功能");
            for ctrl in &controls {
                let key = ctrl["key"].as_str().unwrap_or("");
                let label = ctrl["label"].as_str().unwrap_or(key);
                let kind = ctrl["kind"].as_str().unwrap_or("switch");
                let enabled = ctrl["enabled"].as_bool().unwrap_or(true);
                let mut value = ctrl["value"].as_bool().unwrap_or(false);
                if kind == "action" {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(label).color(pal.text));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    enabled,
                                    SoftButton::new(if value { "停止" } else { "开始" }).small(),
                                )
                                .clicked()
                            {
                                actions.push((
                                    "toggle_find".into(),
                                    json!({ "enabled": !value }),
                                ));
                            }
                        });
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(label)
                                .color(if enabled { pal.text } else { pal.muted }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let changed = ui
                                .add_enabled_ui(enabled, |ui| {
                                    ink_switch(ui, ("oppo_ctrl", key), &mut value, 30.0)
                                        .clicked()
                                })
                                .inner;
                            if changed {
                                actions.push((
                                    "set_feature".into(),
                                    json!({ "key": key, "enabled": value }),
                                ));
                            }
                        });
                    });
                }
                ui.add_space(2.0);
            }
        });
    }

    fn draw_eq(
        &mut self,
        ui: &mut egui::Ui,
        state: &Value,
        _dark: &bool,
        pal: &zephin_ui::theme::Palette,
        actions: &mut Vec<(String, Value)>,
    ) {
        let eq = &state["eq"];
        let supported = eq["supported"].as_bool().unwrap_or(false);
        let custom_supported = eq["custom_supported"].as_bool().unwrap_or(false);
        if !supported && !custom_supported {
            return;
        }
        let blocked = eq["blocks_equalizer"].as_bool().unwrap_or(false);
        let preset_id = eq["preset_id"].as_u64().map(|v| v as u8);
        let presets = eq["presets"].as_array().cloned().unwrap_or_default();
        let entries = eq["entries"].as_array().cloned().unwrap_or_default();
        let frequencies: Vec<u16> = eq["frequencies"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_u64)
                    .map(|v| v as u16)
                    .collect()
            })
            .unwrap_or_default();
        let min_gain = eq["min_gain"].as_f64().unwrap_or(-6.0) as f32;
        let max_gain = eq["max_gain"].as_f64().unwrap_or(6.0) as f32;
        let max_presets = eq["max_presets"].as_u64().unwrap_or(0) as usize;
        card(ui, |ui| {
            section_label(ui, "均衡器");
            if blocked {
                ui.label(
                    RichText::new("游戏音效开启时不可调节均衡器")
                        .small()
                        .color(pal.muted),
                );
            }
            if supported && !presets.is_empty() {
                ui.label(RichText::new("内置预设").small().color(pal.muted));
                ui.horizontal_wrapped(|ui| {
                    for preset in &presets {
                        let id = preset["id"].as_u64().unwrap_or(0) as u8;
                        let name = preset["name"].as_str().unwrap_or("");
                        let selected = preset_id == Some(id);
                        if chip(ui, name, selected, !blocked).clicked() && !selected {
                            actions.push(("set_eq".into(), json!({ "preset_id": id })));
                        }
                    }
                });
            }
            if custom_supported {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("自定义预设").small().color(pal.muted));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can_new = max_presets == 0 || entries.len() < max_presets;
                        if ui
                            .add_enabled(
                                can_new && !blocked,
                                SoftButton::new("新建").small(),
                            )
                            .clicked()
                        {
                            *self.editing_eq = Some(EqEditor {
                                id: 0,
                                name: "自定义 EQ".to_string(),
                                frequencies: frequencies.clone(),
                                gains: vec![0.0; frequencies.len()],
                                min_gain,
                                max_gain,
                                existing: false,
                                source_name: String::new(),
                            });
                        }
                    });
                });
                if !entries.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for entry in &entries {
                            let id = entry["id"].as_u64().unwrap_or(0) as u8;
                            let name = entry["name"].as_str().unwrap_or("");
                            let selected = preset_id == Some(id)
                                || entry["selected"].as_bool().unwrap_or(false);
                            if chip(ui, name, selected, !blocked).clicked() {
                                actions.push(("set_eq".into(), json!({ "preset_id": id })));
                                let entry_freqs: Vec<u16> = entry["frequencies"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(Value::as_u64)
                                            .map(|v| v as u16)
                                            .collect()
                                    })
                                    .unwrap_or_else(|| frequencies.clone());
                                let entry_gains: Vec<f32> = entry["gains"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(Value::as_i64)
                                            .map(|v| v as f32)
                                            .collect()
                                    })
                                    .unwrap_or_else(|| vec![0.0; entry_freqs.len()]);
                                *self.editing_eq = Some(EqEditor {
                                    id,
                                    name: name.to_string(),
                                    frequencies: entry_freqs,
                                    gains: entry_gains,
                                    min_gain: entry["min_gain"].as_f64().unwrap_or(-6.0) as f32,
                                    max_gain: entry["max_gain"].as_f64().unwrap_or(6.0) as f32,
                                    existing: true,
                                    source_name: name.to_string(),
                                });
                            }
                        }
                    });
                }
                let mut clear_editor = false;
                if let Some(editor) = self.editing_eq.as_mut() {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.label(
                        RichText::new(if editor.existing {
                            "编辑自定义预设"
                        } else {
                            "新建自定义预设"
                        })
                        .small()
                        .color(pal.muted),
                    );
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("名称").color(pal.text));
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.name)
                                .desired_width(180.0)
                                .char_limit(24)
                                .hint_text("中文 / 英文 / 数字"),
                        );
                    });
                    let valid_name = valid_eq_name(&editor.name);
                    if !valid_name {
                        ui.label(
                            RichText::new("名称仅支持中文、英文和数字，且不能为空")
                                .small()
                                .color(pal.danger),
                        );
                    }
                    for (idx, freq) in editor.frequencies.iter().enumerate() {
                        if idx >= editor.gains.len() {
                            editor.gains.push(0.0);
                        }
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                egui::vec2(64.0, 0.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!("{freq} Hz"))
                                            .small()
                                            .color(pal.muted),
                                    );
                                },
                            );
                            let mut gain = editor.gains[idx];
                            let range = editor.min_gain..=editor.max_gain;
                            let changed = tilt_slider(
                                ui,
                                ("oppo_eq_gain", idx),
                                &mut gain,
                                range,
                                1.0,
                                230.0,
                                " dB",
                            );
                            if changed {
                                editor.gains[idx] = gain.round();
                            }
                        });
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let save_enabled = valid_name && !blocked;
                        if ui
                            .add_enabled(save_enabled, SoftButton::primary("保存").small())
                            .clicked()
                        {
                            let gains: Vec<i64> = editor
                                .gains
                                .iter()
                                .map(|g| g.round() as i64)
                                .collect();
                            actions.push((
                                "save_custom_eq".into(),
                                json!({
                                    "id": editor.id,
                                    "name": editor.name.trim(),
                                    "frequencies": editor.frequencies,
                                    "gains": gains,
                                }),
                            ));
                            clear_editor = true;
                        }
                        let can_delete = editor.existing && !blocked;
                        if ui
                            .add_enabled(can_delete, SoftButton::danger("删除").small())
                            .clicked()
                        {
                            let gains: Vec<i64> = editor
                                .gains
                                .iter()
                                .map(|g| g.round() as i64)
                                .collect();
                            actions.push((
                                "delete_custom_eq".into(),
                                json!({
                                    "id": editor.id,
                                    "name": if editor.source_name.is_empty() {
                                        editor.name.trim()
                                    } else {
                                        editor.source_name.as_str()
                                    },
                                    "frequencies": editor.frequencies,
                                    "gains": gains,
                                }),
                            ));
                            clear_editor = true;
                        }
                        if ui.add(SoftButton::new("取消").small()).clicked() {
                            clear_editor = true;
                        }
                    });
                }
                if clear_editor {
                    *self.editing_eq = None;
                }
            }
        });
    }

    fn draw_multi(
        &mut self,
        ui: &mut egui::Ui,
        state: &Value,
        _dark: &bool,
        pal: &zephin_ui::theme::Palette,
        actions: &mut Vec<(String, Value)>,
    ) {
        let multi = &state["multi"];
        if !multi["supported"].as_bool().unwrap_or(false) {
            return;
        }
        let can_operate = multi["can_operate"].as_bool().unwrap_or(false);
        let devices = multi["devices"].as_array().cloned().unwrap_or_default();
        let automatic = multi["automatic"].as_bool().unwrap_or(true);
        let priority = multi["priority_address"].as_str().unwrap_or("");
        card(ui, |ui| {
            section_label(ui, "多设备连接");
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if automatic {
                        "优先策略：自动选择"
                    } else {
                        "优先策略：指定优先设备"
                    })
                    .small()
                    .color(pal.muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if can_operate
                        && chip(ui, "自动选择", automatic, true).clicked()
                        && !automatic
                    {
                        actions.push(("multi_op".into(), json!({ "op": "automatic" })));
                    }
                });
            });
            if devices.is_empty() {
                ui.label(RichText::new("暂无其他设备").small().color(pal.muted));
            }
            for dev in &devices {
                let address = dev["address"].as_str().unwrap_or("");
                let name = dev["name"].as_str().unwrap_or("");
                let display = if name.is_empty() {
                    format!("设备 {}", address)
                } else {
                    name.to_string()
                };
                let state_conn = dev["connection_state"].as_u64().unwrap_or(0);
                let is_current = dev["is_current"].as_bool().unwrap_or(false);
                let audio_active = dev["is_audio_active"].as_bool().unwrap_or(false);
                let is_priority = dev["is_audio_priority"].as_bool().unwrap_or(false);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        let mut tags: Vec<&str> = Vec::new();
                        if is_current {
                            tags.push("当前");
                        }
                        if audio_active {
                            tags.push("音频");
                        }
                        if is_priority || priority == address {
                            tags.push("优先");
                        }
                        let text = if tags.is_empty() {
                            display.clone()
                        } else {
                            format!("{display} · {}", tags.join(" / "))
                        };
                        ui.label(RichText::new(text).color(pal.text));
                        ui.label(RichText::new(address).small().color(pal.muted));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !can_operate {
                            return;
                        }
                        if priority != address {
                            if ui.add(SoftButton::new("设为优先").small()).clicked() {
                                actions.push((
                                    "multi_op".into(),
                                    json!({ "op": "priority", "address": address }),
                                ));
                            }
                        }
                        let connected_dev = state_conn == 2;
                        if ui
                            .add(SoftButton::new(if connected_dev {
                                "断开"
                            } else {
                                "连接"
                            })
                            .small())
                            .clicked()
                        {
                            actions.push((
                                "multi_op".into(),
                                json!({
                                    "op": if connected_dev { "disconnect" } else { "connect" },
                                    "address": address,
                                }),
                            ));
                        }
                    });
                });
                ui.separator();
            }
        });
    }

    fn draw_logs(&mut self, ui: &mut egui::Ui, state: &Value, pal: &zephin_ui::theme::Palette) {
        let logs = state["logs"].as_array().cloned().unwrap_or_default();
        if logs.is_empty() {
            return;
        }
        card(ui, |ui| {
            egui::CollapsingHeader::new(format!("运行日志（{}）", logs.len()))
                .id_salt("oppo_logs")
                .default_open(false)
                .show(ui, |ui| {
                    for line in logs.iter().rev().take(24).rev() {
                        if let Some(text) = line.as_str() {
                            ui.label(
                                RichText::new(text)
                                    .small()
                                    .monospace()
                                    .color(pal.muted),
                            );
                        }
                    }
                });
        });
    }
}

/// 直接在当前 `ui` 中绘制面板卡片（不创建独立窗口/滚动区域，供宿主标签页嵌入）。
/// 返回时把用户操作以 `(cmd, args)` 形式追加到 `actions`。
pub fn draw_inline(
    ui: &mut egui::Ui,
    state: &Value,
    editing_eq: &mut Option<EqEditor>,
    actions: &mut Vec<(String, Value)>,
) {
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);
    let mut r = Renderer { editing_eq };
    ui.spacing_mut().item_spacing.y = 10.0;
    r.draw_header(ui, state, &dark, &pal, actions);
    let connected = state["connected"].as_bool().unwrap_or(false);
    if connected {
        r.draw_battery(ui, state, &dark, &pal);
        r.draw_noise(ui, state, &dark, &pal, actions);
        r.draw_spatial(ui, state, &dark, &pal, actions);
        r.draw_controls(ui, state, &dark, &pal, actions);
        r.draw_eq(ui, state, &dark, &pal, actions);
        r.draw_multi(ui, state, &dark, &pal, actions);
    } else {
        r.draw_disconnected(ui, state, &dark, &pal, actions);
    }
    r.draw_logs(ui, state, &pal);
    ui.add_space(8.0);
}
