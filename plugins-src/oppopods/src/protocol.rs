//! OPPO Melody 协议帧编解码与各功能负载解析/构造（按上游 C# 实现重写）。

use std::collections::{BTreeMap, HashSet};

use serde::Serialize;

use crate::models::{Capability, NoiseMode};

pub mod cmd {
    pub const CAPABILITIES: u16 = 0x0100;
    pub const MTU: u16 = 0x0101;
    pub const VENDOR_ID: u16 = 0x0102;
    pub const PRODUCT_ID: u16 = 0x0103;
    pub const COLOR_ID: u16 = 0x010B;
    pub const FIRMWARE_VERSION: u16 = 0x0105;
    pub const BATTERY: u16 = 0x0106;
    pub const WEAR_STATUS: u16 = 0x0109;
    pub const NOISE_CANCELLATION: u16 = 0x010C;
    pub const FEATURE_STATES: u16 = 0x010D;
    pub const CURRENT_EQUALIZER: u16 = 0x010F;
    pub const HEARING_ENHANCEMENT: u16 = 0x0115;
    pub const SPATIAL_AUDIO: u16 = 0x012A;
    pub const BASS_ENGINE: u16 = 0x0124;
    pub const MULTI_DEVICE_INFORMATION: u16 = 0x0112;
    pub const CODEC: u16 = 0x0114;
    pub const MULTI_DEVICE_PRIORITY: u16 = 0x0132;
    pub const EQUALIZER_ENTRIES: u16 = 0x0122;
    pub const GAME_SOUND: u16 = 0x012B;

    pub const SET_FEATURE: u16 = 0x0403;
    pub const SET_NOISE_CANCELLATION: u16 = 0x0404;
    pub const SET_EQUALIZER: u16 = 0x0406;
    pub const SET_HEARING_ENHANCEMENT: u16 = 0x040D;
    pub const SET_BASS_ENGINE: u16 = 0x041B;
    pub const SET_FIND_DEVICE: u16 = 0x0400;
    pub const SET_SPATIAL_AUDIO: u16 = 0x0422;
    pub const OPERATE_MULTI_DEVICE: u16 = 0x0429;
    pub const SET_EQUALIZER_ENTRY: u16 = 0x0418;
    pub const SET_GAME_SOUND: u16 = 0x0423;

    pub const CAPABILITIES_RESPONSE: u16 = 0x8100;
    pub const PRODUCT_ID_RESPONSE: u16 = 0x8103;
    pub const FIRMWARE_VERSION_RESPONSE: u16 = 0x8105;
    pub const BATTERY_RESPONSE: u16 = 0x8106;
    pub const WEAR_STATUS_RESPONSE: u16 = 0x8109;
    pub const NOISE_CANCELLATION_RESPONSE: u16 = 0x810C;
    pub const FEATURE_STATES_RESPONSE: u16 = 0x810D;
    pub const CURRENT_EQUALIZER_RESPONSE: u16 = 0x810F;
    pub const HEARING_ENHANCEMENT_RESPONSE: u16 = 0x8115;
    pub const BASS_ENGINE_RESPONSE: u16 = 0x8124;
    pub const SPATIAL_AUDIO_RESPONSE: u16 = 0x812A;
    pub const MULTI_DEVICE_INFORMATION_RESPONSE: u16 = 0x8112;
    pub const CODEC_RESPONSE: u16 = 0x8114;
    pub const MULTI_DEVICE_PRIORITY_RESPONSE: u16 = 0x8132;
    pub const EQUALIZER_ENTRIES_RESPONSE: u16 = 0x8122;
    pub const GAME_SOUND_RESPONSE: u16 = 0x812B;

    pub const SET_FEATURE_RESPONSE: u16 = 0x8403;
    pub const SET_NOISE_CANCELLATION_RESPONSE: u16 = 0x8404;
    pub const SET_EQUALIZER_RESPONSE: u16 = 0x8406;
    pub const SET_HEARING_ENHANCEMENT_RESPONSE: u16 = 0x840D;
    pub const SET_BASS_ENGINE_RESPONSE: u16 = 0x841B;
    pub const SET_FIND_DEVICE_RESPONSE: u16 = 0x8400;
    pub const SET_SPATIAL_AUDIO_RESPONSE: u16 = 0x8422;
    pub const OPERATE_MULTI_DEVICE_RESPONSE: u16 = 0x8429;
    pub const SET_EQUALIZER_ENTRY_RESPONSE: u16 = 0x8418;
    pub const SET_GAME_SOUND_RESPONSE: u16 = 0x8423;

    pub const NOTIFICATION_CAPABILITIES: u16 = 0x0200;
    pub const REGISTER_NOTIFICATION: u16 = 0x0201;
    pub const NOTIFICATION_EVENT: u16 = 0x0204;
    pub const EQUALIZER_CHANGED_NOTIFICATION: u16 = 0x0504;
    pub const REGISTER_NOTIFICATIONS: u16 = 0x0205;
    pub const NOTIFICATION_CAPABILITIES_RESPONSE: u16 = 0x8200;
    pub const REGISTER_NOTIFICATION_RESPONSE: u16 = 0x8201;
    pub const NOTIFICATION_EVENT_RESPONSE: u16 = 0x8202;
    pub const REGISTER_NOTIFICATIONS_RESPONSE: u16 = 0x8205;
}

pub const FEATURE_WATCHDOG: &str = "watchdog";

#[derive(Clone, Debug)]
pub struct Frame {
    pub command: u16,
    pub payload: Vec<u8>,
}

#[derive(Default)]
pub struct FrameCodec {
    buffer: Vec<u8>,
}

/// 帧头 7 字节 + 负载；帧体长度字段是 u8，总长不能超过 255。
pub const MAX_FRAME_BODY_LEN: usize = u8::MAX as usize;
pub const MAX_FRAME_PAYLOAD_LEN: usize = MAX_FRAME_BODY_LEN - 7;
/// 自定义 EQ 名称最大字符数（与面板输入框 char_limit 一致）。
pub const MAX_CUSTOM_EQ_NAME_CHARS: usize = 24;

impl FrameCodec {
    /// 带长度校验的编码：负载超过 248 字节时返回 None，避免 u8 长度回绕。
    pub fn try_encode(command: u16, payload: &[u8]) -> Option<Vec<u8>> {
        if payload.len() > MAX_FRAME_PAYLOAD_LEN {
            return None;
        }
        let body_len = 7 + payload.len();
        let mut frame = Vec::with_capacity(body_len + 2);
        frame.push(0xAA);
        frame.push(body_len as u8);
        frame.push(0);
        frame.push(0);
        frame.extend_from_slice(&command.to_le_bytes());
        frame.push(0xF0);
        frame.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        frame.extend_from_slice(payload);
        Some(frame)
    }

    pub fn encode(command: u16, payload: &[u8]) -> Vec<u8> {
        Self::try_encode(command, payload).unwrap_or_default()
    }

    pub fn decode(&mut self, bytes: &[u8]) -> Vec<Frame> {
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        loop {
            let Some(header_index) = self.buffer.iter().position(|b| *b == 0xAA) else {
                self.buffer.clear();
                break;
            };
            if header_index > 0 {
                self.buffer.drain(..header_index);
            }
            if self.buffer.len() < 2 {
                break;
            }
            let frame_len = self.buffer[1] as usize + 2;
            if frame_len < 9 {
                self.buffer.remove(0);
                continue;
            }
            if self.buffer.len() < frame_len {
                break;
            }
            let frame: Vec<u8> = self.buffer.drain(..frame_len).collect();
            let command = u16::from_le_bytes([frame[4], frame[5]]);
            let payload_len = u16::from_le_bytes([frame[7], frame[8]]) as usize;
            let payload_len = payload_len.min(frame.len().saturating_sub(9));
            frames.push(Frame {
                command,
                payload: frame[9..9 + payload_len].to_vec(),
            });
        }
        frames
    }
}

const ALWAYS_SUPPORTED: &[u16] = &[
    0x0100, 0x0101, 0x0102, 0x0103, 0x0104, 0x010B, 0x0F00, 0x0F04, 0x010D, 0x0F03, 0x0106,
];

/// Melody V16 能力位图映射（bit0..bit66）。
const CAPABILITY_BITS: &[(u8, &[u16])] = &[
    (0, &[0x0105]),
    (1, &[0x0106]),
    (2, &[0x0107]),
    (3, &[0x0108, 0x0401, 0x0416]),
    (4, &[0x0109]),
    (5, &[0x0400]),
    (6, &[0x0402]),
    (7, &[0x0403]),
    (8, &[0x010C, 0x0404]),
    (9, &[0x0405]),
    (10, &[0x0406, 0x010F]),
    (11, &[0x0407]),
    (13, &[0x0408]),
    (14, &[0x0409]),
    (17, &[0x0114]),
    (19, &[0x040E, 0x040D, 0x0115, 0x0116]),
    (20, &[0x040F]),
    (21, &[0x0410, 0x0119]),
    (22, &[0x0205]),
    (23, &[0x0F00]),
    (25, &[0x0118, 0x0411]),
    (26, &[0x011A, 0x0412]),
    (27, &[0x011C, 0x0413]),
    (29, &[0x0112, 0x040B]),
    (30, &[0x011E, 0x011F, 0x0415]),
    (31, &[0x040D]),
    (33, &[0x0121, 0x0417]),
    (34, &[0x0122, 0x0418]),
    (36, &[0x011D, 0x0414]),
    (37, &[0x0123, 0x041A]),
    (38, &[0x0124, 0x041B]),
    (39, &[0x0125, 0x041C, 0x0127, 0x041D, 0x041F]),
    (40, &[0x0421, 0x0023, 0x0024, 0x0022, 0x0126, 0x0129]),
    (41, &[0xEF01]),
    (42, &[0xEF02]),
    (43, &[0xEF03, 0x041E]),
    (44, &[0x0420]),
    (45, &[0x001C]),
    (47, &[0x0422, 0x012A]),
    (48, &[0xEF04]),
    (49, &[0x0423, 0x012B]),
    (51, &[0x0424]),
    (52, &[0xEF06]),
    (55, &[0x0425, 0x012E, 0x0426]),
    (56, &[0x012F]),
    (57, &[0x0427, 0x0130]),
    (58, &[0x0131, 0x0428]),
    (59, &[0x0429, 0x0132]),
    (60, &[0x0014]),
    (61, &[0x042D, 0x0133]),
    (62, &[0x042E]),
    (63, &[0xEF07]),
    (64, &[0xEF08]),
    (65, &[0xEF09]),
    (66, &[0x0431, 0x0134]),
];

pub fn empty_capabilities() -> HashSet<u16> {
    ALWAYS_SUPPORTED.iter().copied().collect()
}

/// 解析 0x8100 能力响应：`[status=0][bitmap...]`。
pub fn parse_capabilities(payload: &[u8]) -> HashSet<u16> {
    let mut commands = empty_capabilities();
    if payload.len() < 2 || payload[0] != 0 {
        return commands;
    }
    let bitmap = &payload[1..];
    let bit_count = (bitmap.len() * 8).min(67);
    for bit in 0..bit_count {
        if bitmap[bit / 8] & (1 << (bit % 8)) == 0 {
            continue;
        }
        if let Some((_, list)) = CAPABILITY_BITS.iter().find(|(b, _)| *b as usize == bit) {
            for c in *list {
                commands.insert(*c);
            }
        }
    }
    commands
}

pub const CAPABILITY_BITMAP_CAP: usize = 67;

/// 解析产品标识 `[0, lo, mid, hi]`，返回标准化后的 6 位十六进制型号码。
pub fn parse_product_id(payload: &[u8]) -> Option<String> {
    if payload.len() != 4 || payload[0] != 0 {
        return None;
    }
    let raw = payload[1] as u32 | ((payload[2] as u32) << 8) | ((payload[3] as u32) << 16);
    let normalized = match raw {
        0x100100..=0x100102 => 0x060414,
        0x100200..=0x100202 => 0x060814,
        0x108100..=0x108102 => 0x068414,
        0x108200..=0x108202 => 0x068814,
        _ => raw,
    };
    Some(format!("{normalized:06X}"))
}

pub fn parse_firmware(payload: &[u8]) -> Option<String> {
    if payload.len() < 3 || payload[0] != 0 {
        return None;
    }
    let raw = String::from_utf8_lossy(&payload[2..])
        .trim_end_matches(['\0', ' '])
        .to_string();
    if raw.is_empty() {
        return None;
    }
    if !raw.contains(',') {
        return Some(raw);
    }
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() < 3 {
        return Some(raw);
    }
    let mut all_versions: BTreeMap<i64, String> = BTreeMap::new();
    let mut non_zero_versions: BTreeMap<i64, String> = BTreeMap::new();
    let mut i = 0;
    while i + 2 < parts.len() {
        if let (Ok(device_type), Ok(version)) =
            (parts[i].trim().parse::<i64>(), parts[i + 2].trim().parse::<i64>())
        {
            all_versions.insert(device_type, version.to_string());
            if version != 0 {
                non_zero_versions.insert(device_type, version.to_string());
            }
        }
        i += 3;
    }
    let versions = if non_zero_versions.is_empty() {
        all_versions
    } else {
        non_zero_versions
    };
    if versions.is_empty() {
        Some(raw)
    } else {
        Some(
            versions
                .values()
                .cloned()
                .collect::<Vec<_>>()
                .join("."),
        )
    }
}

pub fn parse_codec(payload: &[u8]) -> Option<String> {
    if payload.len() < 2 || payload[0] != 0 {
        return None;
    }
    let codec = if payload.len() == 2 {
        payload[1]
    } else {
        let count = payload[1] as usize;
        if count == 0 || payload.len() < 2 + count * 2 {
            return None;
        }
        let mut found = None;
        for index in 0..count {
            if payload[3 + index * 2] != 0 {
                found = Some(payload[2 + index * 2]);
                break;
            }
        }
        found?
    };
    Some(
        match codec {
            0 => "SBC",
            1 => "LDAC",
            2 => "AAC",
            3 | 8 => "LHDC",
            4 => "LC3",
            5 => "aptX",
            6 => "aptX HD",
            7 => "aptX Adaptive",
            _ => return Some(format!("Codec {codec}")),
        }
        .to_string(),
    )
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct BatteryLevel {
    pub percent: u8,
    pub charging: bool,
}

pub type BatteryTriple = (Option<BatteryLevel>, Option<BatteryLevel>, Option<BatteryLevel>);

pub fn parse_battery(payload: &[u8]) -> Option<BatteryTriple> {
    let mut data = payload;
    if data.len() >= 2 && data[0] == 0 {
        data = &data[1..];
    }
    if data.is_empty() {
        return None;
    }
    let mut left = None;
    let mut right = None;
    let mut case = None;
    let count = data[0] as usize;
    if count == 4 && data.len() >= 7 {
        left = make_level(data[1], data[2] != 0);
        right = make_level(data[3], data[4] != 0);
        case = make_level(data[5], data[6] != 0);
        return Some((left, right, case));
    }
    if (1..=8).contains(&count) && data.len() >= 1 + count * 2 {
        for index in 0..count {
            apply_battery_entry(
                data[1 + index * 2],
                data[2 + index * 2],
                &mut left,
                &mut right,
                &mut case,
            );
        }
        if left.is_some() || right.is_some() || case.is_some() {
            return Some((left, right, case));
        }
    }
    let mut index = 0;
    while index + 1 < data.len() {
        apply_battery_entry(
            data[index],
            data[index + 1],
            &mut left,
            &mut right,
            &mut case,
        );
        index += 2;
    }
    if left.is_some() || right.is_some() || case.is_some() {
        Some((left, right, case))
    } else {
        None
    }
}

fn make_level(percent: u8, charging: bool) -> Option<BatteryLevel> {
    if percent == 0 {
        None
    } else {
        Some(BatteryLevel {
            percent: percent & 0x7F,
            charging,
        })
    }
}

fn apply_battery_entry(
    component: u8,
    raw: u8,
    left: &mut Option<BatteryLevel>,
    right: &mut Option<BatteryLevel>,
    case: &mut Option<BatteryLevel>,
) {
    let percentage = raw & 0x7F;
    if percentage == 0 {
        return;
    }
    let level = BatteryLevel {
        percent: percentage,
        charging: (raw & 0x80) != 0,
    };
    match component {
        1 => *left = Some(level),
        2 => *right = Some(level),
        3 => *case = Some(level),
        _ => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WearState {
    Unknown,
    Disconnected,
    Removed,
    Worn,
    InCase,
}

pub fn wear_state_from_code(value: u8) -> WearState {
    match value {
        0 => WearState::Disconnected,
        1 | 5 => WearState::Removed,
        3 | 7 => WearState::Worn,
        4 => WearState::InCase,
        _ => WearState::Unknown,
    }
}

pub fn apply_wear(payload: &[u8], left: &mut WearState, right: &mut WearState) {
    let mut data = payload;
    if data.len() >= 3 && data[0] == 0 {
        data = &data[1..];
    }
    let apply = |component: u8, raw: u8, l: &mut WearState, r: &mut WearState| {
        let state = wear_state_from_code(raw);
        if component == 1 {
            *l = state;
        } else if component == 2 {
            *r = state;
        }
    };
    if data.len() >= 3 && (1..=8).contains(&data[0]) && data.len() >= 1 + data[0] as usize * 2 {
        let count = data[0] as usize;
        for index in 0..count {
            apply(data[1 + index * 2], data[2 + index * 2], left, right);
        }
    } else {
        let mut index = 0;
        while index + 1 < data.len() {
            apply(data[index], data[index + 1], left, right);
            index += 2;
        }
    }
}

/// 解析 0x810C 查询响应或 0x0204/0x03 通知：返回 (主模式, 智能子档)。
pub fn parse_noise(payload: &[u8]) -> Option<(NoiseMode, Option<NoiseMode>)> {
    let mut data = payload;
    if !data.is_empty() && (data[0] == 0x00 || data[0] == 0x03) {
        data = &data[1..];
    }
    if data.len() < 4 {
        return None;
    }
    let kind = data[0];
    let (v1, v2) = (data[2], data[3]);
    let mode = match (v1, v2) {
        (8, 0) => NoiseMode::Off,
        (2, 0) => NoiseMode::Smart,
        (0x80, 0) => NoiseMode::Smart,
        (0x40, 0) => NoiseMode::Light,
        (0x20, 0) => NoiseMode::Medium,
        (0x10, 0) => NoiseMode::Deep,
        (0, 1) => NoiseMode::Transparency,
        (4, 0) => NoiseMode::Transparency,
        (0, 8) => NoiseMode::Adaptive,
        _ => return None,
    };
    if kind == 4 {
        Some((NoiseMode::Smart, Some(mode)))
    } else {
        Some((mode, None))
    }
}

pub fn build_noise_payload(protocol_index: u8) -> Vec<u8> {
    let mut bytes = vec![0u8; 3 + (protocol_index / 8) as usize];
    bytes[0] = 1;
    bytes[1] = 1;
    bytes[2 + (protocol_index / 8) as usize] = 1 << (protocol_index % 8);
    bytes
}

pub fn parse_current_equalizer(payload: &[u8]) -> Option<u8> {
    if payload.is_empty() {
        return None;
    }
    let offset = if payload.len() > 1 && payload[0] == 0 {
        1
    } else {
        0
    };
    payload.get(offset).copied()
}

#[derive(Clone, Debug, Serialize)]
pub struct CustomEqEntry {
    pub id: u8,
    pub name: String,
    pub selected: bool,
    pub min_gain: i8,
    pub max_gain: i8,
    pub frequencies: Vec<u16>,
    pub gains: Vec<i8>,
}

pub fn parse_custom_eq_entries(payload: &[u8]) -> Option<Vec<CustomEqEntry>> {
    if payload.len() < 2 || payload[0] != 0 {
        return None;
    }
    let count = payload[1] as usize;
    let mut position = 2usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if position + 5 > payload.len() {
            return None;
        }
        let selected = payload[position] != 0;
        let min_gain = payload[position + 1] as i8;
        let max_gain = payload[position + 2] as i8;
        let id = payload[position + 3];
        let name_len = payload[position + 4] as usize;
        position += 5;
        if position + name_len + 1 > payload.len() {
            return None;
        }
        let name = String::from_utf8_lossy(&payload[position..position + name_len])
            .trim_end_matches('\0')
            .to_string();
        position += name_len;
        let band_count = payload[position] as usize;
        position += 1;
        if position + band_count * 3 > payload.len() {
            return None;
        }
        let mut frequencies = Vec::with_capacity(band_count);
        let mut gains = Vec::with_capacity(band_count);
        for _ in 0..band_count {
            let freq = u16::from_le_bytes([payload[position], payload[position + 1]]);
            let gain = payload[position + 2] as i8;
            frequencies.push(freq);
            gains.push(gain);
            position += 3;
        }
        entries.push(CustomEqEntry {
            id,
            name,
            selected,
            min_gain,
            max_gain,
            frequencies,
            gains,
        });
    }
    Some(entries)
}

pub fn valid_custom_eq_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_CUSTOM_EQ_NAME_CHARS {
        return false;
    }
    trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric() || ('\u{4e00}'..='\u{9fa5}').contains(&c)
    })
}

pub fn encode_custom_eq_payload(action: u8, entry: &CustomEqEntry) -> Option<Vec<u8>> {
    if !(1..=3).contains(&action)
        || entry.frequencies.is_empty()
        || entry.frequencies.len() != entry.gains.len()
    {
        return None;
    }
    if !valid_custom_eq_name(&entry.name) {
        return None;
    }
    let name = entry.name.as_bytes();
    if name.len() > u8::MAX as usize || entry.frequencies.len() > u8::MAX as usize {
        return None;
    }
    let mut payload = Vec::with_capacity(6 + name.len() + entry.frequencies.len() * 3);
    payload.push(action);
    payload.push(entry.min_gain as u8);
    payload.push(entry.max_gain as u8);
    payload.push(entry.id);
    payload.push(name.len() as u8);
    payload.extend_from_slice(name);
    payload.push(entry.frequencies.len() as u8);
    for (freq, gain) in entry.frequencies.iter().zip(entry.gains.iter()) {
        payload.extend_from_slice(&freq.to_le_bytes());
        payload.push(*gain as u8);
    }
    // 帧体长度是 u8（7 字节头 + payload <= 255），超限直接拒绝而不是回绕。
    if payload.len() > MAX_FRAME_PAYLOAD_LEN {
        return None;
    }
    Some(payload)
}

pub fn parse_feature_states(payload: &[u8]) -> BTreeMap<u8, bool> {
    let mut values = BTreeMap::new();
    let pair_count = if payload.len() >= 2 { payload[1] as usize } else { 0 };
    let mut offset = 2usize;
    for _ in 0..pair_count {
        if offset + 1 >= payload.len() {
            break;
        }
        values.insert(payload[offset], payload[offset + 1] != 0);
        offset += 2;
    }
    values
}

pub fn build_feature_query(cap: &Capability) -> Vec<u8> {
    let mut features: Vec<u8> = vec![0x05, 0x06, 0x28];
    let mut add = |feature: &str, id: u8| {
        if cap.supports_feature(feature) {
            features.push(id);
        }
    };
    add("wear-detection", 0x04);
    add("voice-enhancement", 0x09);
    add("hearing-enhancement", 0x0B);
    add("dual-device", 0x11);
    add("long-battery", 0x17);
    add("spatial-sound", 0x1B);
    add("bass-engine", 0x1D);
    add("spine-health", 0x22);
    add("game-sound", 0x27);
    let mut payload = Vec::with_capacity(features.len() + 1);
    payload.push(features.len() as u8);
    payload.extend_from_slice(&features);
    payload
}

pub fn feature_payload(feature_id: u8, enabled: bool) -> Vec<u8> {
    vec![feature_id, if enabled { 1 } else { 0 }]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct BassState {
    pub minimum: u8,
    pub maximum: u8,
    pub current: u8,
}

pub fn parse_bass(payload: &[u8]) -> Option<BassState> {
    let offset = if payload.len() >= 4 && payload[0] == 0 {
        1
    } else {
        0
    };
    if payload.len() < offset + 3 {
        return None;
    }
    Some(BassState {
        minimum: payload[offset],
        maximum: payload[offset + 1],
        current: payload[offset + 2],
    })
}

pub fn parse_game_sound(payload: &[u8]) -> Option<u8> {
    if payload.len() < 2 || payload[0] != 0 {
        return None;
    }
    Some(payload[1])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpatialMode {
    Unknown,
    Off,
    Fixed,
    HeadTracking,
}

pub fn parse_spatial(payload: &[u8]) -> Option<SpatialMode> {
    if payload.is_empty() {
        return None;
    }
    let offset = if payload.len() > 1 && payload[0] == 0 {
        1
    } else {
        0
    };
    let value = *payload.get(offset)?;
    Some(match value {
        0 => SpatialMode::Off,
        1 => SpatialMode::Fixed,
        2 => SpatialMode::HeadTracking,
        _ => SpatialMode::Unknown,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct MultiDeviceItem {
    pub address: String,
    pub name: String,
    pub device_type: u8,
    pub connection_state: u8,
    pub is_current: bool,
    pub is_audio_active: bool,
    pub is_audio_priority: bool,
}

pub fn format_wire_address(wire: &[u8]) -> String {
    let mut parts = vec![String::new(); 6];
    for (index, byte) in wire.iter().take(6).enumerate() {
        parts[5 - index] = format!("{byte:02X}");
    }
    parts.join(":")
}

pub fn parse_multi_device(payload: &[u8]) -> Option<Vec<MultiDeviceItem>> {
    if payload.len() < 2 || payload[0] != 0 {
        return None;
    }
    let count = payload[1] as usize;
    let mut position = 2usize;
    let mut devices = Vec::with_capacity(count);
    for _ in 0..count {
        if position + 10 > payload.len() {
            return None;
        }
        let address = format_wire_address(&payload[position..position + 6]);
        position += 6;
        let device_type = payload[position];
        let connection_state = payload[position + 1];
        let flags = payload[position + 2];
        let name_len = payload[position + 3] as usize;
        position += 4;
        if position + name_len > payload.len() {
            return None;
        }
        let name = if name_len == 0 {
            String::new()
        } else {
            String::from_utf8_lossy(&payload[position..position + name_len])
                .trim_end_matches('\0')
                .to_string()
        };
        position += name_len;
        devices.push(MultiDeviceItem {
            address,
            name,
            device_type,
            connection_state,
            is_current: (flags & 0x01) != 0,
            is_audio_active: (flags & 0x04) != 0,
            is_audio_priority: (flags & 0x02) != 0,
        });
    }
    Some(devices)
}

pub fn parse_multi_priority(payload: &[u8]) -> Option<(bool, Option<String>)> {
    if payload.len() < 2 {
        return None;
    }
    let offset = if payload.len() >= 3
        && payload[0] == 0
        && (payload[1] == 1 || payload[1] == 2)
    {
        1
    } else {
        0
    };
    if payload.len() - offset < 2 || (payload[offset] != 1 && payload[offset] != 2) {
        return None;
    }
    let mut is_automatic = payload[offset + 1] == 0;
    let mut priority = None;
    if !is_automatic && payload.len() - offset >= 8 {
        priority = Some(format_wire_address(&payload[offset + 2..offset + 8]));
    } else if !is_automatic {
        is_automatic = true;
    }
    Some((is_automatic, priority))
}

fn parse_address_bytes(address: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = address.split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut bytes = [0u8; 6];
    for (i, part) in parts.iter().enumerate() {
        bytes[i] = u8::from_str_radix(part, 16).ok()?;
    }
    Some(bytes)
}

pub fn build_multi_operation(op: &str, address: Option<&str>) -> Option<Vec<u8>> {
    match op {
        "automatic" => Some(vec![4, 0]),
        "priority" => {
            let bytes = parse_address_bytes(address?)?;
            let mut payload = vec![4, 1];
            payload.extend_from_slice(&bytes);
            Some(payload)
        }
        "connect" | "disconnect" | "unpair" => {
            let opcode = match op {
                "connect" => 1,
                "disconnect" => 2,
                _ => 3,
            };
            let bytes = parse_address_bytes(address?)?;
            let mut payload = vec![opcode];
            payload.extend_from_slice(&bytes);
            Some(payload)
        }
        _ => None,
    }
}

pub fn parse_notification_capabilities(payload: &[u8]) -> Vec<u8> {
    if payload.len() < 2 || payload[0] != 0 {
        return Vec::new();
    }
    let count = payload[1] as usize;
    if payload.len() < count + 2 {
        return Vec::new();
    }
    payload[2..2 + count].to_vec()
}

pub fn build_batch_register(events: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(events.len() + 1);
    payload.push(events.len() as u8);
    payload.extend_from_slice(events);
    payload
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::NoiseMode;

    #[test]
    fn frame_encode_decode_across_chunks() {
        let encoded = FrameCodec::encode(0x0106, &[1, 2, 3]);
        assert_eq!(encoded[0], 0xAA);
        assert_eq!(encoded[1], 10); // 7 + 3
        assert_eq!(&encoded[4..6], &[0x06, 0x01]);
        let mut codec = FrameCodec::default();
        let mut frames = codec.decode(&encoded[..5]);
        assert!(frames.is_empty());
        frames.extend(codec.decode(&encoded[5..]));
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].command, 0x0106);
        assert_eq!(frames[0].payload, vec![1, 2, 3]);
        // 两个帧拼接
        let mut two = FrameCodec::encode(0x8106, &[0]);
        two.extend(FrameCodec::encode(0x810C, &[0, 1, 1]));
        let mut codec = FrameCodec::default();
        let frames = codec.decode(&two);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[1].command, 0x810C);
    }

    #[test]
    fn capability_bitmap_decodes_expected_commands() {
        // bit3 -> 0108/0401/0416, bit7 -> 0403, bit8 -> 010C/0404, bit34 -> 0122/0418, bit47 -> 0422/012A
        let mut bitmap = vec![0u8; 9];
        for bit in [3usize, 7, 8, 34, 47] {
            bitmap[bit / 8] |= 1 << (bit % 8);
        }
        let mut payload = vec![0u8];
        payload.extend_from_slice(&bitmap);
        let commands = parse_capabilities(&payload);
        for expected in [0x0403u16, 0x010C, 0x0404, 0x0122, 0x0418, 0x0422, 0x012A, 0x0106] {
            assert!(commands.contains(&expected), "缺少 0x{expected:04X}");
        }
        assert!(!commands.contains(&0x012B));
        // 头部无效只保留常驻命令
        let empty = parse_capabilities(&[1, 0xFF]);
        assert!(empty.contains(&0x0103) && !empty.contains(&0x0403));
    }

    #[test]
    fn product_firmware_codec_parse() {
        assert_eq!(
            parse_product_id(&[0, 0x14, 0x20, 0x06]).as_deref(),
            Some("062014")
        );
        // 0x100100 系列归一化到 060414
        let p = [0u8, 0x00, 0x01, 0x10];
        assert_eq!(parse_product_id(&p).as_deref(), Some("060414"));
        let fw = b"\x00\x0900,2,340,1,2,0,10,2,341";
        assert_eq!(parse_firmware(fw).as_deref(), Some("340.341"));
        let codec = [0u8, 2, 1, 1, 2, 0];
        assert_eq!(parse_codec(&codec).as_deref(), Some("LDAC"));
        assert_eq!(parse_codec(&[0, 0]).as_deref(), Some("SBC"));
    }

    #[test]
    fn battery_and_wear_parse() {
        // 0x8106: status 0, count 3, pairs (1,85),(2,86|0x80),(3,50)
        let payload = [0u8, 3, 1, 85, 2, 86 | 0x80, 3, 50];
        let (l, r, c) = parse_battery(&payload).unwrap();
        assert_eq!(l.unwrap(), BatteryLevel { percent: 85, charging: false });
        assert_eq!(r.unwrap(), BatteryLevel { percent: 86, charging: true });
        assert_eq!(c.unwrap(), BatteryLevel { percent: 50, charging: false });
        // 通知格式无 status：count 1 left 80
        let n = [1u8, 1, 80];
        let (l, r, c) = parse_battery(&n).unwrap();
        assert_eq!(l.unwrap().percent, 80);
        assert!(r.is_none() && c.is_none());
        // 电量 0 表示不在位
        let (l, r, c) = parse_battery(&[0u8, 3, 1, 0, 2, 60, 3, 0]).unwrap();
        assert!(l.is_none());
        assert_eq!(r.unwrap().percent, 60);
        assert!(c.is_none());

        let (mut wl, mut wr) = (WearState::Unknown, WearState::Unknown);
        apply_wear(&[0u8, 2, 1, 3, 2, 4], &mut wl, &mut wr);
        assert_eq!(wl, WearState::Worn);
        assert_eq!(wr, WearState::InCase);
        // 通知直接以数量开头（含充电盒 3 项）
        apply_wear(&[3u8, 1, 5, 2, 7, 3, 4], &mut wl, &mut wr);
        assert_eq!(wl, WearState::Removed);
        assert_eq!(wr, WearState::Worn);
        // 查询响应带 status，三项入盒
        apply_wear(&[0u8, 3, 1, 4, 2, 4, 3, 4], &mut wl, &mut wr);
        assert_eq!(wl, WearState::InCase);
        assert_eq!(wr, WearState::InCase);
    }

    #[test]
    fn noise_parse_and_payload() {
        // 0x810C: status 0, body [kind=1, mType=1, v1=0x10, v2=0] -> Deep
        assert_eq!(
            parse_noise(&[0, 1, 1, 0x10, 0]),
            Some((NoiseMode::Deep, None))
        );
        // 通知 kind=4 (智能实时档) body kind 4, mType, v1=0x20(中度), v2=0
        assert_eq!(
            parse_noise(&[3, 4, 1, 0x20, 0]),
            Some((NoiseMode::Smart, Some(NoiseMode::Medium)))
        );
        assert_eq!(parse_noise(&[0, 0]), None);
        // idx 4 (deep) -> bit 4 in byte 2
        assert_eq!(build_noise_payload(4), vec![1, 1, 0b0001_0000]);
        assert_eq!(build_noise_payload(8), vec![1, 1, 0, 0b0000_0001]);
    }

    #[test]
    fn custom_equalizer_roundtrip() {
        let entry = CustomEqEntry {
            id: 2,
            name: "我的预设".into(),
            selected: false,
            min_gain: -6,
            max_gain: 6,
            frequencies: vec![62, 250, 1000, 4000, 8000, 16000],
            gains: vec![1, -2, 0, 3, 4, -1],
        };
        assert!(valid_custom_eq_name("我的预设"));
        assert!(valid_custom_eq_name("Eq2024"));
        assert!(!valid_custom_eq_name("bad name!"));
        let payload = encode_custom_eq_payload(1, &entry).unwrap();
        // 把 payload 包装成 0x8122 响应：status=0, count=1, entry(selected=1, min,max,id,nameLen,name,bandCount,bands)
        let mut resp = vec![0u8, 1];
        resp.push(1);
        resp.extend_from_slice(&payload[1..]); // min_gain,max_gain,id,nameLen,name,bandCount,bands
        let _ = &mut resp;
        let parsed = parse_custom_eq_entries(&resp).unwrap();
        assert_eq!(parsed.len(), 1);
        let got = &parsed[0];
        assert_eq!(got.id, 2);
        assert_eq!(got.name, "我的预设");
        assert_eq!(got.min_gain, -6);
        assert_eq!(got.max_gain, 6);
        assert_eq!(got.frequencies, entry.frequencies);
        assert_eq!(got.gains, entry.gains);
        assert!(got.selected);
    }

    #[test]
    fn multi_device_parse_and_operation() {
        let mut payload = vec![0u8, 1];
        payload.extend_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
        payload.extend_from_slice(&[1, 2, 0x03, 5]);
        payload.extend_from_slice(b"Phone");
        let list = parse_multi_device(&payload).unwrap();
        assert_eq!(list[0].address, "66:55:44:33:22:11");
        assert_eq!(list[0].name, "Phone");
        assert!(list[0].is_current);
        assert!(list[0].is_audio_priority);
        assert!(!list[0].is_audio_active);
        assert_eq!(parse_multi_priority(&[0, 1, 0]), Some((true, None)));
        assert_eq!(
            parse_multi_priority(&[0, 2, 1, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66]),
            Some((false, Some("66:55:44:33:22:11".into())))
        );
        assert_eq!(build_multi_operation("automatic", None), Some(vec![4, 0]));
        assert_eq!(
            build_multi_operation("priority", Some("11:22:33:44:55:66")),
            Some(vec![4, 1, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66])
        );
        assert_eq!(
            build_multi_operation("connect", Some("AA:BB:CC:DD:EE:FF")),
            Some(vec![1, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF])
        );
    }

    #[test]
    fn current_equalizer_and_spatial() {
        assert_eq!(parse_current_equalizer(&[0, 3]), Some(3));
        assert_eq!(parse_current_equalizer(&[2]), Some(2));
        assert_eq!(parse_current_equalizer(&[]), None);
        assert_eq!(parse_spatial(&[0, 2]), Some(SpatialMode::HeadTracking));
        assert_eq!(parse_spatial(&[1]), Some(SpatialMode::Fixed));
        assert_eq!(parse_spatial(&[0, 0]), Some(SpatialMode::Off));
    }

    #[test]
    fn feature_states_parse() {
        let states = parse_feature_states(&[0, 2, 0x11, 1, 0x04, 0]);
        assert_eq!(states.len(), 2);
        assert!(states[&0x11]);
        assert!(!states[&0x04]);
    }

    #[test]
    fn frame_and_custom_eq_reject_oversized_payload() {
        // 帧体长度 u8：248 字节负载是上限，249 必须拒绝而不是回绕。
        assert!(FrameCodec::try_encode(0x0106, &vec![0u8; 248]).is_some());
        assert!(FrameCodec::try_encode(0x0106, &vec![0u8; 249]).is_none());

        // 名称最长 24 字符。
        assert!(valid_custom_eq_name(&"a".repeat(24)));
        assert!(!valid_custom_eq_name(&"a".repeat(25)));

        // 即使名称合法，payload 超 248 字节也必须返回 None（24 个中文字符 72 字节 + 60 段频点）。
        let entry = CustomEqEntry {
            id: 1,
            name: "中".repeat(24),
            selected: false,
            min_gain: -6,
            max_gain: 6,
            frequencies: vec![100; 60],
            gains: vec![0; 60],
        };
        assert!(encode_custom_eq_payload(1, &entry).is_none());
    }
}
