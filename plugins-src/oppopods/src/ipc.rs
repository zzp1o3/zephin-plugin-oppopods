//! 插件主进程内的本地面板通道（127.0.0.1 随机端口，按行 JSON）。
//! 面板子进程通过它接收状态快照并发送操作命令。
//!
//! 安全与稳定约束：
//! - 仅监听 127.0.0.1，连接后第一条消息必须携带随机 token（写入临时文件，面板读取）；
//! - 单行最大 64KB、最大并发连接数受限；
//! - 读写线程共享停止标志且带读写超时，任意一侧断开后另一侧能及时退出；
//! - 监听线程可通过 `IpcServer::stop` 关闭并 join，反复 activate 不会泄漏端口/线程。

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::session::{SharedState, WorkerCmd};

/// 单行 JSON 上限（64KB）。
const MAX_LINE_BYTES: usize = 64 * 1024;
/// 最大并发面板连接数。
const MAX_CONNECTIONS: usize = 8;
/// 环境变量：面板子进程也可从环境读取 token。
pub const TOKEN_ENV: &str = "ZEPHIN_OPPOPODS_IPC_TOKEN";
const ACCEPT_POLL: Duration = Duration::from_millis(20);
const READ_POLL_TIMEOUT: Duration = Duration::from_millis(200);

/// token 临时文件路径（按端口区分，避免同机多个实例互相覆盖）。
pub fn token_file_path(port: u16) -> PathBuf {
    std::env::temp_dir().join(format!("zephin-oppopods-ipc-{port}.token"))
}

fn generate_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let stack = &nanos as *const u64 as usize as u64;
    let mut state = nanos
        ^ (pid << 32)
        ^ stack.rotate_left(17)
        ^ 0x9E37_79B9_7F4A_7C15;
    for _ in 0..8 {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
    }
    let a = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
    for _ in 0..4 {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
    }
    let b = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
    format!("{a:016x}{b:016x}")
}

/// 运行中的面板 IPC 服务句柄：支持停止并 join 监听线程。
pub struct IpcServer {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    token_path: PathBuf,
}

impl IpcServer {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 停止监听并等待监听线程退出，随后清理临时 token 文件。
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.token_path);
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start_server(
    cmd_tx: Sender<WorkerCmd>,
    shared: Arc<SharedState>,
) -> Result<IpcServer, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("绑定面板端口失败: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("设置面板监听非阻塞失败: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取面板端口失败: {e}"))?
        .port();
    let token = generate_token();
    let token_path = token_file_path(port);
    std::fs::write(&token_path, &token)
        .map_err(|e| format!("写入面板鉴权令牌失败: {e}"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let token_thread = token;
    let thread = std::thread::Builder::new()
        .name("oppo-ipc".into())
        .spawn(move || {
            let active = Arc::new(AtomicUsize::new(0));
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                            // 超过并发上限：直接丢弃连接。
                            drop(stream);
                            continue;
                        }
                        active.fetch_add(1, Ordering::SeqCst);
                        let cmd_tx = cmd_tx.clone();
                        let shared = shared.clone();
                        let token = token_thread.clone();
                        let stop = stop_thread.clone();
                        let active = active.clone();
                        let _ = std::thread::Builder::new()
                            .name("oppo-ipc-client".into())
                            .spawn(move || {
                                let _guard = ActiveGuard(active);
                                handle_client(stream, cmd_tx, shared, &token, stop);
                            });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(ACCEPT_POLL);
                    }
                    Err(_) => {
                        std::thread::sleep(ACCEPT_POLL);
                    }
                }
            }
        })
        .map_err(|e| format!("启动面板服务失败: {e}"))?;
    Ok(IpcServer {
        port,
        stop,
        thread: Some(thread),
        token_path,
    })
}

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 有界读取一行：最多保留 MAX_LINE_BYTES 字节；返回 Some(true) 表示该行超长已截断。
/// 读超时（200ms）时继续循环并检查停止标志；`Ok(None)` 表示 EOF 或服务停止。
fn read_line_limited<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    stop: &AtomicBool,
) -> std::io::Result<Option<bool>> {
    out.clear();
    let mut truncated = false;
    let mut saw_any = false;
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(err) => return Err(err),
        };
        if chunk.is_empty() {
            return Ok(if saw_any { Some(truncated) } else { None });
        }
        saw_any = true;
        let newline = chunk.iter().position(|&b| b == b'\n');
        let take_len = newline.unwrap_or(chunk.len());
        let room = MAX_LINE_BYTES.saturating_sub(out.len());
        let take = take_len.min(room);
        out.extend_from_slice(&chunk[..take]);
        if take < take_len {
            truncated = true;
        }
        match newline {
            Some(pos) => {
                reader.consume(pos + 1);
                return Ok(Some(truncated));
            }
            None => {
                let n = chunk.len();
                reader.consume(n);
            }
        }
    }
}

fn token_matches(expected: &str, candidate: &str) -> bool {
    let a = expected.as_bytes();
    let b = candidate.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn parse_auth_token(line: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(line).ok()?.trim().trim_start_matches('\u{feff}');
    if text.starts_with('{') {
        let value: Value = serde_json::from_str(text).ok()?;
        value
            .get("token")
            .and_then(Value::as_str)
            .map(str::to_string)
    } else if !text.is_empty() {
        Some(text.to_string())
    } else {
        None
    }
}

fn handle_client(
    stream: TcpStream,
    cmd_tx: Sender<WorkerCmd>,
    shared: Arc<SharedState>,
    expected_token: &str,
    stop: Arc<AtomicBool>,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(READ_POLL_TIMEOUT));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let Ok(writer_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line: Vec<u8> = Vec::new();
    // 第一行必须是鉴权 token，否则立即断开。
    let authed = match read_line_limited(&mut reader, &mut line, &stop) {
        Ok(Some(false)) => parse_auth_token(&line)
            .map(|candidate| token_matches(expected_token, &candidate))
            .unwrap_or(false),
        _ => false,
    };
    if !authed {
        return;
    }

    shared.panel_clients.fetch_add(1, Ordering::SeqCst);
    shared.touch();
    let alive = Arc::new(AtomicBool::new(true));
    let writer_alive = alive.clone();
    let writer_shared = shared.clone();
    let writer_stop = stop.clone();
    let writer = std::thread::spawn(move || {
        let mut writer = writer_stream;
        let mut last_rev = u64::MAX;
        while writer_alive.load(Ordering::SeqCst) && !writer_stop.load(Ordering::SeqCst) {
            let rev = writer_shared.revision.load(Ordering::SeqCst);
            if rev != last_rev {
                let snap = writer_shared
                    .snapshot
                    .lock()
                    .map(|v| v.clone())
                    .unwrap_or(Value::Null);
                if let Ok(mut line) = serde_json::to_string(&snap) {
                    line.push('\n');
                    if writer.write_all(line.as_bytes()).is_err() {
                        // 写入失败：同时关掉读端，让读取线程尽快退出。
                        let _ = writer.shutdown(Shutdown::Both);
                        break;
                    }
                    let _ = writer.flush();
                    last_rev = rev;
                }
            }
            std::thread::sleep(Duration::from_millis(35));
        }
        writer_alive.store(false, Ordering::SeqCst);
        writer_shared.panel_clients.fetch_sub(1, Ordering::SeqCst);
    });

    // 读取面板命令（单行最长 64KB，超长连接直接关闭）。
    loop {
        match read_line_limited(&mut reader, &mut line, &stop) {
            Ok(Some(false)) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                if let Ok(value) = serde_json::from_str::<Value>(text) {
                    shared.touch();
                    let cmd = WorkerCmd::PanelCommand(value);
                    if cmd_tx.send(cmd).is_err() {
                        break;
                    }
                }
            }
            Ok(Some(true)) => break,
            Ok(None) | Err(_) => break,
        }
    }
    alive.store(false, Ordering::SeqCst);
    let _ = writer.join();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_generation_is_random_enough() {
        let a = generate_token();
        let b = generate_token();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn auth_token_parsing_accepts_json_and_raw() {
        assert_eq!(
            parse_auth_token(br#"{"token":"abc"}"#).as_deref(),
            Some("abc")
        );
        assert_eq!(parse_auth_token(b"abc\r\n").as_deref(), Some("abc"));
        assert_eq!(parse_auth_token(b"").as_deref(), None);
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abc", "abd"));
        assert!(!token_matches("abc", "abcd"));
    }

    #[test]
    fn bounded_reader_rejects_oversized_line() {
        let data = vec![b'a'; MAX_LINE_BYTES + 10];
        let mut reader = BufReader::new(std::io::Cursor::new(data));
        let stop = AtomicBool::new(false);
        let mut out = Vec::new();
        let result = read_line_limited(&mut reader, &mut out, &stop).unwrap();
        assert_eq!(result, Some(true));
        assert_eq!(out.len(), MAX_LINE_BYTES);
    }

    #[test]
    fn bounded_reader_handles_partial_lines() {
        let mut reader = BufReader::new(std::io::Cursor::new(b"hello\nworld\n".to_vec()));
        let stop = AtomicBool::new(false);
        let mut out = Vec::new();
        assert_eq!(
            read_line_limited(&mut reader, &mut out, &stop).unwrap(),
            Some(false)
        );
        assert_eq!(out, b"hello");
        assert_eq!(
            read_line_limited(&mut reader, &mut out, &stop).unwrap(),
            Some(false)
        );
        assert_eq!(out, b"world");
        assert_eq!(read_line_limited(&mut reader, &mut out, &stop).unwrap(), None);
    }
}

/// 面板进程侧读取 token：优先环境变量/命令行 `--token`，其次读取服务端写入的临时文件。
pub fn resolve_panel_token(port: u16, args: &[String]) -> Option<String> {
    if let Some(index) = args.iter().position(|a| a == "--token") {
        if let Some(token) = args.get(index + 1).filter(|t| !t.trim().is_empty()) {
            return Some(token.trim().to_string());
        }
    }
    if let Ok(token) = std::env::var(TOKEN_ENV) {
        if !token.trim().is_empty() {
            return Some(token.trim().to_string());
        }
    }
    let path: PathBuf = token_file_path(port);
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}
