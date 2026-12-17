//! 会话状态机与后台 Worker 线程：设备发现/自动连接、协议会话、轮询、通知与面板命令。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::bt::{self, DeviceCandidate};
use crate::link::{Link, LinkInbound};
use crate::models::{
    noise_options, load_capability, Capability, NoiseMode,
};
use crate::protocol::*;
use crate::toast::{ToastKind, ToastPayload, GAP};

#[derive(Clone, Debug)]
pub struct Settings {
    pub manual_model: String,
    pub auto_connect: bool,
    pub connect_toast: bool,
    pub low_battery_toast: bool,
    pub low_battery_threshold: u8,
    pub toast_ms: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            manual_model: String::new(),
            auto_connect: true,
            connect_toast: true,
            low_battery_toast: true,
            low_battery_threshold: 20,
            toast_ms: 4000,
        }
    }
}

impl Settings {
    pub fn from_value(v: &Value) -> Self {
        let mut s = Self::default();
        if let Some(m) = v.get("manual_model").and_then(Value::as_str) {
            s.manual_model = m.trim().to_string();
        }
        s.auto_connect = v.get("auto_connect").and_then(Value::as_bool).unwrap_or(true);
        s.connect_toast = v.get("connect_toast").and_then(Value::as_bool).unwrap_or(true);
        s.low_battery_toast = v
            .get("low_battery_toast")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        s.low_battery_threshold = v
            .get("low_battery_threshold")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(5, 50) as u8;
        s.toast_ms = v
            .get("toast_ms")
            .and_then(Value::as_u64)
            .unwrap_or(4000)
            .clamp(1000, 15000);
        s
    }
}

pub struct SharedState {
    pub snapshot: Mutex<Value>,
    pub revision: AtomicU64,
    pub panel_clients: AtomicUsize,
    /// 最近一次收到宿主/面板状态请求的活跃时间，用于内嵌面板打开期间的交互式轮询。
    last_activity: Mutex<Instant>,
}

impl SharedState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            snapshot: Mutex::new(json!({ "connected": false, "connecting": false, "devices": [] })),
            revision: AtomicU64::new(0),
            panel_clients: AtomicUsize::new(0),
            last_activity: Mutex::new(
                now.checked_sub(Duration::from_secs(10)).unwrap_or(now),
            ),
        }
    }

    /// 记录一次外部请求（宿主 `state`/`panel_action` 或 IPC 面板命令）。
    pub fn touch(&self) {
        if let Ok(mut guard) = self.last_activity.lock() {
            *guard = Instant::now();
        }
    }

    /// 是否有面板在使用：本地 IPC 面板连接，或最近 3 秒内收到过宿主状态拉取/操作。
    pub fn is_interactive(&self) -> bool {
        if self.panel_clients.load(Ordering::SeqCst) > 0 {
            return true;
        }
        self.last_activity
            .lock()
            .map(|g| g.elapsed() < Duration::from_secs(3))
            .unwrap_or(false)
    }
}

#[derive(Debug)]
pub enum WorkerCmd {
    RefreshDevices,
    Connect(String),
    Disconnect,
    PanelCommand(Value),
    Shutdown,
}

pub struct WorkerHandle {
    pub cmd_tx: Sender<WorkerCmd>,
    pub shared: Arc<SharedState>,
    pub settings: Arc<Mutex<Settings>>,
    pub log_rx: Receiver<String>,
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WorkerHandle {
    /// 请求 Worker 退出并等待其结束（最多 timeout，超时则不再阻塞等待）。
    pub fn shutdown(mut self, timeout: Duration) {
        let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
        let deadline = Instant::now() + timeout;
        while !self.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.done.load(Ordering::SeqCst) {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
        // 若超时仍未结束，直接丢弃 JoinHandle（线程 detach），避免 stop 阻塞主进程退出。
    }
}

pub fn start_worker(settings: Arc<Mutex<Settings>>, data_dir: PathBuf) -> WorkerHandle {
    let shared = Arc::new(SharedState::new());
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (log_tx, log_rx) = mpsc::channel::<String>();
    let shared_clone = shared.clone();
    let settings_clone = settings.clone();
    let done = Arc::new(AtomicBool::new(false));
    let done_clone = done.clone();
    let thread = std::thread::Builder::new()
        .name("oppo-worker".into())
        .spawn(move || {
            let mut worker = Worker::new(cmd_rx, shared_clone, settings_clone, data_dir, log_tx);
            worker.run();
            done_clone.store(true, Ordering::SeqCst);
        })
        .ok();
    WorkerHandle {
        cmd_tx,
        shared,
        settings,
        log_rx,
        done,
        thread,
    }
}

// ───────────────────────────── 会话

struct Session {
    link: Link,
    address: u64,
    device_name: String,
    product_id: String,
    capability: Capability,
    manual_model: String,
    firmware: Option<String>,
    codec: Option<String>,
    battery: BatteryTriple,
    wear_left: WearState,
    wear_right: WearState,
    noise_mode: NoiseMode,
    noise_smart: Option<NoiseMode>,
    eq_current: Option<u8>,
    custom_eq: Vec<CustomEqEntry>,
    spatial: SpatialMode,
    features: BTreeMap<u8, bool>,
    game_enabled: Option<bool>,
    game_sound_type: Option<u8>,
    bass: Option<BassState>,
    multi: Vec<MultiDeviceItem>,
    multi_automatic: bool,
    multi_priority: Option<String>,
    find_active: bool,
    registered_events: HashSet<u8>,
    last_events: HashMap<u8, Instant>,
    t_battery: Instant,
    t_wear: Instant,
    t_noise: Instant,
    t_eq: Instant,
    t_spatial: Instant,
    t_feature: Instant,
    t_multi: Instant,
    t_priority: Instant,
    t_custom_eq: Instant,
    t_game_sound: Instant,
    pending_refresh_multi: bool,
    pending_refresh_eq: bool,
    low_notified: [bool; 3],
    /// 本次连接是否已弹出「已连接」电量 Toast（拿到首帧电量后触发一次）。
    toast_shown: bool,
    /// 连接阶段的可取消标志与总截止时间；连接完成后清空。
    connect_cancel: Option<Arc<AtomicBool>>,
    connect_deadline: Option<Instant>,
}

impl Session {
    fn new(
        link: Link,
        address: u64,
        device_name: String,
        product_id: String,
        capability: Capability,
        manual_model: String,
    ) -> Self {
        let now = Instant::now();
        Self {
            link,
            address,
            device_name,
            product_id,
            capability,
            manual_model,
            firmware: None,
            codec: None,
            battery: (None, None, None),
            wear_left: WearState::Unknown,
            wear_right: WearState::Unknown,
            noise_mode: NoiseMode::Unknown,
            noise_smart: None,
            eq_current: None,
            custom_eq: Vec::new(),
            spatial: SpatialMode::Unknown,
            features: BTreeMap::new(),
            game_enabled: None,
            game_sound_type: None,
            bass: None,
            multi: Vec::new(),
            multi_automatic: true,
            multi_priority: None,
            find_active: false,
            registered_events: HashSet::new(),
            last_events: HashMap::new(),
            t_battery: now,
            t_wear: now,
            t_noise: now,
            t_eq: now,
            t_spatial: now,
            t_feature: now,
            t_multi: now,
            t_priority: now,
            t_custom_eq: now,
            t_game_sound: now,
            pending_refresh_multi: false,
            pending_refresh_eq: false,
            low_notified: [false; 3],
            toast_shown: false,
            connect_cancel: None,
            connect_deadline: None,
        }
    }

    fn req(&self, cmd: u16, response: u16, payload: &[u8], timeout_ms: u64) -> Option<Frame> {
        let mut timeout = Duration::from_millis(timeout_ms);
        if let Some(deadline) = self.connect_deadline {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            timeout = timeout.min(deadline.duration_since(now));
        }
        self.link.request_until(
            cmd,
            response,
            payload,
            timeout,
            self.connect_cancel.as_deref(),
            self.connect_deadline,
        )
    }

    fn write_cmd(&self, cmd: u16, response: u16, payload: &[u8]) -> bool {
        self.link
            .write(cmd, response, payload, Duration::from_millis(3000))
    }

    fn fresh(&self, event: u8, within: Duration, now: Instant) -> bool {
        self.last_events
            .get(&event)
            .map(|t| now.duration_since(*t) < within)
            .unwrap_or(false)
    }

    fn refresh_battery(&mut self) -> bool {
        self.t_battery = Instant::now();
        if let Some(frame) = self.req(cmd::BATTERY, cmd::BATTERY_RESPONSE, &[], 2000) {
            if let Some(t) = parse_battery(&frame.payload) {
                self.battery = t;
                return true;
            }
        }
        false
    }

    fn refresh_wear(&mut self) -> bool {
        self.t_wear = Instant::now();
        if let Some(frame) = self.req(cmd::WEAR_STATUS, cmd::WEAR_STATUS_RESPONSE, &[], 2000) {
            let before = (self.wear_left, self.wear_right);
            apply_wear(&frame.payload, &mut self.wear_left, &mut self.wear_right);
            return before != (self.wear_left, self.wear_right);
        }
        false
    }

    fn refresh_firmware(&mut self) -> bool {
        if let Some(frame) = self.req(
            cmd::FIRMWARE_VERSION,
            cmd::FIRMWARE_VERSION_RESPONSE,
            &[],
            2000,
        ) {
            if let Some(fw) = parse_firmware(&frame.payload) {
                self.firmware = Some(fw);
                return true;
            }
        }
        false
    }

    fn refresh_codec(&mut self) -> bool {
        if let Some(frame) = self.req(cmd::CODEC, cmd::CODEC_RESPONSE, &[], 2000) {
            if let Some(codec) = parse_codec(&frame.payload) {
                self.codec = Some(codec);
                return true;
            }
        }
        false
    }

    fn refresh_noise(&mut self) -> bool {
        self.t_noise = Instant::now();
        if let Some(frame) = self.req(
            cmd::NOISE_CANCELLATION,
            cmd::NOISE_CANCELLATION_RESPONSE,
            &[1, 1],
            2000,
        ) {
            if let Some((mode, smart)) = parse_noise(&frame.payload) {
                self.noise_mode = mode;
                self.noise_smart = smart;
                return true;
            }
        }
        false
    }

    fn refresh_eq(&mut self) -> bool {
        self.t_eq = Instant::now();
        if let Some(frame) = self.req(
            cmd::CURRENT_EQUALIZER,
            cmd::CURRENT_EQUALIZER_RESPONSE,
            &[],
            2000,
        ) {
            if let Some(id) = parse_current_equalizer(&frame.payload) {
                self.eq_current = Some(id);
                return true;
            }
        }
        false
    }

    fn refresh_custom_eq(&mut self) -> bool {
        self.t_custom_eq = Instant::now();
        if let Some(frame) = self.req(
            cmd::EQUALIZER_ENTRIES,
            cmd::EQUALIZER_ENTRIES_RESPONSE,
            &[1, 5],
            2000,
        ) {
            if let Some(entries) = parse_custom_eq_entries(&frame.payload) {
                self.custom_eq = entries;
                return true;
            }
        }
        false
    }

    fn refresh_spatial(&mut self) -> bool {
        self.t_spatial = Instant::now();
        if let Some(frame) = self.req(
            cmd::SPATIAL_AUDIO,
            cmd::SPATIAL_AUDIO_RESPONSE,
            &[],
            2000,
        ) {
            if let Some(mode) = parse_spatial(&frame.payload) {
                self.spatial = mode;
                return true;
            }
        }
        false
    }

    fn refresh_bass(&mut self) -> bool {
        if let Some(frame) = self.req(
            cmd::BASS_ENGINE,
            cmd::BASS_ENGINE_RESPONSE,
            &[],
            2000,
        ) {
            if let Some(state) = parse_bass(&frame.payload) {
                self.bass = Some(state);
                return true;
            }
        }
        false
    }

    fn refresh_game_sound(&mut self) -> bool {
        self.t_game_sound = Instant::now();
        if let Some(frame) = self.req(cmd::GAME_SOUND, cmd::GAME_SOUND_RESPONSE, &[], 2000) {
            if let Some(t) = parse_game_sound(&frame.payload) {
                self.game_sound_type = Some(t);
                return true;
            }
        }
        false
    }

    fn refresh_features(&mut self) -> bool {
        self.t_feature = Instant::now();
        if !self.capability.supports_command(cmd::SET_FEATURE) {
            return false;
        }
        let payload = build_feature_query(&self.capability);
        if let Some(frame) = self.req(
            cmd::FEATURE_STATES,
            cmd::FEATURE_STATES_RESPONSE,
            &payload,
            2000,
        ) {
            let states = parse_feature_states(&frame.payload);
            if !states.is_empty() {
                if let Some(v) = states.get(&0x28).or_else(|| states.get(&0x06)) {
                    self.game_enabled = Some(*v);
                }
                self.features = states;
                return true;
            }
        }
        false
    }

    fn refresh_multi(&mut self) -> bool {
        self.t_multi = Instant::now();
        if let Some(frame) = self.req(
            cmd::MULTI_DEVICE_INFORMATION,
            cmd::MULTI_DEVICE_INFORMATION_RESPONSE,
            &[],
            2000,
        ) {
            if let Some(list) = parse_multi_device(&frame.payload) {
                self.multi = list;
                return true;
            }
        }
        false
    }

    fn refresh_priority(&mut self) -> bool {
        self.t_priority = Instant::now();
        if let Some(frame) = self.req(
            cmd::MULTI_DEVICE_PRIORITY,
            cmd::MULTI_DEVICE_PRIORITY_RESPONSE,
            &[],
            2000,
        ) {
            if let Some((automatic, address)) = parse_multi_priority(&frame.payload) {
                self.multi_automatic = automatic;
                self.multi_priority = address;
                return true;
            }
        }
        false
    }

    fn refresh_initial(&mut self) -> bool {
        let mut changed = false;
        changed |= self.refresh_battery();
        if self.capability.supports_command(cmd::WEAR_STATUS) {
            changed |= self.refresh_wear();
        }
        if self.capability.supports_command(cmd::FIRMWARE_VERSION) {
            changed |= self.refresh_firmware();
        }
        if self.capability.supports_command(cmd::CODEC) {
            changed |= self.refresh_codec();
        }
        if self.capability.supports_command(cmd::NOISE_CANCELLATION) {
            changed |= self.refresh_noise();
        }
        if self.capability.supports_command(cmd::CURRENT_EQUALIZER) {
            changed |= self.refresh_eq();
        }
        if self.capability.supports_feature("bass-engine")
            && self.capability.supports_command(cmd::BASS_ENGINE)
        {
            changed |= self.refresh_bass();
        }
        if self.capability.supports_command(cmd::SPATIAL_AUDIO) {
            changed |= self.refresh_spatial();
        }
        if self.capability.supports_command(cmd::SET_FEATURE) {
            changed |= self.refresh_features();
        }
        if self.capability.supports_command(cmd::MULTI_DEVICE_INFORMATION) {
            changed |= self.refresh_multi();
        }
        if self.capability.supports_command(cmd::MULTI_DEVICE_PRIORITY) {
            changed |= self.refresh_priority();
        }
        if self.capability.supports_command(cmd::EQUALIZER_ENTRIES) {
            changed |= self.refresh_custom_eq();
        }
        if self.capability.supports_command(cmd::GAME_SOUND) {
            changed |= self.refresh_game_sound();
        }
        changed
    }

    fn init_notifications(&mut self) {
        if !self.capability.supports_command(cmd::REGISTER_NOTIFICATIONS) {
            return;
        }
        let Some(frame) = self.req(
            cmd::NOTIFICATION_CAPABILITIES,
            cmd::NOTIFICATION_CAPABILITIES_RESPONSE,
            &[],
            2000,
        ) else {
            return;
        };
        let mut events = parse_notification_capabilities(&frame.payload);
        events.sort_unstable();
        events.dedup();
        if events.is_empty() {
            return;
        }
        let mut ok = false;
        if let Some(response) = self.req(
            cmd::REGISTER_NOTIFICATIONS,
            cmd::REGISTER_NOTIFICATIONS_RESPONSE,
            &build_batch_register(&events),
            2000,
        ) {
            ok = response.payload.is_empty() || response.payload[0] == 0;
        }
        if ok {
            self.registered_events = events.into_iter().collect();
            return;
        }
        let mut registered = HashSet::new();
        for event in events {
            if let Some(response) = self.req(
                cmd::REGISTER_NOTIFICATION,
                cmd::REGISTER_NOTIFICATION_RESPONSE,
                &[event],
                800,
            ) {
                if !response.payload.is_empty() && response.payload[0] == 0 {
                    registered.insert(event);
                }
            }
        }
        self.registered_events = registered;
    }

    fn apply_frame(&mut self, frame: Frame) -> bool {
        let mut battery_changed = false;
        match frame.command {
            cmd::NOTIFICATION_EVENT if !frame.payload.is_empty() => {
                let event = frame.payload[0];
                let data = frame.payload[1..].to_vec();
                battery_changed |= self.handle_event(event, &data);
            }
            cmd::NOTIFICATION_EVENT_RESPONSE if frame.payload.len() >= 2 && frame.payload[0] == 0 => {
                let event = frame.payload[1];
                let data = frame.payload[2..].to_vec();
                battery_changed |= self.handle_event(event, &data);
            }
            cmd::EQUALIZER_CHANGED_NOTIFICATION => {
                if let Some(id) = parse_current_equalizer(&frame.payload) {
                    self.eq_current = Some(id);
                }
                self.pending_refresh_eq = true;
            }
            _ => {}
        }
        battery_changed
    }

    fn handle_event(&mut self, event: u8, data: &[u8]) -> bool {
        self.last_events.insert(event, Instant::now());
        let mut battery_changed = false;
        match event {
            0x01 => {
                if let Some(t) = parse_battery(data) {
                    self.battery = t;
                    self.t_battery = Instant::now();
                    battery_changed = true;
                }
            }
            0x02 => apply_wear(data, &mut self.wear_left, &mut self.wear_right),
            0x03 => {
                if let Some((mode, smart)) = parse_noise(data) {
                    self.noise_mode = mode;
                    self.noise_smart = smart;
                }
            }
            0x05 => {
                if !data.is_empty() {
                    self.game_enabled = Some(data[0] != 0);
                }
            }
            0x06 => self.pending_refresh_multi = true,
            _ => {}
        }
        battery_changed
    }

    fn set_noise_protocol(&mut self, protocol_index: u8) -> bool {
        if !self.capability.supports_noise() {
            return false;
        }
        if self
            .link
            .send_only(
                cmd::SET_NOISE_CANCELLATION,
                &build_noise_payload(protocol_index),
            )
            .is_err()
        {
            return false;
        }
        std::thread::sleep(Duration::from_millis(150));
        self.t_noise = Instant::now();
        if let Some(frame) = self.req(
            cmd::NOISE_CANCELLATION,
            cmd::NOISE_CANCELLATION_RESPONSE,
            &[1, 1],
            2000,
        ) {
            if let Some((mode, smart)) = parse_noise(&frame.payload) {
                self.noise_mode = mode;
                self.noise_smart = smart;
                return mode != NoiseMode::Unknown;
            }
        }
        false
    }

    fn set_spatial(&mut self, mode: SpatialMode) -> bool {
        if !self.capability.supports_spatial_audio() {
            return false;
        }
        let value = match mode {
            SpatialMode::Off => 0u8,
            SpatialMode::Fixed => 1,
            SpatialMode::HeadTracking => 2,
            SpatialMode::Unknown => return false,
        };
        if !self.write_cmd(
            cmd::SET_SPATIAL_AUDIO,
            cmd::SET_SPATIAL_AUDIO_RESPONSE,
            &[value],
        ) {
            return false;
        }
        self.refresh_spatial();
        self.spatial == mode
    }

    fn set_eq_preset(&mut self, preset_id: u8) -> bool {
        if !self.capability.supports_command(cmd::SET_EQUALIZER)
            || !self.capability.supports_command(cmd::CURRENT_EQUALIZER)
        {
            return false;
        }
        if !self.write_cmd(cmd::SET_EQUALIZER, cmd::SET_EQUALIZER_RESPONSE, &[preset_id]) {
            return false;
        }
        self.refresh_eq();
        self.eq_current == Some(preset_id)
    }

    fn save_custom_eq(
        &mut self,
        id: u8,
        name: &str,
        frequencies: &[u16],
        gains: &[i8],
    ) -> bool {
        if !self.capability.supports_command(cmd::SET_EQUALIZER_ENTRY)
            || !self.capability.supports_command(cmd::EQUALIZER_ENTRIES)
        {
            return false;
        }
        let trimmed = name.trim();
        if !valid_custom_eq_name(trimmed) {
            return false;
        }
        if frequencies.is_empty()
            || frequencies.len() != gains.len()
            || frequencies != self.capability.custom_eq_freqs.as_slice()
        {
            return false;
        }
        if id == 0
            && self.capability.custom_eq_max > 0
            && self.custom_eq.len() >= self.capability.custom_eq_max as usize
        {
            return false;
        }
        let existing = self
            .custom_eq
            .iter()
            .find(|e| (id > 0 && e.id == id) || e.name == trimmed);
        let min_gain = existing.map(|e| e.min_gain).unwrap_or(-6);
        let max_gain = existing.map(|e| e.max_gain).unwrap_or(6);
        let clamped_gains: Vec<i8> = gains
            .iter()
            .map(|g| (*g).clamp(min_gain, max_gain))
            .collect();
        let entry = CustomEqEntry {
            id,
            name: trimmed.to_string(),
            selected: false,
            min_gain,
            max_gain,
            frequencies: frequencies.to_vec(),
            gains: clamped_gains,
        };
        let action = if id == 0 { 1u8 } else { 2u8 };
        let Some(payload) = encode_custom_eq_payload(action, &entry) else {
            return false;
        };
        if !self.write_cmd(
            cmd::SET_EQUALIZER_ENTRY,
            cmd::SET_EQUALIZER_ENTRY_RESPONSE,
            &payload,
        ) {
            return false;
        }
        self.refresh_custom_eq();
        if action == 1 || action == 2 {
            let saved_id = self
                .custom_eq
                .iter()
                .find(|e| e.name == trimmed && e.id > 0)
                .map(|e| e.id);
            if let Some(saved_id) = saved_id {
                return self.set_eq_preset(saved_id);
            }
            return false;
        }
        true
    }

    fn delete_custom_eq(
        &mut self,
        id: u8,
        name: &str,
        frequencies: &[u16],
        gains: &[i8],
    ) -> bool {
        if !self.capability.supports_command(cmd::SET_EQUALIZER_ENTRY)
            || !self.capability.supports_command(cmd::EQUALIZER_ENTRIES)
        {
            return false;
        }
        let existing = self
            .custom_eq
            .iter()
            .find(|e| (id > 0 && e.id == id) || e.name == name.trim())
            .cloned();
        let entry = match existing {
            Some(e) => e,
            None => CustomEqEntry {
                id,
                name: name.trim().to_string(),
                selected: false,
                min_gain: -6,
                max_gain: 6,
                frequencies: frequencies.to_vec(),
                gains: gains.to_vec(),
            },
        };
        if entry.frequencies.is_empty() || entry.frequencies.len() != entry.gains.len() {
            return false;
        }
        let Some(payload) = encode_custom_eq_payload(3, &entry) else {
            return false;
        };
        if !self.write_cmd(
            cmd::SET_EQUALIZER_ENTRY,
            cmd::SET_EQUALIZER_ENTRY_RESPONSE,
            &payload,
        ) {
            return false;
        }
        self.refresh_custom_eq();
        true
    }

    fn set_feature_id(&mut self, feature_id: u8, enabled: bool) -> bool {
        if !self.capability.supports_command(cmd::SET_FEATURE)
            || !self.features.contains_key(&feature_id)
        {
            return false;
        }
        if !self.write_cmd(
            cmd::SET_FEATURE,
            cmd::SET_FEATURE_RESPONSE,
            &feature_payload(feature_id, enabled),
        ) {
            return false;
        }
        self.refresh_features();
        self.features.get(&feature_id).copied() == Some(enabled)
    }

    fn resolve_game_mode_feature(&self) -> Option<u8> {
        if !self.capability.supports_feature("game-mode") {
            return None;
        }
        if self.capability.supports_feature("game-sound")
            && self.features.contains_key(&0x28)
        {
            return Some(0x28);
        }
        if self.features.contains_key(&0x06) {
            return Some(0x06);
        }
        if self.features.contains_key(&0x28) {
            return Some(0x28);
        }
        None
    }

    fn set_game_sound(&mut self, sound_type: u8, enabled: bool) -> bool {
        if !self.capability.supports_command(cmd::SET_GAME_SOUND)
            || !self.capability.supports_command(cmd::GAME_SOUND)
        {
            return false;
        }
        let payload = [if enabled { sound_type } else { 0 }, 1];
        if !self.write_cmd(
            cmd::SET_GAME_SOUND,
            cmd::SET_GAME_SOUND_RESPONSE,
            &payload,
        ) {
            return false;
        }
        self.refresh_game_sound();
        (self.game_sound_type.unwrap_or(0) > 0) == enabled
    }

    fn set_feature_by_key(&mut self, key: &str, enabled: bool) -> bool {
        match key {
            "dual_device" => self.set_feature_id(0x11, enabled),
            "voice_enhancement" => self.set_feature_id(0x09, enabled),
            "long_battery" => self.set_feature_id(0x17, enabled),
            "wear_detection" => self.set_feature_id(0x04, enabled),
            "hearing_enhancement" => {
                if !self.capability.supports_feature("hearing-enhancement")
                    || !self.capability.supports_command(cmd::HEARING_ENHANCEMENT)
                    || !self.capability.supports_command(cmd::SET_HEARING_ENHANCEMENT)
                {
                    return false;
                }
                self.set_feature_id(0x0B, enabled)
            }
            "game_mode" => {
                let Some(id) = self.resolve_game_mode_feature() else {
                    return false;
                };
                self.set_feature_id(id, enabled)
            }
            "game_sound" => {
                if enabled
                    && self.capability.game_sound_blocks_spatial()
                    && self.features.get(&0x1B).copied() == Some(true)
                    && !self.set_feature_id(0x1B, false)
                {
                    return false;
                }
                if enabled
                    && self.capability.game_sound_blocks_equalizer()
                    && !self.capability.eq_presets.is_empty()
                    && self.eq_current != Some(0)
                    && !self.set_eq_preset(0)
                {
                    return false;
                }
                if enabled {
                    let sound_type = self
                        .game_sound_type
                        .filter(|t| *t > 0)
                        .or(self.capability.preferred_game_sound_type)
                        .unwrap_or(1);
                    self.set_game_sound(sound_type, true)
                } else {
                    self.set_game_sound(0, false)
                }
            }
            "spatial_sound" => {
                if enabled
                    && self.capability.game_sound_blocks_spatial()
                    && self.game_sound_type.unwrap_or(0) > 0
                {
                    if !self.set_game_sound(0, false) {
                        return false;
                    }
                }
                self.set_feature_id(0x1B, enabled)
            }
            "bass_engine" => {
                if !self.capability.supports_feature("bass-engine")
                    || !self.capability.supports_command(cmd::SET_BASS_ENGINE)
                    || !self.capability.supports_command(cmd::BASS_ENGINE)
                {
                    return false;
                }
                let current = self.bass.unwrap_or(BassState {
                    minimum: 0,
                    maximum: 100,
                    current: 0,
                });
                let target = if enabled {
                    current.maximum
                } else {
                    current.minimum
                };
                let target_state = BassState {
                    current: target,
                    ..current
                };
                let payload = [
                    target_state.minimum,
                    target_state.maximum,
                    target_state.current,
                ];
                if !self.write_cmd(
                    cmd::SET_BASS_ENGINE,
                    cmd::SET_BASS_ENGINE_RESPONSE,
                    &payload,
                ) {
                    return false;
                }
                let Some(frame) = self.req(
                    cmd::BASS_ENGINE,
                    cmd::BASS_ENGINE_RESPONSE,
                    &[],
                    2000,
                ) else {
                    return false;
                };
                let Some(actual) = parse_bass(&frame.payload) else {
                    return false;
                };
                self.bass = Some(actual);
                self.features
                    .insert(0x1D, actual.current != actual.minimum);
                actual.current == target
            }
            _ => false,
        }
    }

    fn set_find(&mut self, enabled: bool) -> bool {
        if !self.capability.supports_feature("find-device")
            || !self.capability.supports_command(cmd::SET_FIND_DEVICE)
        {
            return false;
        }
        if !self.write_cmd(
            cmd::SET_FIND_DEVICE,
            cmd::SET_FIND_DEVICE_RESPONSE,
            &[if enabled { 1 } else { 0 }],
        ) {
            return false;
        }
        self.find_active = enabled;
        true
    }

    fn multi_operation(&mut self, op: &str, address: Option<&str>) -> bool {
        if !self.capability.supports_command(cmd::OPERATE_MULTI_DEVICE)
            || !self.capability.supports_command(cmd::MULTI_DEVICE_INFORMATION)
        {
            return false;
        }
        let Some(payload) = build_multi_operation(op, address) else {
            return false;
        };
        if !self.write_cmd(
            cmd::OPERATE_MULTI_DEVICE,
            cmd::OPERATE_MULTI_DEVICE_RESPONSE,
            &payload,
        ) {
            return false;
        }
        self.refresh_multi();
        if op == "automatic" || op == "priority" {
            self.refresh_priority();
        }
        true
    }

    fn poll_due(&mut self, interactive: bool) -> bool {
        let now = Instant::now();
        let mut changed = false;
        if self.pending_refresh_multi {
            self.pending_refresh_multi = false;
            changed |= self.refresh_multi();
            changed |= self.refresh_priority();
        }
        if self.pending_refresh_eq {
            self.pending_refresh_eq = false;
            changed |= self.refresh_custom_eq();
        }
        if now.duration_since(self.t_battery) >= Duration::from_secs(10)
            && !self.fresh(0x01, Duration::from_secs(10), now)
        {
            changed |= self.refresh_battery();
        }
        if !interactive {
            return changed;
        }
        if self.capability.supports_command(cmd::WEAR_STATUS)
            && now.duration_since(self.t_wear) >= Duration::from_secs(15)
            && !self.fresh(0x02, Duration::from_secs(15), now)
        {
            changed |= self.refresh_wear();
        }
        if self.capability.supports_command(cmd::NOISE_CANCELLATION)
            && now.duration_since(self.t_noise) >= Duration::from_secs(8)
            && !self.fresh(0x03, Duration::from_secs(8), now)
        {
            changed |= self.refresh_noise();
        }
        if now.duration_since(self.t_eq) >= Duration::from_secs(120) {
            changed |= self.refresh_eq();
            changed |= self.refresh_spatial();
            changed |= self.refresh_custom_eq();
            changed |= self.refresh_game_sound();
        }
        if now.duration_since(self.t_feature) >= Duration::from_secs(15) {
            changed |= self.refresh_features();
        }
        if now.duration_since(self.t_multi) >= Duration::from_secs(30) {
            changed |= self.refresh_multi();
            changed |= self.refresh_priority();
        }
        changed
    }
}

fn init_notifications_for_session(session: &mut Session) {
    session.init_notifications();
}

/// 连接总超时：超过后放弃本次连接，避免长时间占用连接线程。
const CONNECT_TOTAL_TIMEOUT: Duration = Duration::from_secs(15);

fn connect_device(
    candidate: &DeviceCandidate,
    settings: &Settings,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
) -> Result<Session, String> {
    let aborted = || cancel.load(Ordering::SeqCst) || Instant::now() >= deadline;
    let abort_err = || {
        if cancel.load(Ordering::SeqCst) {
            "连接已取消".to_string()
        } else {
            "连接超时".to_string()
        }
    };
    if aborted() {
        return Err(abort_err());
    }
    let allow_bare = bt::is_oppo_family_name(&candidate.name) || candidate.has_melody_service();
    let raw = bt::open_rfcomm_until(candidate.address, allow_bare, Some(&cancel), Some(deadline))?;
    if aborted() {
        raw.close();
        return Err(abort_err());
    }
    let link = Link::start(raw);
    let remaining = |cap_ms: u64| -> Duration {
        let left = deadline.saturating_duration_since(Instant::now());
        left.min(Duration::from_millis(cap_ms))
    };
    let product_id = link
        .request_until(
            cmd::PRODUCT_ID,
            cmd::PRODUCT_ID_RESPONSE,
            &[],
            remaining(1500),
            Some(&cancel),
            Some(deadline),
        )
        .and_then(|frame| parse_product_id(&frame.payload))
        .unwrap_or_default();
    let commands = link
        .request_until(
            cmd::CAPABILITIES,
            cmd::CAPABILITIES_RESPONSE,
            &[],
            remaining(1500),
            Some(&cancel),
            Some(deadline),
        )
        .map(|frame| parse_capabilities(&frame.payload))
        .unwrap_or_else(empty_capabilities);
    if aborted() {
        let mut link = link;
        link.close();
        return Err(abort_err());
    }
    if link.last_response_ms() == 0 {
        let mut link = link;
        link.close();
        return Err(format!(
            "OPPO 协议握手无应答，疑似非 OPPO 通道：{}",
            candidate.name
        ));
    }
    let manual = settings.manual_model.trim().to_string();
    let capability = load_capability(
        &product_id,
        &candidate.name,
        &commands,
        if manual.is_empty() { None } else { Some(manual.as_str()) },
    );
    let mut session = Session::new(
        link,
        candidate.address,
        candidate.name.clone(),
        product_id,
        capability,
        manual,
    );
    // 连接初始化阶段的请求同样可取消/受总超时约束。
    session.connect_cancel = Some(cancel.clone());
    session.connect_deadline = Some(deadline);
    init_notifications_for_session(&mut session);
    if aborted() {
        session.link.close();
        return Err(abort_err());
    }
    session.refresh_initial();
    if aborted() {
        session.link.close();
        return Err(abort_err());
    }
    session.connect_cancel = None;
    session.connect_deadline = None;
    Ok(session)
}

/// Toast 标题优先用识别出的耳机型号，未知型号回退到蓝牙设备名（与上游一致）。
fn session_title(session: &Session) -> String {
    if session.capability.known_model && !session.capability.model_name.is_empty() {
        session.capability.model_name.clone()
    } else if session.device_name.is_empty() {
        "OPPO 耳机".to_string()
    } else {
        session.device_name.clone()
    }
}

// ───────────────────────────── Worker

/// 已弹出的 Toast 进程：用于右下角堆叠定位与自动回收。
struct ToastEntry {
    child: Child,
    until: Instant,
    height: f32,
}

/// 后台连接任务：连接/SDP/握手在独立线程执行，Worker 主循环保持响应面板命令与断开操作。
struct ConnectingJob {
    rx: Receiver<Result<Session, String>>,
    cancel: Arc<AtomicBool>,
    address: u64,
    name: String,
}

struct Worker {
    cmd_rx: Receiver<WorkerCmd>,
    shared: Arc<SharedState>,
    settings: Arc<Mutex<Settings>>,
    host_log_tx: Sender<String>,
    data_dir: PathBuf,
    exe: PathBuf,
    session: Option<Session>,
    discovered: Vec<DeviceCandidate>,
    last_discovery: Instant,
    preferred_address: Option<u64>,
    requested_address: Option<u64>,
    paused_auto: bool,
    connecting: bool,
    connecting_job: Option<ConnectingJob>,
    fail_until: HashMap<u64, Instant>,
    next_connect_at: Instant,
    logs: VecDeque<String>,
    dirty: bool,
    revision: u64,
    quit: bool,
    last_saved_manual: String,
    toasts: Vec<ToastEntry>,
}

impl Worker {
    fn new(
        cmd_rx: Receiver<WorkerCmd>,
        shared: Arc<SharedState>,
        settings: Arc<Mutex<Settings>>,
        data_dir: PathBuf,
        host_log_tx: Sender<String>,
    ) -> Self {
        let mut w = Self {
            cmd_rx,
            shared,
            settings,
            host_log_tx,
            data_dir,
            exe: std::env::current_exe().unwrap_or_default(),
            session: None,
            discovered: Vec::new(),
            last_discovery: Instant::now() - Duration::from_secs(10),
            preferred_address: None,
            requested_address: None,
            paused_auto: false,
            connecting: false,
            connecting_job: None,
            fail_until: HashMap::new(),
            next_connect_at: Instant::now(),
            logs: VecDeque::new(),
            dirty: true,
            revision: 0,
            quit: false,
            last_saved_manual: String::new(),
            toasts: Vec::new(),
        };
        w.load_last_address();
        w.log("OPPO 耳机插件已启动");
        w
    }

    fn settings_snapshot(&self) -> Settings {
        self.settings
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    fn log(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        let _ = self.host_log_tx.send(text.clone());
        self.logs.push_back(text);
        while self.logs.len() > 80 {
            self.logs.pop_front();
        }
        self.dirty = true;
    }

    fn last_file(&self) -> PathBuf {
        self.data_dir.join("oppopods_last.json")
    }

    fn load_last_address(&mut self) {
        if let Ok(text) = std::fs::read_to_string(self.last_file()) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(addr) = v.get("address").and_then(Value::as_str) {
                    if let Ok(num) = u64::from_str_radix(addr, 16) {
                        self.preferred_address = Some(num);
                    }
                }
            }
        }
    }

    fn save_last_address(&self, address: u64) {
        let _ = std::fs::create_dir_all(&self.data_dir);
        let v = json!({ "address": format!("{address:012X}") });
        let _ = std::fs::write(self.last_file(), serde_json::to_string(&v).unwrap_or_default());
    }

    /// 回收已结束的 Toast 进程，并按剩余 Toast 高度算出新窗口的堆叠偏移。
    fn reap_toasts(&mut self) {
        let now = Instant::now();
        self.toasts.retain_mut(|t| {
            !matches!(t.child.try_wait(), Ok(Some(_)) | Err(_)) && now < t.until
        });
    }

    fn spawn_toast(&mut self, mut payload: ToastPayload) {
        self.reap_toasts();
        let settings = self.settings_snapshot();
        if payload.duration_ms == 0 {
            payload.duration_ms = settings.toast_ms;
        }
        let bottom_offset: f32 = self
            .toasts
            .iter()
            .map(|t| t.height + GAP)
            .sum();
        if let Some(child) = crate::toast::spawn(&self.exe, &payload, bottom_offset) {
            let secs = payload.duration_ms as f32 / 1000.0 + 1.0;
            self.toasts.push(ToastEntry {
                child,
                until: Instant::now() + Duration::from_secs_f32(secs),
                height: payload.kind.height(),
            });
        }
    }

    fn run(&mut self) {
        loop {
            match self.cmd_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(cmd) => {
                    self.handle_cmd(cmd);
                    while let Ok(cmd) = self.cmd_rx.try_recv() {
                        self.handle_cmd(cmd);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if self.quit {
                break;
            }
            self.tick();
            self.publish();
        }
        if let Some(mut session) = self.session.take() {
            session.link.close();
        }
        self.cancel_connecting();
        for entry in &mut self.toasts {
            let _ = entry.child.kill();
            let _ = entry.child.wait();
        }
        self.toasts.clear();
    }

    /// 取消正在进行的连接任务（连接线程会尽快自行收尾并关闭已建立的链路）。
    fn cancel_connecting(&mut self) {
        if let Some(job) = self.connecting_job.take() {
            job.cancel.store(true, Ordering::SeqCst);
        }
        self.connecting = false;
    }

    fn handle_cmd(&mut self, cmd: WorkerCmd) {
        match cmd {
            WorkerCmd::RefreshDevices => {
                self.paused_auto = false;
                self.requested_address = None;
                self.last_discovery = Instant::now() - Duration::from_secs(10);
                self.next_connect_at = Instant::now();
                self.dirty = true;
            }
            WorkerCmd::Connect(address) => {
                if let Ok(num) = u64::from_str_radix(address.trim(), 16) {
                    self.requested_address = Some(num);
                    self.preferred_address = Some(num);
                    self.paused_auto = false;
                    self.next_connect_at = Instant::now();
                    if self.connecting_job.as_ref().map(|j| j.address != num).unwrap_or(false) {
                        self.cancel_connecting();
                    }
                    if self
                        .session
                        .as_ref()
                        .map(|s| s.address != num)
                        .unwrap_or(false)
                    {
                        self.disconnect_session("切换设备");
                    }
                    self.dirty = true;
                }
            }
            WorkerCmd::Disconnect => {
                self.paused_auto = true;
                self.requested_address = None;
                self.cancel_connecting();
                if self.session.is_some() {
                    self.disconnect_session("已断开连接");
                }
                self.dirty = true;
            }
            WorkerCmd::PanelCommand(v) => self.handle_panel_command(v),
            WorkerCmd::Shutdown => {
                self.cancel_connecting();
                self.quit = true;
            }
        }
    }

    fn handle_panel_command(&mut self, v: Value) {
        let cmd_name = v.get("cmd").and_then(Value::as_str).unwrap_or("");
        let args = v.get("args").cloned().unwrap_or(Value::Null);
        match cmd_name {
            "refresh" => {
                self.paused_auto = false;
                self.requested_address = None;
                self.last_discovery = Instant::now() - Duration::from_secs(10);
                self.next_connect_at = Instant::now();
                self.fail_until.clear();
                self.dirty = true;
            }
            "connect" => {
                if let Some(addr) = args.get("address").and_then(Value::as_str) {
                    self.handle_cmd(WorkerCmd::Connect(addr.to_string()));
                }
            }
            "disconnect" => {
                self.handle_cmd(WorkerCmd::Disconnect);
            }
            "set_noise" => {
                let idx = args.get("protocol_index").and_then(Value::as_u64).unwrap_or(999);
                if idx <= u8::MAX as u64 {
                    let ok = self
                        .session
                        .as_mut()
                        .map(|s| s.set_noise_protocol(idx as u8))
                        .unwrap_or(false);
                    self.log(if ok { "降噪模式已切换" } else { "降噪切换失败" });
                }
            }
            "set_spatial" => {
                let mode = match args.get("mode").and_then(Value::as_str) {
                    Some("off") => Some(SpatialMode::Off),
                    Some("fixed") => Some(SpatialMode::Fixed),
                    Some("head_tracking") => Some(SpatialMode::HeadTracking),
                    _ => None,
                };
                if let Some(mode) = mode {
                    let ok = self
                        .session
                        .as_mut()
                        .map(|s| s.set_spatial(mode))
                        .unwrap_or(false);
                    self.log(if ok { "空间音频已切换" } else { "空间音频切换失败" });
                }
            }
            "set_eq" => {
                if let Some(id) = args.get("preset_id").and_then(Value::as_u64) {
                    if id <= u8::MAX as u64 {
                        let ok = self
                            .session
                            .as_mut()
                            .map(|s| s.set_eq_preset(id as u8))
                            .unwrap_or(false);
                        self.log(if ok { "均衡器已切换" } else { "均衡器切换失败" });
                    }
                }
            }
            "set_feature" => {
                let key = args.get("key").and_then(Value::as_str).unwrap_or("");
                let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                if !key.is_empty() {
                    let ok = self
                        .session
                        .as_mut()
                        .map(|s| s.set_feature_by_key(key, enabled))
                        .unwrap_or(false);
                    self.log(format!(
                        "功能「{}」{}",
                        feature_label(key),
                        if ok { "已更新" } else { "更新失败" }
                    ));
                }
            }
            "toggle_find" => {
                let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                let ok = self
                    .session
                    .as_mut()
                    .map(|s| s.set_find(enabled))
                    .unwrap_or(false);
                self.log(if ok {
                    if enabled { "开始查找耳机" } else { "停止查找耳机" }
                } else {
                    "查找耳机失败"
                });
            }
            "save_custom_eq" => {
                let id = args.get("id").and_then(Value::as_u64).unwrap_or(0) as u8;
                let name = args.get("name").and_then(Value::as_str).unwrap_or("");
                let frequencies: Vec<u16> = args
                    .get("frequencies")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_u64)
                            .map(|n| n as u16)
                            .collect()
                    })
                    .unwrap_or_default();
                let gains: Vec<i8> = args
                    .get("gains")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_i64)
                            .map(|n| n.clamp(-12, 12) as i8)
                            .collect()
                    })
                    .unwrap_or_default();
                let ok = self
                    .session
                    .as_mut()
                    .map(|s| s.save_custom_eq(id, name, &frequencies, &gains))
                    .unwrap_or(false);
                self.log(if ok { "自定义均衡器已保存" } else { "自定义均衡器保存失败" });
            }
            "delete_custom_eq" => {
                let id = args.get("id").and_then(Value::as_u64).unwrap_or(0) as u8;
                let name = args.get("name").and_then(Value::as_str).unwrap_or("");
                let frequencies: Vec<u16> = args
                    .get("frequencies")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_u64)
                            .map(|n| n as u16)
                            .collect()
                    })
                    .unwrap_or_default();
                let gains: Vec<i8> = args
                    .get("gains")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_i64)
                            .map(|n| n.clamp(-12, 12) as i8)
                            .collect()
                    })
                    .unwrap_or_default();
                let ok = self
                    .session
                    .as_mut()
                    .map(|s| s.delete_custom_eq(id, name, &frequencies, &gains))
                    .unwrap_or(false);
                self.log(if ok { "自定义均衡器已删除" } else { "自定义均衡器删除失败" });
            }
            "multi_op" => {
                let op = args.get("op").and_then(Value::as_str).unwrap_or("");
                let address = args.get("address").and_then(Value::as_str);
                let ok = self
                    .session
                    .as_mut()
                    .map(|s| s.multi_operation(op, address))
                    .unwrap_or(false);
                self.log(if ok { "多设备操作已完成" } else { "多设备操作失败" });
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn tick(&mut self) {
        self.reap_toasts();
        let settings = self.settings_snapshot();
        let interactive = self.shared.is_interactive();
        self.poll_connecting(&settings);
        if let Some(mut session) = self.session.take() {
            // 手动型号覆盖变化时重载能力
            if session.manual_model != settings.manual_model {
                session.manual_model = settings.manual_model.clone();
                let cap = load_capability(
                    &session.product_id,
                    &session.device_name,
                    &session.capability.commands,
                    if settings.manual_model.is_empty() {
                        None
                    } else {
                        Some(settings.manual_model.as_str())
                    },
                );
                session.capability = cap;
                self.dirty = true;
            }
            let events: Vec<LinkInbound> = session.link.inbound_rx.try_iter().collect();
            let mut closed = false;
            for ev in events {
                match ev {
                    LinkInbound::Frame(frame) => {
                        session.apply_frame(frame);
                        self.dirty = true;
                    }
                    LinkInbound::Closed => closed = true,
                }
            }
            if closed || session.link.is_closed() {
                self.finish_disconnect(session, "连接已断开");
            } else {
                if session.poll_due(interactive) {
                    self.dirty = true;
                }
                if session.link.is_closed() {
                    self.finish_disconnect(session, "连接已断开");
                } else {
                    // 即使没有 0x01 通知（首帧/轮询刷新拿到电量），也要检查连接/低电量提醒。
                    self.maybe_show_connect_toast(&mut session, &settings);
                    self.check_low_battery(&mut session, &settings);
                    self.session = Some(session);
                }
            }
        } else {
            let now = Instant::now();
            if now.duration_since(self.last_discovery) >= Duration::from_secs(3) {
                self.discover();
            }
            self.try_auto_connect(&settings);
        }
        let _ = self.last_saved_manual;
    }

    /// 轮询后台连接任务结果；不阻塞 Worker 主循环。
    fn poll_connecting(&mut self, settings: &Settings) {
        let Some(job) = self.connecting_job.as_ref() else {
            return;
        };
        match job.rx.try_recv() {
            Ok(result) => {
                let job = self.connecting_job.take().expect("connecting job");
                self.connecting = false;
                match result {
                    Ok(mut session) => {
                        if job.cancel.load(Ordering::SeqCst) || self.quit {
                            session.link.close();
                            self.dirty = true;
                            return;
                        }
                        if session.capability.known_model {
                            self.log(format!(
                                "已连接 {}（识别型号：{}）",
                                job.name, session.capability.model_name
                            ));
                        } else {
                            self.log(format!("已连接 {}（型号未识别）", job.name));
                        }
                        self.maybe_show_connect_toast(&mut session, settings);
                        self.check_low_battery(&mut session, settings);
                        self.session = Some(session);
                        self.preferred_address = Some(job.address);
                        if self.requested_address == Some(job.address) {
                            self.requested_address = None;
                        }
                        self.fail_until.remove(&job.address);
                        self.save_last_address(job.address);
                        self.dirty = true;
                    }
                    Err(err) => {
                        if job.cancel.load(Ordering::SeqCst) {
                            self.dirty = true;
                            return;
                        }
                        self.log(err);
                        self.fail_until
                            .insert(job.address, Instant::now() + Duration::from_secs(5));
                        self.next_connect_at = Instant::now() + Duration::from_millis(800);
                        if self.requested_address == Some(job.address) {
                            // 用户指定设备连接失败后清掉请求，避免反复重试
                            self.requested_address = None;
                        }
                        self.dirty = true;
                    }
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(job) = self.connecting_job.take() {
                    self.connecting = false;
                    if !job.cancel.load(Ordering::SeqCst) && !self.quit {
                        self.log(format!("连接线程异常结束：{}", job.name));
                        self.next_connect_at = Instant::now() + Duration::from_millis(800);
                    }
                    self.dirty = true;
                }
            }
        }
    }

    /// 连接后拿到首帧电量时弹一次「已连接」Toast（型号 + 三格电量，对齐上游 ToastManager）。
    fn maybe_show_connect_toast(&mut self, session: &mut Session, settings: &Settings) {
        if session.toast_shown || !settings.connect_toast {
            return;
        }
        let b = session.battery;
        if b.0.is_none() && b.1.is_none() && b.2.is_none() {
            return;
        }
        session.toast_shown = true;
        self.spawn_toast(ToastPayload {
            kind: ToastKind::Battery,
            title: session_title(session),
            duration_ms: settings.toast_ms,
            left: b.0,
            right: b.1,
            case: b.2,
        });
    }

    fn check_low_battery(&mut self, session: &mut Session, settings: &Settings) {
        if !settings.low_battery_toast {
            return;
        }
        let threshold = settings.low_battery_threshold;
        let parts = [session.battery.0, session.battery.1, session.battery.2];
        let mut min_pct: Option<u8> = None;
        for (i, level) in parts.iter().enumerate() {
            match level {
                Some(level) if level.percent <= threshold && !level.charging => {
                    if !session.low_notified[i] {
                        session.low_notified[i] = true;
                        min_pct = Some(min_pct.map_or(level.percent, |m: u8| m.min(level.percent)));
                    }
                }
                // 电量回到阈值以上、开始充电或电量变成 None 时复位，便于再次低于阈值时重新提醒。
                _ => session.low_notified[i] = false,
            }
        }
        let Some(min_pct) = min_pct else { return };
        let kind = if min_pct <= 10 {
            ToastKind::CriticalBattery
        } else {
            ToastKind::LowBattery
        };
        self.spawn_toast(ToastPayload {
            kind,
            title: session_title(session),
            duration_ms: settings.toast_ms,
            left: session.battery.0,
            right: session.battery.1,
            case: session.battery.2,
        });
    }

    fn discover(&mut self) {
        self.last_discovery = Instant::now();
        let all = bt::list_connected_devices();
        let filtered: Vec<DeviceCandidate> = all
            .into_iter()
            .filter(bt::is_oppo_candidate)
            .collect();
        if self.discovered.len() != filtered.len()
            || self
                .discovered
                .iter()
                .zip(filtered.iter())
                .any(|(a, b)| a.address != b.address || a.name != b.name)
        {
            self.discovered = filtered;
            self.dirty = true;
        }
    }

    fn try_auto_connect(&mut self, settings: &Settings) {
        // 已有连接任务在跑时不叠加启动新的连接线程。
        if self.connecting_job.is_some() {
            return;
        }
        let now = Instant::now();
        if now < self.next_connect_at {
            return;
        }
        if self.requested_address.is_none() {
            if !settings.auto_connect || self.paused_auto {
                return;
            }
        }
        if self.discovered.is_empty() {
            return;
        }
        let target_address = if let Some(req) = self.requested_address {
            if self.discovered.iter().any(|d| d.address == req) {
                Some(req)
            } else {
                // 强制刷新一次发现再判断
                if now.duration_since(self.last_discovery) >= Duration::from_millis(500) {
                    self.discover();
                }
                if self.discovered.iter().any(|d| d.address == req) {
                    Some(req)
                } else {
                    self.log("未在已配对的蓝牙设备中找到所选耳机");
                    self.requested_address = None;
                    None
                }
            }
        } else {
            let pick = self
                .preferred_address
                .filter(|addr| {
                    self.discovered.iter().any(|d| d.address == *addr)
                        && self
                            .fail_until
                            .get(addr)
                            .map(|t| now >= *t)
                            .unwrap_or(true)
                })
                .or_else(|| {
                    self.discovered
                        .iter()
                        .find(|d| {
                            self.fail_until
                                .get(&d.address)
                                .map(|t| now >= *t)
                                .unwrap_or(true)
                        })
                        .map(|d| d.address)
                });
            pick
        };
        let Some(address) = target_address else {
            // 所有候选都在冷却期
            self.next_connect_at = now + Duration::from_millis(800);
            return;
        };
        let Some(candidate) = self.discovered.iter().find(|d| d.address == address).cloned()
        else {
            return;
        };
        self.connecting = true;
        self.dirty = true;
        self.publish_now();
        self.log(format!(
            "正在连接 {}（{}）…",
            candidate.name,
            candidate.hex_address()
        ));
        // 连接（含 SDP、多通道重试、握手与初始刷新）放到独立线程，Worker 主循环保持响应。
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = cancel.clone();
        let (tx, rx) = mpsc::channel::<Result<Session, String>>();
        let candidate_thread = candidate.clone();
        let settings_thread = settings.clone();
        let spawn_ok = std::thread::Builder::new()
            .name("oppo-connect".into())
            .spawn(move || {
                let deadline = Instant::now() + CONNECT_TOTAL_TIMEOUT;
                let result = connect_device(&candidate_thread, &settings_thread, cancel_thread.clone(), deadline);
                if cancel_thread.load(Ordering::SeqCst) {
                    if let Ok(mut session) = result {
                        session.link.close();
                    }
                    let _ = tx.send(Err("连接已取消".into()));
                } else if let Err(err) = tx.send(result) {
                    // Worker 已丢弃接收端（例如切换/断开），关闭已建立的链路避免泄漏。
                    if let Ok(mut session) = err.0 {
                        session.link.close();
                    }
                }
            })
            .is_ok();
        if !spawn_ok {
            self.connecting = false;
            self.log("启动连接线程失败");
            self.next_connect_at = Instant::now() + Duration::from_millis(800);
            self.dirty = true;
            return;
        }
        self.connecting_job = Some(ConnectingJob {
            rx,
            cancel,
            address,
            name: candidate.name,
        });
    }

    fn disconnect_session(&mut self, reason: &str) {
        if let Some(session) = self.session.take() {
            self.finish_disconnect(session, reason);
        } else {
            self.cancel_connecting();
            self.next_connect_at = Instant::now() + Duration::from_secs(2);
            self.dirty = true;
        }
    }

    fn finish_disconnect(&mut self, mut session: Session, reason: &str) {
        session.link.close();
        let settings = self.settings_snapshot();
        let name = session.device_name.clone();
        self.log(format!("连接断开：{name}（{reason}）"));
        if settings.connect_toast && reason != "切换设备" {
            self.spawn_toast(ToastPayload {
                kind: ToastKind::Disconnected,
                title: name.clone(),
                duration_ms: settings.toast_ms,
                left: None,
                right: None,
                case: None,
            });
        }
        self.connecting = false;
        self.next_connect_at = Instant::now() + Duration::from_secs(2);
        self.dirty = true;
    }

    fn publish_now(&mut self) {
        let snap = self.build_snapshot();
        if let Ok(value) = serde_json::to_value(&snap) {
            if let Ok(mut guard) = self.shared.snapshot.lock() {
                *guard = value;
            }
            self.revision += 1;
            self.shared.revision.store(self.revision, Ordering::SeqCst);
        }
        self.dirty = false;
    }

    fn publish(&mut self) {
        if self.dirty {
            self.publish_now();
        }
    }

    fn build_snapshot(&self) -> Value {
        let settings = self.settings_snapshot();
        let devices: Vec<Value> = self
            .discovered
            .iter()
            .map(|d| {
                json!({
                    "address": d.hex_address(),
                    "name": d.name,
                    "connected": d.connected,
                })
            })
            .collect();
        let active_address = self
            .session
            .as_ref()
            .map(|s| format!("{:012X}", s.address))
            .or_else(|| self.preferred_address.map(|a| format!("{a:012X}")))
            .unwrap_or_default();
        let logs: Vec<String> = self
            .logs
            .iter()
            .rev()
            .take(40)
            .rev()
            .cloned()
            .collect();
        let Some(session) = self.session.as_ref() else {
            let status_text = if self.connecting {
                "正在连接…"
            } else if self.discovered.is_empty() {
                "未发现已配对的 OPPO / OnePlus / realme 耳机"
            } else {
                "未连接"
            };
            return json!({
                "connected": false,
                "connecting": self.connecting,
                "status_text": status_text,
                "device_name": "",
                "address": active_address,
                "identity": { "product_id": "", "model_name": "", "known_model": false, "firmware": null, "codec": null },
                "battery": { "left": null, "right": null, "case": null },
                "wear": { "left": "unknown", "right": "unknown" },
                "noise": { "mode": "Unknown", "mode_label": "未知", "smart_level": null },
                "noise_options": [],
                "spatial": { "mode": "unknown", "supported": false, "legacy_supported": false },
                "eq": { "supported": false, "custom_supported": false, "preset_id": null, "preset_name": null, "presets": [], "entries": [], "frequencies": [], "min_gain": -6, "max_gain": 6, "max_presets": 0 },
                "controls": [],
                "find_active": false,
                "multi": { "supported": false, "devices": [], "automatic": true, "priority_address": null },
                "devices": devices,
                "active_address": active_address,
                "logs": logs,
                "settings": { "manual_model": settings.manual_model, "auto_connect": settings.auto_connect },
                "revision": self.revision,
            });
        };
        let cap = &session.capability;
        let model_name = if cap.known_model {
            cap.model_name.clone()
        } else {
            session.device_name.clone()
        };
        let (left, right) = (session.wear_left, session.wear_right);
        let presets: Vec<Value> = cap
            .eq_presets
            .iter()
            .map(|(id, name)| json!({ "id": id, "name": name }))
            .collect();
        let noise_mode_key = session.noise_mode.key();
        let mut controls = Vec::new();
        let spatial_sound_on = session.features.get(&0x1B).copied().unwrap_or(false);
        let game_sound_on = session.game_sound_type.unwrap_or(0) > 0;
        let blocks_spatial = cap.game_sound_blocks_spatial();
        let blocks_eq = cap.game_sound_blocks_equalizer();
        // 通用功能开关
        let add_switch = |controls: &mut Vec<Value>, key: &str, label: &str, visible: bool, value: bool, enabled: bool| {
            if visible {
                controls.push(json!({
                    "key": key, "label": label, "kind": "switch",
                    "value": value, "enabled": enabled,
                }));
            }
        };
        let state_has = |id: u8| session.features.contains_key(&id);
        add_switch(
            &mut controls,
            "dual_device",
            "双设备连接",
            cap.supports_feature("dual-device")
                && cap.supports_command(cmd::SET_FEATURE)
                && state_has(0x11),
            session.features.get(&0x11).copied().unwrap_or(false),
            true,
        );
        add_switch(
            &mut controls,
            "game_mode",
            "游戏模式",
            cap.supports_feature("game-mode")
                && cap.supports_command(cmd::SET_FEATURE)
                && (state_has(0x28) || state_has(0x06)),
            session
                .game_enabled
                .or_else(|| {
                    session
                        .features
                        .get(&0x28)
                        .copied()
                        .or_else(|| session.features.get(&0x06).copied())
                })
                .unwrap_or(false),
            true,
        );
        let game_sound_visible =
            cap.supports_feature("game-sound") && cap.supports_command(cmd::SET_GAME_SOUND);
        add_switch(
            &mut controls,
            "game_sound",
            "游戏音效",
            game_sound_visible,
            game_sound_on,
            !spatial_sound_on || !blocks_spatial,
        );
        let spatial_sound_visible = cap.supports_feature("spatial-sound")
            && cap.supports_command(cmd::SET_FEATURE)
            && state_has(0x1B);
        add_switch(
            &mut controls,
            "spatial_sound",
            "空间音效",
            spatial_sound_visible,
            spatial_sound_on,
            !game_sound_on || !blocks_spatial,
        );
        add_switch(
            &mut controls,
            "bass_engine",
            "低音引擎",
            cap.supports_feature("bass-engine")
                && cap.supports_command(cmd::SET_BASS_ENGINE)
                && (state_has(0x1D) || session.bass.is_some()),
            session.features.get(&0x1D).copied().unwrap_or_else(|| {
                session
                    .bass
                    .map(|b| b.current != b.minimum)
                    .unwrap_or(false)
            }),
            true,
        );
        add_switch(
            &mut controls,
            "voice_enhancement",
            "人声增强",
            cap.supports_feature("voice-enhancement")
                && cap.supports_command(cmd::SET_FEATURE)
                && state_has(0x09),
            session.features.get(&0x09).copied().unwrap_or(false),
            true,
        );
        let hearing_visible = cap.supports_feature("hearing-enhancement")
            && cap.supports_command(cmd::HEARING_ENHANCEMENT)
            && cap.supports_command(cmd::SET_HEARING_ENHANCEMENT)
            && state_has(0x0B);
        add_switch(
            &mut controls,
            "hearing_enhancement",
            "听力增强",
            hearing_visible,
            session.features.get(&0x0B).copied().unwrap_or(false),
            cap.supports_command(cmd::SET_FEATURE),
        );
        add_switch(
            &mut controls,
            "long_battery",
            "长续航模式",
            cap.supports_feature("long-battery")
                && cap.supports_command(cmd::SET_FEATURE)
                && state_has(0x17),
            session.features.get(&0x17).copied().unwrap_or(false),
            true,
        );
        add_switch(
            &mut controls,
            "wear_detection",
            "佩戴检测",
            cap.supports_feature("wear-detection")
                && cap.supports_command(cmd::SET_FEATURE)
                && state_has(0x04),
            session.features.get(&0x04).copied().unwrap_or(false),
            true,
        );
        if cap.supports_feature("find-device") && cap.supports_command(cmd::SET_FIND_DEVICE) {
            controls.push(json!({
                "key": "find_device",
                "label": if session.find_active { "停止查找耳机" } else { "查找耳机" },
                "kind": "action",
                "value": session.find_active,
                "enabled": true,
            }));
        }
        let multi_supported = cap.supports_command(cmd::MULTI_DEVICE_INFORMATION)
            || cap.supports_command(cmd::OPERATE_MULTI_DEVICE);
        json!({
            "connected": true,
            "connecting": false,
            "status_text": "已连接",
            "device_name": session.device_name,
            "address": format!("{:012X}", session.address),
            "identity": {
                "product_id": session.product_id,
                "model_name": model_name,
                "known_model": cap.known_model,
                "firmware": session.firmware,
                "codec": session.codec,
            },
            "battery": {
                "left": session.battery.0,
                "right": session.battery.1,
                "case": session.battery.2,
            },
            "wear": { "left": left, "right": right },
            "noise": {
                "mode": noise_mode_key,
                "mode_label": session.noise_mode.label(),
                "smart_level": session.noise_smart.map(|m| m.key()),
                "smart_level_label": session.noise_smart.map(|m| m.label()),
            },
            "noise_options": noise_options(cap),
            "spatial": {
                "mode": match session.spatial {
                    SpatialMode::Off => "off",
                    SpatialMode::Fixed => "fixed",
                    SpatialMode::HeadTracking => "head_tracking",
                    _ => "unknown",
                },
                "supported": cap.supports_spatial_audio(),
                "legacy_supported": spatial_sound_visible,
            },
            "eq": {
                "supported": cap.supports_command(cmd::SET_EQUALIZER) && cap.supports_command(cmd::CURRENT_EQUALIZER),
                "custom_supported": cap.supports_custom_eq(),
                "preset_id": session.eq_current,
                "preset_name": session.eq_current.and_then(|id| cap.eq_preset_name(id)),
                "presets": presets,
                "entries": session.custom_eq,
                "frequencies": cap.custom_eq_freqs,
                "min_gain": -6,
                "max_gain": 6,
                "max_presets": cap.custom_eq_max,
                "blocks_equalizer": blocks_eq && game_sound_on,
            },
            "controls": controls,
            "find_active": session.find_active,
            "multi": {
                "supported": multi_supported,
                "can_operate": cap.supports_command(cmd::OPERATE_MULTI_DEVICE)
                    && cap.supports_command(cmd::MULTI_DEVICE_INFORMATION),
                "devices": session.multi,
                "automatic": session.multi_automatic,
                "priority_address": session.multi_priority,
            },
            "devices": devices,
            "active_address": active_address,
            "logs": logs,
            "settings": { "manual_model": settings.manual_model, "auto_connect": settings.auto_connect },
            "revision": self.revision,
        })
    }
}

impl DeviceCandidate {
    fn hex_address(&self) -> String {
        format!("{:012X}", self.address)
    }
}

pub fn feature_label(key: &str) -> &'static str {
    match key {
        "dual_device" => "双设备连接",
        "game_mode" => "游戏模式",
        "game_sound" => "游戏音效",
        "spatial_sound" => "空间音效",
        "bass_engine" => "低音引擎",
        "voice_enhancement" => "人声增强",
        "hearing_enhancement" => "听力增强",
        "long_battery" => "长续航模式",
        "wear_detection" => "佩戴检测",
        "find_device" => "查找耳机",
        _ => "功能",
    }
}
