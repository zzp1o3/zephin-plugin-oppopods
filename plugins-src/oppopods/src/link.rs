//! 基于原始 RFCOMM 套接字的帧链路：读线程、请求-响应匹配、设备主动通知队列。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::bt::{RawSocket, RecvOutcome};
use crate::protocol::{Frame, FrameCodec};

#[derive(Debug)]
pub enum LinkInbound {
    Frame(Frame),
    Closed,
}

pub struct Link {
    raw: Arc<RawSocket>,
    pending: Arc<Mutex<HashMap<u16, mpsc::SyncSender<Frame>>>>,
    last_response_ms: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    pub inbound_rx: mpsc::Receiver<LinkInbound>,
    read_thread: Option<JoinHandle<()>>,
    started: Instant,
}

impl Link {
    pub fn start(raw: RawSocket) -> Self {
        let raw = Arc::new(raw);
        let pending: Arc<Mutex<HashMap<u16, mpsc::SyncSender<Frame>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let last_response_ms = Arc::new(AtomicU64::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<LinkInbound>();
        let started = Instant::now();
        let thread_raw = raw.clone();
        let thread_pending = pending.clone();
        let thread_last = last_response_ms.clone();
        let thread_closed = closed.clone();
        let base = started;
        let handle = std::thread::Builder::new()
            .name("oppo-link-reader".into())
            .spawn(move || {
                let mut codec = FrameCodec::default();
                let mut buf = [0u8; 1024];
                while !thread_closed.load(Ordering::SeqCst) {
                    match thread_raw.recv(&mut buf) {
                        RecvOutcome::Data(n) => {
                            for frame in codec.decode(&buf[..n]) {
                                let waiter = thread_pending
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .remove(&frame.command);
                                if let Some(waiter) = waiter {
                                    thread_last.store(
                                        base.elapsed().as_millis() as u64,
                                        Ordering::SeqCst,
                                    );
                                    let _ = waiter.send(frame);
                                } else {
                                    let _ = tx.send(LinkInbound::Frame(frame));
                                }
                            }
                        }
                        RecvOutcome::Timeout => continue,
                        RecvOutcome::Closed => break,
                    }
                }
                thread_closed.store(true, Ordering::SeqCst);
                let _ = tx.send(LinkInbound::Closed);
            })
            .ok();
        Self {
            raw,
            pending,
            last_response_ms,
            closed,
            inbound_rx: rx,
            read_thread: handle,
            started,
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn last_response_ms(&self) -> u64 {
        self.last_response_ms.load(Ordering::SeqCst)
    }

    pub fn send_only(&self, command: u16, payload: &[u8]) -> Result<(), String> {
        if self.is_closed() {
            return Err("连接已关闭".into());
        }
        let frame =
            FrameCodec::try_encode(command, payload).ok_or("协议帧负载超长（超过 248 字节）")?;
        self.raw.send_all(&frame)
    }

    /// 发送请求并等待指定响应命令字；超时/断开返回 None。
    pub fn request(
        &self,
        command: u16,
        response: u16,
        payload: &[u8],
        timeout: Duration,
    ) -> Option<Frame> {
        self.request_until(command, response, payload, timeout, None, None)
    }

    /// 支持取消标志与总截止时间的请求：每 25ms 醒来检查取消/超时，用于连接阶段可中断。
    pub fn request_until(
        &self,
        command: u16,
        response: u16,
        payload: &[u8],
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        deadline: Option<Instant>,
    ) -> Option<Frame> {
        if self.is_closed() {
            return None;
        }
        let frame = FrameCodec::try_encode(command, payload)?;
        let (tx, rx) = mpsc::sync_channel::<Frame>(1);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(response, tx);
        let send_result = self.raw.send_all(&frame);
        if send_result.is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&response);
            return None;
        }
        let started = Instant::now();
        let result = loop {
            if cancel.map(|c| c.load(Ordering::SeqCst)).unwrap_or(false) {
                break None;
            }
            let now = Instant::now();
            if now.duration_since(started) >= timeout {
                break None;
            }
            if let Some(deadline) = deadline {
                if now >= deadline {
                    break None;
                }
            }
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(frame) => break Some(frame),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };
        if result.is_none() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&response);
        }
        result
    }

    /// 写命令语义：收到空响应或首字节 0 视为成功。
    pub fn write(
        &self,
        command: u16,
        response: u16,
        payload: &[u8],
        timeout: Duration,
    ) -> bool {
        match self.request(command, response, payload, timeout) {
            Some(frame) => frame.payload.is_empty() || frame.payload[0] == 0,
            None => false,
        }
    }

    pub fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        self.raw.close();
        if let Some(handle) = self.read_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.close();
    }
}
