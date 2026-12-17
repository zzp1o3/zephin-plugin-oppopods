//! OPPO Melody 型号目录与能力模型（按上游 Oplus 型号 JSON 规则解析）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use serde_json::Value;

use crate::protocol::cmd;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoiseMode {
    Unknown,
    Off,
    NoiseCancellation,
    Transparency,
    Smart,
    Light,
    Medium,
    Deep,
    Adaptive,
}

impl NoiseMode {
    pub fn from_mode_type(t: i64) -> Self {
        match t {
            1 => NoiseMode::Off,
            2 => NoiseMode::Transparency,
            3 => NoiseMode::Light,
            4 => NoiseMode::Deep,
            5 => NoiseMode::NoiseCancellation,
            6 | 7 => NoiseMode::Smart,
            8 => NoiseMode::Medium,
            10 => NoiseMode::Adaptive,
            _ => NoiseMode::NoiseCancellation,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            NoiseMode::Off => "Off",
            NoiseMode::NoiseCancellation => "NC",
            NoiseMode::Transparency => "Transparency",
            NoiseMode::Smart => "Smart",
            NoiseMode::Light => "Light",
            NoiseMode::Medium => "Medium",
            NoiseMode::Deep => "Deep",
            NoiseMode::Adaptive => "Adaptive",
            NoiseMode::Unknown => "Unknown",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            NoiseMode::Off => "关闭",
            NoiseMode::NoiseCancellation => "降噪",
            NoiseMode::Transparency => "通透",
            NoiseMode::Smart => "智能",
            NoiseMode::Light => "轻度",
            NoiseMode::Medium => "中度",
            NoiseMode::Deep => "深度",
            NoiseMode::Adaptive => "自适应",
            NoiseMode::Unknown => "未知",
        }
    }
}

#[derive(Clone, Debug)]
pub struct NoiseGroupDef {
    pub parent: NoiseMode,
    pub parent_protocol_index: u8,
    pub children: Vec<(u8, NoiseMode)>,
}

#[derive(Clone, Debug, Default)]
pub struct ModelDefinition {
    pub product_id: String,
    pub name: String,
    pub brand: String,
    pub series: String,
    pub features: HashSet<String>,
    pub noise_modes: BTreeMap<u8, NoiseMode>,
    pub noise_groups: Vec<NoiseGroupDef>,
    pub eq_presets: Vec<(u8, String)>,
    pub custom_eq_freqs: Vec<i32>,
    pub custom_eq_max: i32,
    pub custom_eq_ui_version: i32,
    pub preferred_game_sound_type: Option<u8>,
    pub game_sound_mutexes: HashSet<i32>,
    pub battery_layout: String,
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub models: Vec<ModelDefinition>,
}

#[derive(Clone, Debug)]
pub struct Capability {
    pub product_id: String,
    pub model_name: String,
    pub known_model: bool,
    pub commands: HashSet<u16>,
    pub features: HashSet<String>,
    pub noise_modes: BTreeMap<u8, NoiseMode>,
    pub noise_groups: Vec<NoiseGroupDef>,
    pub eq_presets: Vec<(u8, String)>,
    pub custom_eq_freqs: Vec<u16>,
    pub custom_eq_max: i32,
    pub custom_eq_ui_version: i32,
    pub preferred_game_sound_type: Option<u8>,
    pub game_sound_mutexes: HashSet<i32>,
    pub battery_layout: String,
}

impl Default for Capability {
    fn default() -> Self {
        Self {
            product_id: String::new(),
            model_name: String::new(),
            known_model: false,
            commands: HashSet::new(),
            features: HashSet::new(),
            noise_modes: BTreeMap::new(),
            noise_groups: Vec::new(),
            eq_presets: Vec::new(),
            custom_eq_freqs: vec![62, 250, 1000, 4000, 8000, 16000],
            custom_eq_max: 0,
            custom_eq_ui_version: 0,
            preferred_game_sound_type: None,
            game_sound_mutexes: HashSet::new(),
            battery_layout: "Auto".into(),
        }
    }
}

impl Capability {
    pub fn supports_command(&self, command: u16) -> bool {
        self.commands.contains(&command)
    }

    pub fn supports_feature(&self, feature: &str) -> bool {
        self.features.contains(feature)
    }

    pub fn supports_custom_eq(&self) -> bool {
        self.features.contains("custom-equalizer")
    }

    pub fn supports_spatial_audio(&self) -> bool {
        self.features.contains("spatial-audio")
            && self.supports_command(cmd::SPATIAL_AUDIO)
            && self.supports_command(cmd::SET_SPATIAL_AUDIO)
    }

    pub fn supports_noise(&self) -> bool {
        self.features.contains("noise-cancellation")
            && !self.noise_modes.is_empty()
            && self.supports_command(cmd::NOISE_CANCELLATION)
            && self.supports_command(cmd::SET_NOISE_CANCELLATION)
    }

    pub fn game_sound_blocks_equalizer(&self) -> bool {
        self.game_sound_mutexes.contains(&1) || self.game_sound_mutexes.contains(&3)
    }

    pub fn game_sound_blocks_spatial(&self) -> bool {
        self.game_sound_mutexes.contains(&2)
    }

    pub fn eq_preset_name(&self, id: u8) -> Option<String> {
        self.eq_presets
            .iter()
            .find(|(pid, _)| *pid == id)
            .map(|(_, n)| n.clone())
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct NoiseChildJson {
    pub key: String,
    pub label: String,
    pub protocol_index: u8,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct NoiseOptionJson {
    pub key: String,
    pub label: String,
    pub protocol_index: u8,
    pub children: Vec<NoiseChildJson>,
}

/// 与上游 `NoiseCancellation.BuildOptions` 一致：单子同模式折叠为父码，多子保留子模式。
pub fn noise_options(cap: &Capability) -> Vec<NoiseOptionJson> {
    let mut options = Vec::new();
    let grouped_parents: HashSet<NoiseMode> =
        cap.noise_groups.iter().map(|g| g.parent).collect();
    let child_modes: HashSet<NoiseMode> = cap
        .noise_groups
        .iter()
        .flat_map(|g| g.children.iter().map(|(_, m)| *m))
        .collect();
    for group in &cap.noise_groups {
        let children: Vec<NoiseChildJson> = group
            .children
            .iter()
            .map(|(idx, mode)| NoiseChildJson {
                key: mode.key().into(),
                label: mode.label().into(),
                protocol_index: *idx,
            })
            .collect();
        let parent_protocol = if group.parent_protocol_index != 0 {
            group.parent_protocol_index
        } else {
            cap.noise_modes
                .iter()
                .find(|(_, m)| **m == group.parent)
                .map(|(idx, _)| *idx)
                .unwrap_or(0)
        };
        if children.len() == 1 && children[0].key == group.parent.key() {
            options.push(NoiseOptionJson {
                key: group.parent.key().into(),
                label: group.parent.label().into(),
                protocol_index: parent_protocol,
                children: Vec::new(),
            });
            continue;
        }
        options.push(NoiseOptionJson {
            key: group.parent.key().into(),
            label: group.parent.label().into(),
            protocol_index: parent_protocol,
            children,
        });
    }
    let mut seen_keys: HashSet<&'static str> = HashSet::new();
    for (idx, mode) in &cap.noise_modes {
        if grouped_parents.contains(mode) || child_modes.contains(mode) {
            continue;
        }
        let key = mode.key();
        if !seen_keys.insert(key) {
            continue;
        }
        options.push(NoiseOptionJson {
            key: key.into(),
            label: mode.label().into(),
            protocol_index: *idx,
            children: Vec::new(),
        });
    }
    options
}

fn eq_display_names() -> &'static HashMap<String, String> {
    static NAMES: OnceLock<HashMap<String, String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut out = HashMap::new();
        if let Ok(v) = serde_json::from_str::<Value>(include_str!("../data/EqModeNames.json")) {
            if let Some(map) = v.get("mapping").and_then(Value::as_object) {
                for (k, val) in map {
                    if let Some(s) = val.as_str() {
                        out.insert(k.clone(), s.to_string());
                    }
                }
            }
        }
        out
    })
}

fn eq_display_name(mode_type: i64) -> String {
    let key = mode_type.to_string();
    if let Some(name) = eq_display_names().get(&key) {
        if !name.is_empty() {
            return name.clone();
        }
    }
    if mode_type == 0 {
        "默认".into()
    } else {
        format!("模式{mode_type}")
    }
}

fn is_enabled(obj: &Value, name: &str) -> bool {
    match obj.get(name) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().map(|v| v > 0).unwrap_or(false),
        _ => false,
    }
}

fn has_array(obj: &Value, name: &str) -> bool {
    obj.get(name)
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false)
}

fn supports_game_mode(function: &Value) -> bool {
    if let Some(arr) = function.get("gameModeList").and_then(Value::as_array) {
        let mut has_entries = false;
        for value in arr {
            has_entries = true;
            if value.get("gameMode").and_then(Value::as_i64) == Some(1) {
                return true;
            }
        }
        if has_entries {
            return false;
        }
    }
    is_enabled(function, "gameMode")
}

fn add_feature(function: &Value, source: &str, feature: &str, features: &mut HashSet<String>) {
    if is_enabled(function, source) {
        features.insert(feature.to_string());
    }
}

fn add_declared_feature(
    function: &Value,
    source: &str,
    feature: &str,
    features: &mut HashSet<String>,
) {
    match function.get(source) {
        Some(Value::Bool(true))
        | Some(Value::Object(_))
        | Some(Value::Array(_))
        | Some(Value::String(_)) => {
            features.insert(feature.to_string());
        }
        Some(Value::Number(n)) if n.as_i64().unwrap_or(0) >= 1 => {
            features.insert(feature.to_string());
        }
        _ => {}
    }
}

fn parse_model(entry: &Value) -> Option<ModelDefinition> {
    let name = entry
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let product_id = entry
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let brand = entry
        .get("brand")
        .and_then(Value::as_str)
        .unwrap_or("OPPO")
        .to_string();
    let series = entry
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("Other")
        .to_string();
    let mut features = HashSet::new();
    let mut noise_modes: BTreeMap<u8, NoiseMode> = BTreeMap::new();
    let mut noise_groups: Vec<NoiseGroupDef> = Vec::new();
    let mut eq_presets_map: BTreeMap<u8, String> = BTreeMap::new();
    let mut custom_eq_freqs: Vec<i32> = Vec::new();
    let mut custom_eq_max = 0i32;
    let mut custom_eq_ui_version = 0i32;
    let mut preferred_game_sound_type: Option<u8> = None;
    let mut game_sound_mutexes: HashSet<i32> = HashSet::new();
    let mut battery_layout = "Auto".to_string();

    if let Some(function) = entry.get("function").filter(|v| v.is_object()) {
        add_feature(function, "wearDetection", "wear-detection", &mut features);
        if supports_game_mode(function) {
            features.insert("game-mode".into());
        }
        add_feature(function, "bassEngineSupport", "bass-engine", &mut features);
        add_feature(function, "vocalEnhance", "voice-enhancement", &mut features);
        add_feature(function, "longPowerMode", "long-battery", &mut features);
        add_feature(function, "findDevice", "find-device", &mut features);
        add_feature(
            function,
            "hearingEnhancement",
            "hearing-enhancement",
            &mut features,
        );
        add_declared_feature(
            function,
            "hearingEnhancementNew",
            "hearing-enhancement",
            &mut features,
        );
        add_feature(function, "spineHealth", "spine-health", &mut features);
        add_feature(
            function,
            "multiDevicesConnect",
            "dual-device",
            &mut features,
        );

        // 降噪模式与分组
        if let Some(modes) = function
            .get("noiseReductionMode")
            .and_then(Value::as_array)
        {
            for value in modes {
                if let (Some(idx), Some(mt)) = (
                    value.get("protocolIndex").and_then(Value::as_u64),
                    value.get("modeType").and_then(Value::as_i64),
                ) {
                    if idx <= u8::MAX as u64 {
                        noise_modes.insert(idx as u8, NoiseMode::from_mode_type(mt));
                    }
                }
                let parent_mode = value.get("modeType").and_then(Value::as_i64).map(NoiseMode::from_mode_type);
                let parent_idx = value
                    .get("protocolIndex")
                    .and_then(Value::as_u64)
                    .filter(|v| *v <= u8::MAX as u64)
                    .map(|v| v as u8);
                if let (Some(parent), Some(parent_protocol_index)) = (parent_mode, parent_idx) {
                    if let Some(child_values) =
                        value.get("childrenMode").and_then(Value::as_array)
                    {
                        let mut children = Vec::new();
                        for child in child_values {
                            if let (Some(cidx), Some(cmt)) = (
                                child.get("protocolIndex").and_then(Value::as_u64),
                                child.get("modeType").and_then(Value::as_i64),
                            ) {
                                if cidx <= u8::MAX as u64 {
                                    let mode = NoiseMode::from_mode_type(cmt);
                                    children.push((cidx as u8, mode));
                                }
                            }
                        }
                        if !children.is_empty() {
                            noise_groups.push(NoiseGroupDef {
                                parent,
                                parent_protocol_index,
                                children,
                            });
                        }
                    }
                }
                // 子模式也加入 noise_modes
                if let Some(children) = value.get("childrenMode").and_then(Value::as_array) {
                    for child in children {
                        if let (Some(cidx), Some(cmt)) = (
                            child.get("protocolIndex").and_then(Value::as_u64),
                            child.get("modeType").and_then(Value::as_i64),
                        ) {
                            if cidx <= u8::MAX as u64 {
                                noise_modes.insert(cidx as u8, NoiseMode::from_mode_type(cmt));
                            }
                        }
                    }
                }
            }
        }
        if !noise_modes.is_empty() {
            features.insert("noise-cancellation".into());
        }

        // 内置 EQ 预设
        for prop in [
            "equalizerMode",
            "equalizerModeCompat",
            "equalizerModeByVersion",
        ] {
            if let Some(arr) = function.get(prop).and_then(Value::as_array) {
                for value in arr {
                    if let Some(idx) = value
                        .get("protocolIndex")
                        .and_then(Value::as_u64)
                        .filter(|v| *v <= u8::MAX as u64)
                    {
                        let display = match value.get("modeType").and_then(Value::as_i64) {
                            Some(mt) => eq_display_name(mt),
                            None => format!("M{idx}"),
                        };
                        eq_presets_map.entry(idx as u8).or_insert(display);
                    }
                }
            }
        }
        if !eq_presets_map.is_empty() {
            features.insert("equalizer".into());
        }

        // 自定义 EQ
        if let Some(arr) = function.get("customEqFrequency").and_then(Value::as_array) {
            for value in arr {
                if let Some(v) = value.as_i64() {
                    if v >= 0 {
                        custom_eq_freqs.push(v as i32);
                    }
                }
            }
        }
        if let Some(v) = function.get("customEqMax").and_then(Value::as_i64) {
            custom_eq_max = v.max(0) as i32;
        }
        if let Some(v) = function.get("customEqUiVersion").and_then(Value::as_i64) {
            custom_eq_ui_version = v.max(0) as i32;
        }
        if is_enabled(function, "customEqualizer") {
            features.insert("custom-equalizer".into());
        }

        // 空间音频 / 游戏音效
        if has_array(function, "spatialTypes") {
            features.insert("spatial-configured".into());
        }
        if has_array(function, "gameSoundList") {
            features.insert("game-sound".into());
            features.insert("game-mode".into());
            if let Some(arr) = function.get("gameSoundList").and_then(Value::as_array) {
                for value in arr {
                    if let Some(t) = value
                        .get("type")
                        .and_then(Value::as_u64)
                        .filter(|v| *v != 0 && *v <= u8::MAX as u64)
                    {
                        preferred_game_sound_type = Some(t as u8);
                        break;
                    }
                }
            }
        }
        if let Some(arr) = function.get("gameSoundMutexes").and_then(Value::as_array) {
            for value in arr {
                if let Some(v) = value.as_i64() {
                    game_sound_mutexes.insert(v as i32);
                }
            }
        }
        if has_array(function, "multiConnectFunctions") || is_enabled(function, "multiDevicesConnect")
        {
            features.insert("multi-device".into());
        }
        if let Some(bl) = function.get("batteryLayout").and_then(Value::as_str) {
            battery_layout = match bl {
                "SingleBattery" => "SingleBattery".into(),
                "DualEarWithCase" => "DualEarWithCase".into(),
                _ => "Auto".into(),
            };
        }
    }

    let eq_presets = eq_presets_map.into_iter().collect();
    Some(ModelDefinition {
        product_id,
        name,
        brand,
        series,
        features,
        noise_modes,
        noise_groups,
        eq_presets,
        custom_eq_freqs,
        custom_eq_max,
        custom_eq_ui_version,
        preferred_game_sound_type,
        game_sound_mutexes,
        battery_layout,
    })
}

fn load_catalog() -> Catalog {
    let text = include_str!("../data/DeviceModels.json");
    let mut models: Vec<ModelDefinition> = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        if let Some(list) = v.get("whiteList").and_then(Value::as_array) {
            for entry in list {
                if let Some(model) = parse_model(entry) {
                    models.push(model);
                }
            }
        }
    }
    // 同一产品 ID 可能重复：保留功能更完整的一条
    let mut merged: HashMap<String, ModelDefinition> = HashMap::new();
    for model in models {
        let key = if model.product_id.is_empty() {
            format!("name:{}", model.name)
        } else {
            format!("id:{}", model.product_id.to_uppercase())
        };
        match merged.get(&key) {
            Some(existing)
                if existing.features.len() >= model.features.len()
                    && existing.noise_modes.len() >= model.noise_modes.len() =>
            {
                // 保留已有
            }
            _ => {
                merged.insert(key, model);
            }
        }
    }
    let mut models: Vec<ModelDefinition> = merged.into_values().collect();
    models.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Catalog { models }
}

pub fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(load_catalog)
}

impl Catalog {
    pub fn find(
        &self,
        product_id: &str,
        device_name: &str,
        manual_model: Option<&str>,
    ) -> Option<&ModelDefinition> {
        if let Some(manual) = manual_model.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(m) = self
                .models
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(manual))
            {
                return Some(m);
            }
            if let Some(m) = self
                .models
                .iter()
                .find(|m| manual.to_lowercase().contains(&m.name.to_lowercase()))
            {
                return Some(m);
            }
            if let Some(m) = self.models.iter().find(|m| {
                !m.product_id.is_empty() && m.product_id.eq_ignore_ascii_case(manual.trim_start_matches("0x"))
            }) {
                return Some(m);
            }
        }
        let product_id = product_id.trim();
        if !product_id.is_empty() {
            if let Some(m) = self
                .models
                .iter()
                .find(|m| !m.product_id.is_empty() && m.product_id.eq_ignore_ascii_case(product_id))
            {
                return Some(m);
            }
        }
        if device_name.trim().is_empty() {
            return None;
        }
        self.models
            .iter()
            .filter(|m| {
                !m.name.is_empty() && device_name.to_lowercase().contains(&m.name.to_lowercase())
            })
            .max_by_key(|m| m.name.len())
    }
}

fn has_any(commands: &HashSet<u16>, candidates: &[u16]) -> bool {
    candidates.iter().any(|c| commands.contains(c))
}

/// 只暴露“白名单声明且能力位图实际支持”的功能。
fn intersect_features(
    whitelist: &HashSet<String>,
    commands: &HashSet<u16>,
) -> HashSet<String> {
    let mut features = HashSet::new();
    for feature in whitelist {
        let supported = match feature.as_str() {
            "noise-cancellation" => has_any(
                commands,
                &[cmd::NOISE_CANCELLATION, cmd::SET_NOISE_CANCELLATION],
            ),
            "equalizer" => has_any(commands, &[cmd::CURRENT_EQUALIZER, cmd::SET_EQUALIZER]),
            "custom-equalizer" => true,
            "find-device" => commands.contains(&cmd::SET_FIND_DEVICE),
            "game-sound" => has_any(commands, &[cmd::GAME_SOUND, cmd::SET_GAME_SOUND]),
            "spatial-configured" => has_any(
                commands,
                &[
                    cmd::SPATIAL_AUDIO,
                    cmd::SET_SPATIAL_AUDIO,
                    cmd::SET_FEATURE,
                ],
            ),
            "multi-device" => has_any(
                commands,
                &[cmd::MULTI_DEVICE_INFORMATION, cmd::OPERATE_MULTI_DEVICE],
            ),
            "dual-device" | "wear-detection" | "voice-enhancement" | "long-battery"
            | "spatial-sound" | "game-mode" => commands.contains(&cmd::SET_FEATURE),
            "bass-engine" => commands.contains(&cmd::SET_BASS_ENGINE),
            "hearing-enhancement" => {
                commands.contains(&cmd::HEARING_ENHANCEMENT)
                    && commands.contains(&cmd::SET_HEARING_ENHANCEMENT)
            }
            "spine-health" => false,
            _ => false,
        };
        if supported {
            features.insert(feature.clone());
        }
    }
    features
}

pub fn load_capability(
    product_id: &str,
    device_name: &str,
    commands: &HashSet<u16>,
    manual_model: Option<&str>,
) -> Capability {
    let Some(model) = catalog().find(product_id, device_name, manual_model) else {
        return Capability {
            product_id: product_id.to_string(),
            model_name: String::new(),
            known_model: false,
            commands: commands.clone(),
            ..Default::default()
        };
    };
    let mut features = intersect_features(&model.features, commands);
    if features.remove("spatial-configured") {
        if commands.contains(&cmd::SPATIAL_AUDIO) && commands.contains(&cmd::SET_SPATIAL_AUDIO) {
            features.insert("spatial-audio".into());
        } else if commands.contains(&cmd::SET_FEATURE) {
            features.insert("spatial-sound".into());
        }
    }
    let freqs: Vec<u16> = if model.custom_eq_freqs.is_empty() {
        vec![62, 250, 1000, 4000, 8000, 16000]
    } else {
        model
            .custom_eq_freqs
            .iter()
            .map(|v| (*v).clamp(0, u16::MAX as i32) as u16)
            .collect()
    };
    Capability {
        product_id: model.product_id.clone(),
        model_name: model.name.clone(),
        known_model: true,
        commands: commands.clone(),
        features,
        noise_modes: model.noise_modes.clone(),
        noise_groups: model.noise_groups.clone(),
        eq_presets: model.eq_presets.clone(),
        custom_eq_freqs: freqs,
        custom_eq_max: model.custom_eq_max,
        custom_eq_ui_version: model.custom_eq_ui_version,
        preferred_game_sound_type: model.preferred_game_sound_type,
        game_sound_mutexes: model.game_sound_mutexes.clone(),
        battery_layout: model.battery_layout.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_finds_oneplus_buds_pro_2() {
        let cat = catalog();
        assert!(cat.models.len() > 100, "型号库应包含完整官方白名单");
        let m = cat.find("062014", "", None).expect("应找到 062014");
        assert_eq!(m.name, "OnePlus Buds Pro 2");
        let m2 = cat
            .find("", "OnePlus Buds Pro 2", None)
            .expect("按名称匹配");
        assert_eq!(m2.product_id, "062014");
        let m3 = cat
            .find("", "xxx", Some("OnePlus Buds Pro 2"))
            .expect("手动型号覆盖");
        assert_eq!(m3.product_id, "062014");
        assert!(m.features.contains("noise-cancellation"));
        assert!(m.features.contains("custom-equalizer"));
        assert!(m.features.contains("bass-engine"));
        assert!(m.features.contains("find-device"));
        assert!(m.features.contains("spatial-configured"));
        assert!(m.features.contains("dual-device"));
        assert_eq!(m.noise_groups.len(), 3);
        // 内置 EQ：均衡（默认）id0 / 深海低音 id1 / 纯净人声 id2 / 明快清亮 id3 / 澄澈人声 id7
        assert_eq!(m.eq_presets.len(), 5);
        assert_eq!(m.eq_presets[0], (0, "均衡（默认）".to_string()));
        assert!(m.eq_presets.iter().any(|(id, n)| *id == 7 && n == "澄澈人声"));
    }

    #[test]
    fn capability_intersects_commands_and_resolves_spatial() {
        let mut commands: HashSet<u16> = HashSet::new();
        for c in [
            cmd::NOISE_CANCELLATION,
            cmd::SET_NOISE_CANCELLATION,
            cmd::CURRENT_EQUALIZER,
            cmd::SET_EQUALIZER,
            cmd::SET_FIND_DEVICE,
            cmd::GAME_SOUND,
            cmd::SET_GAME_SOUND,
            cmd::SPATIAL_AUDIO,
            cmd::SET_SPATIAL_AUDIO,
            cmd::SET_FEATURE,
            cmd::SET_BASS_ENGINE,
            cmd::BASS_ENGINE,
            cmd::MULTI_DEVICE_INFORMATION,
            cmd::OPERATE_MULTI_DEVICE,
            cmd::HEARING_ENHANCEMENT,
            cmd::SET_HEARING_ENHANCEMENT,
        ] {
            commands.insert(c);
        }
        let cap = load_capability("062014", "OnePlus Buds Pro 2", &commands, None);
        assert!(cap.known_model);
        assert_eq!(cap.model_name, "OnePlus Buds Pro 2");
        assert!(cap.supports_noise());
        assert!(cap.supports_spatial_audio());
        assert!(!cap.supports_feature("spatial-sound"));
        assert!(cap.supports_feature("spatial-audio"));
        assert!(cap.supports_feature("hearing-enhancement"));
        assert!(cap.supports_feature("spine-health") == false);
        let opts = noise_options(&cap);
        let nc = opts.iter().find(|o| o.key == "NC").expect("降噪分组");
        assert_eq!(nc.label, "降噪");
        assert_eq!(nc.children.len(), 4);
        assert!(opts.iter().any(|o| o.key == "Off" && o.protocol_index == 0 && o.children.is_empty()));
        assert!(opts.iter().any(|o| o.key == "Transparency" && o.protocol_index == 2 && o.children.is_empty()));
    }
}
