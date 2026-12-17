#![allow(dead_code)]
//! Zephin OPPO 耳机插件：JSON-RPC over stdio 与宿主通信；
//! 后台 Worker 维护蓝牙会话，面板与 Toast 以独立子进程运行（不创建托盘图标）。

mod bt;
mod ipc;
mod link;
mod models;
mod panel;
mod protocol;
mod session;
mod toast;

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::models::load_capability;
use crate::session::{start_worker, Settings, WorkerCmd, WorkerHandle};

const PLUGIN_ID: &str = "com.zephin.oppopods";

struct Runner {
    settings_value: Value,
    data_dir: PathBuf,
    settings: Arc<Mutex<Settings>>,
    worker: Option<WorkerHandle>,
    ipc_server: Option<ipc::IpcServer>,
    /// 独立控制面板子进程（`--panel --port N`）
    panel_child: Option<Child>,
}

impl Runner {
    fn new() -> Self {
        Self {
            settings_value: Value::Null,
            data_dir: PathBuf::from("."),
            settings: Arc::new(Mutex::new(Settings::default())),
            worker: None,
            ipc_server: None,
            panel_child: None,
        }
    }

    fn ipc_port(&self) -> Option<u16> {
        self.ipc_server.as_ref().map(|s| s.port())
    }

    fn apply_settings(&mut self, params: &Value) {
        if let Some(dir) = params.get("data_dir").and_then(Value::as_str) {
            if !dir.trim().is_empty() {
                self.data_dir = PathBuf::from(dir);
            }
        }
        if let Some(settings) = params.get("settings") {
            self.settings_value = settings.clone();
            let parsed = Settings::from_value(settings);
            if let Ok(mut guard) = self.settings.lock() {
                *guard = parsed;
            }
        }
    }

    fn ensure_worker(&mut self) -> Result<(), String> {
        if self.worker.is_some() {
            return Ok(());
        }
        let parsed = Settings::from_value(&self.settings_value);
        if let Ok(mut guard) = self.settings.lock() {
            *guard = parsed;
        }
        let handle = start_worker(self.settings.clone(), self.data_dir.clone());
        let server = match ipc::start_server(handle.cmd_tx.clone(), handle.shared.clone()) {
            Ok(server) => server,
            Err(err) => {
                // IPC 启动失败时一并停掉已启动的 Worker，避免残留线程。
                handle.shutdown(Duration::from_millis(1200));
                return Err(err);
            }
        };
        self.ipc_server = Some(server);
        self.worker = Some(handle);
        Ok(())
    }

    fn poll_host_logs(&mut self) {
        let mut lines = Vec::new();
        if let Some(worker) = self.worker.as_ref() {
            while let Ok(line) = worker.log_rx.try_recv() {
                lines.push(line);
            }
        }
        for line in lines {
            let msg = json!({
                "jsonrpc": "2.0",
                "method": "host.log",
                "params": { "message": line }
            });
            println!("{msg}");
            let _ = std::io::stdout().flush();
        }
    }

    /// 回收已退出的面板子进程，避免保留失效句柄。
    fn poll_children(&mut self) {
        if let Some(child) = self.panel_child.as_mut() {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => self.panel_child = None,
                Ok(None) => {}
            }
        }
    }

    /// 启动独立控制面板子进程（单实例：已有面板先结束再重新拉起）。
    fn spawn_panel(&mut self) -> Result<(), String> {
        self.poll_children();
        if let Some(mut child) = self.panel_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let port = self
            .ipc_port()
            .ok_or_else(|| "控制面板 IPC 未启动".to_string())?;
        let exe = std::env::current_exe().map_err(|e| format!("获取插件路径失败: {e}"))?;
        let mut cmd = Command::new(exe);
        cmd.arg("--panel")
            .arg("--port")
            .arg(port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        // 面板鉴权令牌通过环境变量传递（避免令牌出现在命令行参数里）
        if let Ok(token) = std::fs::read_to_string(crate::ipc::token_file_path(port)) {
            let token = token.trim().to_string();
            if !token.is_empty() {
                cmd.env(crate::ipc::TOKEN_ENV, token);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let child = cmd.spawn().map_err(|e| format!("启动控制面板失败: {e}"))?;
        self.panel_child = Some(child);
        Ok(())
    }

    fn stop_worker(&mut self) {
        // 先结束面板子进程，避免它在 IPC 关闭后留下孤立窗口。
        if let Some(mut child) = self.panel_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // 再停 IPC 监听（关闭监听 socket、join 监听线程并清理 token 文件），最后优雅停 Worker。
        if let Some(mut server) = self.ipc_server.take() {
            server.stop();
        }
        if let Some(worker) = self.worker.take() {
            worker.shutdown(Duration::from_secs(3));
        }
    }

    fn snapshot(&self) -> Value {
        self.worker
            .as_ref()
            .and_then(|w| w.shared.snapshot.lock().ok().map(|g| g.clone()))
            .unwrap_or(Value::Null)
    }

    fn invoke(&mut self, command: &str, args: Value) -> Value {
        match command {
            // 宿主内嵌控制面板标签页定期拉取状态快照。
            "state" => {
                let _ = self.ensure_worker();
                // 宿主通过 invoke("state") 轮询，不占用本地 IPC 连接；记录活动时间让 Worker
                // 在合理窗口内进入交互式轮询（wear/noise/eq/features/multi 刷新）。
                if let Some(worker) = self.worker.as_ref() {
                    worker.shared.touch();
                }
                self.snapshot()
            }
            // 宿主内嵌控制面板把用户操作送回后台 Worker（与本地面板 IPC 同一套命令）。
            "panel_action" => {
                if let Err(err) = self.ensure_worker() {
                    return json!({ "ok": false, "message": err });
                }
                if let Some(worker) = self.worker.as_ref() {
                    worker.shared.touch();
                }
                let payload = json!({
                    "cmd": args.get("cmd").and_then(Value::as_str).unwrap_or(""),
                    "args": args.get("args").cloned().unwrap_or(Value::Null),
                });
                match self
                    .worker
                    .as_ref()
                    .map(|w| w.cmd_tx.send(WorkerCmd::PanelCommand(payload)))
                {
                    Some(Ok(())) => json!({ "ok": true }),
                    _ => json!({ "ok": false, "message": "插件后台未运行" }),
                }
            }
            // 拉起独立控制面板窗口（宿主已移除内嵌面板标签页）。
            "open_panel" => {
                if let Err(err) = self.ensure_worker() {
                    return json!({ "ok": false, "message": err });
                }
                if let Some(worker) = self.worker.as_ref() {
                    worker.shared.touch();
                }
                match self.spawn_panel() {
                    Ok(()) => json!({ "ok": true, "message": "已打开 OPPO 耳机控制面板" }),
                    Err(err) => json!({ "ok": false, "message": err }),
                }
            }
            "refresh" => {
                if let Ok(()) = self.ensure_worker() {
                    if let Some(worker) = &self.worker {
                        let _ = worker.cmd_tx.send(WorkerCmd::RefreshDevices);
                    }
                    json!({ "ok": true, "message": "正在刷新设备" })
                } else {
                    json!({ "ok": false, "message": "插件后台未启动" })
                }
            }
            "disconnect" => {
                if let Some(worker) = &self.worker {
                    let _ = worker.cmd_tx.send(WorkerCmd::Disconnect);
                }
                json!({ "ok": true, "message": "已断开连接" })
            }
            "selftest" => selftest_json(self),
            other => json!({ "ok": false, "message": format!("未知命令: {other}") }),
        }
    }
}

fn selftest_json(runner: &Runner) -> Value {
    let devices = bt::list_connected_devices();
    let oppo: Vec<Value> = devices
        .iter()
        .filter(|d| bt::is_oppo_candidate(d))
        .map(|d| {
            json!({
                "address": d.address_hex(),
                "name": d.name,
                "melody": d.has_melody_service(),
            })
        })
        .collect();
    let catalog = models::catalog();
    let pro2 = catalog.find("062014", "OnePlus Buds Pro 2", None);
    let cap_ok = pro2
        .map(|_m| {
            load_capability(
                "062014",
                "OnePlus Buds Pro 2",
                &protocol::empty_capabilities(),
                None,
            )
            .known_model
                && load_capability(
                    "062014",
                    "OnePlus Buds Pro 2",
                    &protocol::empty_capabilities(),
                    None,
                )
                .model_name
                    == "OnePlus Buds Pro 2"
        })
        .unwrap_or(false);
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    json!({
        "ok": true,
        "plugin": PLUGIN_ID,
        "version": env!("CARGO_PKG_VERSION"),
        "exe": exe,
        "data_dir": runner.data_dir.display().to_string(),
        "bluetooth_devices": devices.len(),
        "oppo_devices": oppo,
        "model_count": catalog.models.len(),
        "oneplus_buds_pro_2_known": cap_ok,
        "worker_running": runner.worker.is_some(),
        "ipc_port": runner.ipc_port(),
    })
}

fn respond_result(id: &Value, result: Value) {
    let msg = json!({ "jsonrpc": "2.0", "id": id, "result": result });
    println!("{msg}");
    let _ = std::io::stdout().flush();
}

fn respond_error(id: &Value, code: i32, message: &str) {
    let msg = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
    println!("{msg}");
    let _ = std::io::stdout().flush();
}

fn run_server() -> i32 {
    let mut runner = Runner::new();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) => {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    loop {
        runner.poll_host_logs();
        runner.poll_children();
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned().unwrap_or(Value::Null);
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let has_id = msg.get("id").is_some();
                match method {
                    "initialize" => {
                        runner.apply_settings(&params);
                        if has_id {
                            respond_result(
                                &id,
                                json!({
                                    "ok": true,
                                    "protocol_version": 1,
                                    "plugin_id": PLUGIN_ID,
                                    "version": env!("CARGO_PKG_VERSION")
                                }),
                            );
                        }
                    }
                    "activate" => {
                        if let Err(err) = runner.ensure_worker() {
                            // 使用 JSON-RPC error，宿主 runtime 会把 activate 失败当作插件启动失败处理。
                            if has_id {
                                respond_error(&id, -32000, &format!("启用插件失败: {err}"));
                            }
                        } else if has_id {
                            respond_result(&id, json!({ "ok": true }));
                        }
                    }
                    "deactivate" => {
                        runner.stop_worker();
                        if has_id {
                            respond_result(&id, json!({ "ok": true }));
                        }
                    }
                    "settings_changed" => {
                        if let Some(settings) = params.get("settings") {
                            runner.settings_value = settings.clone();
                            if let Ok(mut guard) = runner.settings.lock() {
                                *guard = Settings::from_value(settings);
                            }
                        }
                        if has_id {
                            respond_result(&id, json!({ "ok": true }));
                        }
                    }
                    "invoke" => {
                        let command = params
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let args = params.get("args").cloned().unwrap_or(Value::Null);
                        let result = runner.invoke(command, args);
                        if has_id {
                            respond_result(&id, result);
                        }
                    }
                    "shutdown" => {
                        runner.stop_worker();
                        if has_id {
                            respond_result(&id, json!({ "ok": true }));
                        }
                        break;
                    }
                    _ => {
                        if has_id {
                            respond_error(&id, -32601, &format!("Method not found: {method}"));
                        }
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                runner.stop_worker();
                break;
            }
        }
    }
    runner.stop_worker();
    0
}

fn selftest_cli() -> i32 {
    let runner = Runner::new();
    let result = selftest_json(&runner);
    println!("{result}");
    0
}

fn list_devices_cli() -> i32 {
    let devices = bt::list_connected_devices();
    let list: Vec<Value> = devices
        .iter()
        .map(|d| {
            json!({
                "address": d.address_hex(),
                "name": d.name,
                "oppo_candidate": bt::is_oppo_candidate(d),
                "melody_service": d.has_melody_service(),
                "services": d.service_ids,
            })
        })
        .collect();
    println!("{}", json!({ "devices": list }));
    0
}

fn main() {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("--panel") => panel::run_panel(&args[1..]),
        Some("--toast") => toast::run_toast(&args[1..]),
        Some("--selftest") => selftest_cli(),
        Some("--list-devices") => list_devices_cli(),
        _ => run_server(),
    };
    std::process::exit(code);
}
