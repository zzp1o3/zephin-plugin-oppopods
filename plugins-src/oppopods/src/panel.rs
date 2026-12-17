//! OPPO 耳机控制面板独立预览窗口（`--panel --port N`）；宿主内嵌标签页共用
//! `zephin_oppopods_ui::panel_ui::draw_inline` 绘制。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zephin_oppopods_ui::panel_ui::{draw_inline, EqEditor};
use zephin_ui::theme::{install_fonts, palette, system_prefers_dark};

struct PanelApp {
    state: Arc<Mutex<Value>>,
    writer: Arc<Mutex<TcpStream>>,
    alive: Arc<AtomicBool>,
    dead_since: Option<Instant>,
    editing_eq: Option<EqEditor>,
}

impl PanelApp {
    fn send_action(&self, cmd: &str, args: Value) {
        let line = json!({ "cmd": cmd, "args": args }).to_string() + "\n";
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.write_all(line.as_bytes());
            let _ = writer.flush();
        }
    }
}

impl eframe::App for PanelApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dark = ui.visuals().dark_mode;
        let pal = palette(dark);
        if !self.alive.load(Ordering::SeqCst) {
            if self.dead_since.is_none() {
                self.dead_since = Some(Instant::now());
            }
            if self
                .dead_since
                .map(|t| t.elapsed() > Duration::from_millis(1200))
                .unwrap_or(false)
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        } else {
            self.dead_since = None;
        }
        let state = self
            .state
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| json!({}));
        let mut actions: Vec<(String, Value)> = Vec::new();
        let full = ui.max_rect();
        let mut root = ui.new_child(egui::UiBuilder::new().max_rect(full));
        egui::Frame::NONE
            .fill(pal.bg)
            .inner_margin(16)
            .show(&mut root, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if !self.alive.load(Ordering::SeqCst) {
                            ui.label(
                                egui::RichText::new("插件已停止，正在关闭面板…")
                                    .color(pal.danger)
                                    .size(14.0),
                            );
                        }
                        draw_inline(ui, &state, &mut self.editing_eq, &mut actions);
                    });
            });
        for (cmd, args) in actions {
            self.send_action(&cmd, args);
        }
    }
}

pub fn run_panel(args: &[String]) -> i32 {
    let port: u16 = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if port == 0 {
        eprintln!("Zephin OPPO 耳机: --panel 缺少 --port");
        return 2;
    }
    let Some(token) = crate::ipc::resolve_panel_token(port, args) else {
        eprintln!(
            "Zephin OPPO 耳机: 缺少面板鉴权令牌（通过 --token、环境变量 {} 或临时令牌文件提供）",
            crate::ipc::TOKEN_ENV
        );
        return 1;
    };
    let mut stream = match TcpStream::connect(("127.0.0.1", port)) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Zephin OPPO 耳机: 连接插件失败: {err}");
            return 1;
        }
    };
    let _ = stream.set_nodelay(true);
    // 首行必须是鉴权令牌，之后才进入快照/命令流。
    let auth_line = json!({ "token": token }).to_string() + "\n";
    if let Err(err) = stream.write_all(auth_line.as_bytes()).and_then(|_| stream.flush()) {
        eprintln!("Zephin OPPO 耳机: 发送面板鉴权令牌失败: {err}");
        return 1;
    }
    let writer = stream.try_clone().ok();
    let Some(writer) = writer else {
        eprintln!("Zephin OPPO 耳机: 克隆连接失败");
        return 1;
    };
    let state: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!({})));
    let alive = Arc::new(AtomicBool::new(true));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("OPPO 耳机")
            .with_inner_size([470.0, 780.0])
            .with_min_inner_size([420.0, 560.0])
            .with_active(true),
        ..Default::default()
    };
    let dark = system_prefers_dark();
    let reader_state = state.clone();
    let reader_alive = alive.clone();
    let app = PanelApp {
        state,
        writer: Arc::new(Mutex::new(writer)),
        alive,
        dead_since: None,
        editing_eq: None,
    };
    match eframe::run_native(
        "OPPO 耳机",
        options,
        Box::new(move |cc| {
            zephin_ui::theme::apply_theme(&cc.egui_ctx, dark);
            install_fonts(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let state_clone = reader_state.clone();
            let alive_clone = reader_alive.clone();
            std::thread::Builder::new()
                .name("oppo-panel-reader".into())
                .spawn(move || {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                let text = line.trim();
                                if text.is_empty() {
                                    continue;
                                }
                                if let Ok(value) = serde_json::from_str::<Value>(text) {
                                    if let Ok(mut guard) = state_clone.lock() {
                                        *guard = value;
                                    }
                                    ctx.request_repaint();
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    alive_clone.store(false, Ordering::SeqCst);
                    ctx.request_repaint();
                })
                .ok();
            Ok(Box::new(app))
        }),
    ) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("Zephin OPPO 耳机: 面板启动失败: {err}");
            1
        }
    }
}
