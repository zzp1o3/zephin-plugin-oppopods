//! Windows 经典蓝牙：已连接设备枚举、RFCOMM 连接、SDP 通道查询。
//! 按上游 `WindowsBluetoothDiscoveryCore` / `WindowsRfcommConnection` 的 Win32 + Winsock 逻辑重写。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};

const AF_BTH: i32 = 32;
const SOCK_STREAM: i32 = 1;
const BTHPROTO_RFCOMM: i32 = 3;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_SNDTIMEO: i32 = 0x1005;
const SO_RCVTIMEO: i32 = 0x1006;
const SO_ERROR: i32 = 0x1007;
/// RFCOMM 单次发送超时（毫秒），避免对端不读时写线程无限阻塞。
const SEND_TIMEOUT_MS: i32 = 1500;
const FIONBIO: i32 = -2147195266; // 0x8004667E
const WSA_WOULD_BLOCK: i32 = 10035;
const WSA_TIMED_OUT: i32 = 10060;
const INVALID_SOCKET: usize = usize::MAX;
const NS_BTH: i32 = 16;
const LUP_FLUSHCACHE: u32 = 0x1000;
const LUP_RETURN_ALL: u32 = 0x0FF0;

pub const MELODY_SERVICE_UUID: &str = "0000079A-D102-11E1-9B23-00025B00A5A5";
const PUBLIC_BROWSE_GROUP: &str = "00001002-0000-1000-8000-00805F9B34FB";

#[derive(Clone, Debug)]
pub struct DeviceCandidate {
    pub address: u64,
    pub name: String,
    pub service_ids: Vec<String>,
    /// 当前是否处于已连接状态；false 表示仅在系统里配对/记忆过。
    pub connected: bool,
}

impl DeviceCandidate {
    pub fn address_hex(&self) -> String {
        format!("{:012X}", self.address)
    }

    pub fn has_melody_service(&self) -> bool {
        self.service_ids
            .iter()
            .any(|s| is_melody_service_id(s))
    }
}

pub fn is_melody_service_id(id: &str) -> bool {
    let s = id.trim().trim_matches(['{', '}']).to_lowercase();
    s == MELODY_SERVICE_UUID.to_lowercase()
        || s.starts_with("9a070000") // GUID 小端十六进制形式
        || s.starts_with("0000079a") // 未重排的十六进制
}

pub fn is_oppo_family_name(name: &str) -> bool {
    let n = name.to_lowercase();
    ["oppo", "oneplus", "enco", "realme", "一加", "真我"]
        .iter()
        .any(|k| n.contains(k))
}

pub fn is_oppo_candidate(c: &DeviceCandidate) -> bool {
    c.has_melody_service() || is_oppo_family_name(&c.name)
}

// ───────────────────────────── Win32 蓝牙设备枚举

#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[repr(C)]
struct BluetoothDeviceInfo {
    size: u32,
    address: u64,
    class_of_device: u32,
    connected: i32,
    remembered: i32,
    authenticated: i32,
    last_seen: SystemTime,
    last_used: SystemTime,
    name: [u16; 248],
}

#[repr(C)]
struct BluetoothDeviceSearchParams {
    size: u32,
    return_authenticated: i32,
    return_remembered: i32,
    return_unknown: i32,
    return_connected: i32,
    issue_inquiry: i32,
    timeout_multiplier: u8,
    radio: *mut c_void,
}

type FindFirstFn =
    unsafe extern "system" fn(*mut BluetoothDeviceSearchParams, *mut BluetoothDeviceInfo) -> *mut c_void;
type FindNextFn = unsafe extern "system" fn(*mut c_void, *mut BluetoothDeviceInfo) -> i32;
type FindCloseFn = unsafe extern "system" fn(*mut c_void) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

struct BthProps {
    find_first: FindFirstFn,
    find_next: FindNextFn,
    find_close: FindCloseFn,
}

fn bthprops() -> Option<&'static BthProps> {
    static FUNCS: OnceLock<Option<BthProps>> = OnceLock::new();
    FUNCS
        .get_or_init(|| unsafe {
            let dll: Vec<u16> = "bthprops.cpl"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let module = LoadLibraryW(dll.as_ptr());
            if module.is_null() {
                return None;
            }
            let sym = |name: &str| -> *mut c_void {
                let mut n: Vec<u8> = name.bytes().collect();
                n.push(0);
                GetProcAddress(module, n.as_ptr())
            };
            let first = sym("BluetoothFindFirstDevice");
            let next = sym("BluetoothFindNextDevice");
            let close = sym("BluetoothFindDeviceClose");
            if first.is_null() || next.is_null() || close.is_null() {
                return None;
            }
            Some(BthProps {
                find_first: std::mem::transmute(first),
                find_next: std::mem::transmute(next),
                find_close: std::mem::transmute(close),
            })
        })
        .as_ref()
}

fn read_device_name(info: &BluetoothDeviceInfo) -> String {
    let mut len = 0usize;
    while len < info.name.len() && info.name[len] != 0 {
        len += 1;
    }
    String::from_utf16_lossy(&info.name[..len]).trim().to_string()
}

/// 列举已连接（或已配对）的经典蓝牙设备；失败时返回空列表。
pub fn list_connected_devices() -> Vec<DeviceCandidate> {
    let mut out = Vec::new();
    if let Some(api) = bthprops() {
        unsafe {
            let mut search = BluetoothDeviceSearchParams {
                size: std::mem::size_of::<BluetoothDeviceSearchParams>() as u32,
                return_authenticated: 1,
                return_remembered: 1,
                return_unknown: 0,
                return_connected: 1,
                issue_inquiry: 0,
                timeout_multiplier: 0,
                radio: std::ptr::null_mut(),
            };
            let mut info: BluetoothDeviceInfo = std::mem::zeroed();
            info.size = std::mem::size_of::<BluetoothDeviceInfo>() as u32;
            let handle = (api.find_first)(&mut search, &mut info);
            if handle.is_null() {
                return out;
            }
            loop {
                let address = info.address & 0xFFFF_FFFF_FFFF;
                // 保留已连接与已配对（remembered）设备：未连接耳机需要能够在面板里手动连接
                // 或由自动连接流程主动发起 RFCOMM 连接。
                if address != 0 && (info.connected != 0 || info.remembered != 0) {
                    let name = read_device_name(&info);
                    let name = if name.is_empty() {
                        format!("耳机 {address:012X}")
                    } else {
                        name
                    };
                    out.push(DeviceCandidate {
                        address,
                        name,
                        service_ids: read_service_ids(address),
                        connected: info.connected != 0,
                    });
                }
                info = std::mem::zeroed();
                info.size = std::mem::size_of::<BluetoothDeviceInfo>() as u32;
                if (api.find_next)(handle, &mut info) == 0 {
                    break;
                }
            }
            (api.find_close)(handle);
        }
    }
    // 同一地址可能同时以“已连接”和“已配对”两条记录返回：已连接优先，再按名称排序去重。
    out.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.address.cmp(&b.address))
    });
    out.dedup_by(|a, b| a.address == b.address);
    out
}

fn read_reg_subkeys(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let wide: Vec<u16> = path
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut key = HKEY::default();
        let res = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            windows::core::PCWSTR(wide.as_ptr()),
            Some(0),
            KEY_READ,
            &mut key,
        );
        if res != ERROR_SUCCESS {
            return out;
        }
        let mut index = 0u32;
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let res = RegEnumKeyExW(
                key,
                index,
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if res != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            index += 1;
        }
        let _ = RegCloseKey(key);
    }
    out
}

fn read_service_ids(address: u64) -> Vec<String> {
    let addr = format!("{address:012X}");
    let mut ids = Vec::new();
    // 兼容两种 Windows 缓存布局
    let paths = [
        format!("SYSTEM\\CurrentControlSet\\Services\\BTHPORT\\Parameters\\Services\\{addr}"),
        format!("SYSTEM\\CurrentControlSet\\Services\\BTHPORT\\Parameters\\Devices\\{addr}\\Services"),
    ];
    for path in paths {
        for name in read_reg_subkeys(&path) {
            if !ids.contains(&name) {
                ids.push(name);
            }
        }
    }
    ids
}

// ───────────────────────────── Winsock RFCOMM

#[repr(C, align(8))]
struct WsaData {
    data: [u8; 512],
}

#[repr(C)]
struct FdSet {
    fd_count: u32,
    fd_array: [usize; 64],
}

#[repr(C)]
struct TimeVal {
    tv_sec: i32,
    tv_usec: i32,
}

#[repr(C)]
struct SocketAddress {
    lp_sockaddr: *mut u8,
    i_sockaddr_length: i32,
}

#[repr(C)]
struct CsAddrInfo {
    local_addr: SocketAddress,
    remote_addr: SocketAddress,
    i_socket_type: i32,
    i_protocol: i32,
}

#[repr(C)]
struct WsaQuerySet {
    dw_size: u32,
    lpsz_service_instance_name: *const u16,
    lp_service_class_id: *const u8,
    lpsz_comment: *const u16,
    dw_name_space: i32,
    lp_ns_provider_id: *const u8,
    lpsz_context: *const u16,
    dw_number_of_protocols: i32,
    lpafp_protocols: *const c_void,
    lpsz_query_string: *const u16,
    dw_number_of_cs_addrs: i32,
    lpcsa_buffer: *mut CsAddrInfo,
    dw_output_flags: i32,
    lp_blob: *const c_void,
}

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSAStartup(version: u16, data: *mut WsaData) -> i32;
    fn socket(af: i32, ty: i32, protocol: i32) -> usize;
    fn connect(s: usize, name: *const u8, namelen: i32) -> i32;
    fn send(s: usize, buf: *const u8, len: i32, flags: i32) -> i32;
    fn recv(s: usize, buf: *mut u8, len: i32, flags: i32) -> i32;
    fn shutdown(s: usize, how: i32) -> i32;
    fn closesocket(s: usize) -> i32;
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    fn getsockopt(
        s: usize,
        level: i32,
        optname: i32,
        optval: *mut u8,
        optlen: *mut i32,
    ) -> i32;
    fn ioctlsocket(s: usize, cmd: i32, arg: *mut u32) -> i32;
    fn select(
        nfds: i32,
        readfds: *mut FdSet,
        writefds: *mut FdSet,
        exceptfds: *mut FdSet,
        timeout: *const TimeVal,
    ) -> i32;
    fn WSAGetLastError() -> i32;
    fn WSALookupServiceBeginW(
        queryset: *const WsaQuerySet,
        flags: u32,
        handle: *mut *mut c_void,
    ) -> i32;
    fn WSALookupServiceNextW(
        handle: *mut c_void,
        flags: u32,
        buffer_len: *mut i32,
        results: *mut WsaQuerySet,
    ) -> i32;
    fn WSALookupServiceEnd(handle: *mut c_void) -> i32;
}

fn ensure_wsa() {
    static WSA: OnceLock<bool> = OnceLock::new();
    WSA.get_or_init(|| {
        let mut data = WsaData { data: [0; 512] };
        unsafe { WSAStartup(0x0202, &mut data) == 0 }
    });
}

/// 解析 UUID 字符串为标准小端 GUID 字节序列。
pub fn guid_bytes(uuid: &str) -> Option<[u8; 16]> {
    let parts: Vec<&str> = uuid.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
    {
        return None;
    }
    let hex = |s: &str| -> Option<Vec<u8>> {
        if s.len() % 2 != 0 {
            return None;
        }
        let mut out = Vec::with_capacity(s.len() / 2);
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let pair = std::str::from_utf8(&bytes[i..i + 2]).ok()?;
            out.push(u8::from_str_radix(pair, 16).ok()?);
            i += 2;
        }
        Some(out)
    };
    let mut out = [0u8; 16];
    let d1 = hex(parts[0])?;
    let d2 = hex(parts[1])?;
    let d3 = hex(parts[2])?;
    let d4 = hex(parts[3])?;
    let d5 = hex(parts[4])?;
    out[0..4].copy_from_slice(&[d1[3], d1[2], d1[1], d1[0]]);
    out[4..6].copy_from_slice(&[d2[1], d2[0]]);
    out[6..8].copy_from_slice(&[d3[1], d3[0]]);
    out[8..10].copy_from_slice(&d4);
    out[10..16].copy_from_slice(&d5);
    Some(out)
}

/// SDP 查询指定服务（或 null 时枚举全部服务）的 RFCOMM 通道号。
pub fn enumerate_rfcomm_channels(address: u64, service_uuid: Option<&str>) -> Vec<u32> {
    ensure_wsa();
    let mut channels = Vec::new();
    let uuid = service_uuid.unwrap_or(PUBLIC_BROWSE_GROUP);
    let Some(guid) = guid_bytes(uuid) else {
        return channels;
    };
    let mut context: Vec<u16> = format!("{:012X}", address)
        .as_bytes()
        .chunks(2)
        .map(|c| std::str::from_utf8(c).unwrap_or("00").to_string())
        .collect::<Vec<_>>()
        .join(":")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let qs = WsaQuerySet {
        dw_size: std::mem::size_of::<WsaQuerySet>() as u32,
        lpsz_service_instance_name: std::ptr::null(),
        lp_service_class_id: guid.as_ptr(),
        lpsz_comment: std::ptr::null(),
        dw_name_space: NS_BTH,
        lp_ns_provider_id: std::ptr::null(),
        lpsz_context: context.as_mut_ptr(),
        dw_number_of_protocols: 0,
        lpafp_protocols: std::ptr::null(),
        lpsz_query_string: std::ptr::null(),
        dw_number_of_cs_addrs: 0,
        lpcsa_buffer: std::ptr::null_mut(),
        dw_output_flags: 0,
        lp_blob: std::ptr::null(),
    };
    unsafe {
        let mut handle: *mut c_void = std::ptr::null_mut();
        let flags = LUP_FLUSHCACHE | LUP_RETURN_ALL;
        if WSALookupServiceBeginW(&qs, flags, &mut handle) != 0 {
            return channels;
        }
        let mut buf = vec![0u64; 1024]; // 8KB，8 字节对齐
        loop {
            let mut size = (buf.len() * 8) as i32;
            let res = WSALookupServiceNextW(handle, flags, &mut size, buf.as_mut_ptr() as *mut WsaQuerySet);
            if res != 0 {
                let err = WSAGetLastError();
                if err == 10108 || err == 10110 {
                    break;
                }
                if err == 10040 {
                    let new_len = (size.max(0) as usize).max(buf.len() * 16);
                    if new_len > 256 * 1024 {
                        break;
                    }
                    buf = vec![0u64; (new_len + 7) / 8];
                    // WSAEFAULT 后需要重新发起 Next
                    let mut size = (buf.len() * 8) as i32;
                    let res = WSALookupServiceNextW(
                        handle,
                        flags,
                        &mut size,
                        buf.as_mut_ptr() as *mut WsaQuerySet,
                    );
                    if res != 0 {
                        let err = WSAGetLastError();
                        if err == 10108 || err == 10110 {
                            break;
                        }
                        continue;
                    }
                } else {
                    break;
                }
            }
            let result = &*(buf.as_ptr() as *const WsaQuerySet);
            if result.lpcsa_buffer.is_null() || result.dw_number_of_cs_addrs <= 0 {
                continue;
            }
            let count = result.dw_number_of_cs_addrs as usize;
            for i in 0..count.min(64) {
                let cs = &*result.lpcsa_buffer.add(i);
                let sa = cs.remote_addr.lp_sockaddr;
                if sa.is_null() {
                    continue;
                }
                let port = std::ptr::read_unaligned(sa.add(26) as *const u32);
                if (1..=30).contains(&port) {
                    let port = port as u32;
                    if !channels.contains(&port) {
                        channels.push(port);
                    }
                }
            }
        }
        let _ = WSALookupServiceEnd(handle);
    }
    channels
}

enum ConnectError {
    Wsa(i32),
}

fn try_connect(
    address: u64,
    service_guid: Option<&[u8; 16]>,
    port: u32,
    timeout_us: u32,
) -> Result<RawSocket, ConnectError> {
    ensure_wsa();
    unsafe {
        let s = socket(AF_BTH, SOCK_STREAM, BTHPROTO_RFCOMM);
        if s == 0 || s == INVALID_SOCKET {
            return Err(ConnectError::Wsa(WSAGetLastError()));
        }
        let mut addr = [0u8; 30];
        addr[0..2].copy_from_slice(&(AF_BTH as u16).to_le_bytes());
        addr[2..10].copy_from_slice(&address.to_le_bytes());
        if let Some(guid) = service_guid {
            addr[10..26].copy_from_slice(guid);
        }
        addr[26..30].copy_from_slice(&port.to_le_bytes());
        let mut non_blocking: u32 = 1;
        ioctlsocket(s, FIONBIO, &mut non_blocking);
        let rc = connect(s, addr.as_ptr(), addr.len() as i32);
        if rc != 0 {
            let err = WSAGetLastError();
            if err != WSA_WOULD_BLOCK {
                closesocket(s);
                return Err(ConnectError::Wsa(err));
            }
        }
        let mut write = FdSet {
            fd_count: 1,
            fd_array: [0; 64],
        };
        write.fd_array[0] = s;
        let mut errors = FdSet {
            fd_count: 1,
            fd_array: [0; 64],
        };
        errors.fd_array[0] = s;
        let timeout = TimeVal {
            tv_sec: (timeout_us / 1_000_000) as i32,
            tv_usec: (timeout_us % 1_000_000) as i32,
        };
        let selected = select(
            0,
            std::ptr::null_mut(),
            &mut write,
            &mut errors,
            &timeout,
        );
        if selected <= 0 {
            let err = if selected == 0 {
                WSA_TIMED_OUT
            } else {
                WSAGetLastError()
            };
            closesocket(s);
            return Err(ConnectError::Wsa(err));
        }
        let mut so_error: i32 = 0;
        let mut len = 4i32;
        if getsockopt(
            s,
            SOL_SOCKET,
            SO_ERROR,
            &mut so_error as *mut i32 as *mut u8,
            &mut len,
        ) != 0
            || so_error != 0
        {
            let err = if so_error != 0 {
                so_error
            } else {
                WSAGetLastError()
            };
            closesocket(s);
            return Err(ConnectError::Wsa(err));
        }
        non_blocking = 0;
        ioctlsocket(s, FIONBIO, &mut non_blocking);
        let recv_timeout: i32 = 400;
        setsockopt(
            s,
            SOL_SOCKET,
            SO_RCVTIMEO,
            &recv_timeout as *const i32 as *const u8,
            4,
        );
        // 写超时：对端无响应时 send_all 不会无限期阻塞 Worker。
        let send_timeout: i32 = SEND_TIMEOUT_MS;
        setsockopt(
            s,
            SOL_SOCKET,
            SO_SNDTIMEO,
            &send_timeout as *const i32 as *const u8,
            4,
        );
        Ok(RawSocket::new(s))
    }
}

pub enum RecvOutcome {
    Data(usize),
    Timeout,
    Closed,
}

/// 连接的 Winsock RFCOMM 套接字封装。
pub struct RawSocket {
    socket: Arc<AtomicUsize>,
    write_lock: Mutex<()>,
}

impl RawSocket {
    fn new(s: usize) -> Self {
        Self {
            socket: Arc::new(AtomicUsize::new(s)),
            write_lock: Mutex::new(()),
        }
    }

    pub fn send_all(&self, data: &[u8]) -> Result<(), String> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let s = self.socket.load(Ordering::SeqCst);
        if s == 0 || s == INVALID_SOCKET {
            return Err("连接已关闭".into());
        }
        let mut offset = 0usize;
        while offset < data.len() {
            let n = unsafe {
                send(
                    s,
                    data[offset..].as_ptr(),
                    (data.len() - offset) as i32,
                    0,
                )
            };
            if n <= 0 {
                let wsa = unsafe { WSAGetLastError() };
                return Err(format!("RFCOMM 发送失败（WSA={wsa}）"));
            }
            offset += n as usize;
        }
        Ok(())
    }

    pub fn recv(&self, buf: &mut [u8]) -> RecvOutcome {
        let s = self.socket.load(Ordering::SeqCst);
        if s == 0 || s == INVALID_SOCKET {
            return RecvOutcome::Closed;
        }
        let n = unsafe { recv(s, buf.as_mut_ptr(), buf.len() as i32, 0) };
        if n > 0 {
            return RecvOutcome::Data(n as usize);
        }
        if n == 0 {
            return RecvOutcome::Closed;
        }
        let wsa = unsafe { WSAGetLastError() };
        if wsa == WSA_TIMED_OUT || wsa == WSA_WOULD_BLOCK {
            RecvOutcome::Timeout
        } else {
            RecvOutcome::Closed
        }
    }

    pub fn close(&self) {
        let s = self.socket.swap(0, Ordering::SeqCst);
        if s != 0 && s != INVALID_SOCKET {
            unsafe {
                shutdown(s, 2);
                closesocket(s);
            }
        }
    }
}

impl Drop for RawSocket {
    fn drop(&mut self) {
        self.close();
    }
}

/// 按上游连接策略打开 Melody 服务 RFCOMM：SDP 解析通道 → 服务 UUID 端口 0 → 全部 SDP 通道 → 裸通道 1/15。
pub fn open_rfcomm(address: u64, allow_bare: bool) -> Result<RawSocket, String> {
    open_rfcomm_until(address, allow_bare, None, None)
}

/// 带取消标志与总截止时间的连接入口：每次尝试前检查取消/超时，单次尝试超时不超过剩余时间。
pub fn open_rfcomm_until(
    address: u64,
    allow_bare: bool,
    cancel: Option<&AtomicBool>,
    deadline: Option<Instant>,
) -> Result<RawSocket, String> {
    ensure_wsa();
    let cancelled = || cancel.map(|c| c.load(Ordering::SeqCst)).unwrap_or(false);
    let remaining_us = |deadline: Option<Instant>| -> Option<u32> {
        deadline.map(|d| {
            let now = Instant::now();
            if now >= d {
                0
            } else {
                (d - now).as_micros().min(u32::MAX as u128) as u32
            }
        })
    };
    let check_abort = || -> Result<(), String> {
        if cancelled() {
            return Err("连接已取消".into());
        }
        if remaining_us(deadline) == Some(0) {
            return Err("连接超时".into());
        }
        Ok(())
    };
    check_abort()?;
    let melody_guid = guid_bytes(MELODY_SERVICE_UUID).ok_or("无效的 Melody UUID")?;
    let resolved = enumerate_rfcomm_channels(address, Some(MELODY_SERVICE_UUID))
        .into_iter()
        .next();
    check_abort()?;
    let mut attempts: Vec<(String, Option<[u8; 16]>, u32, u32)> = Vec::new();
    if let Some(channel) = resolved {
        attempts.push((format!("SDP-chan-{channel}"), None, channel, 500_000));
    }
    attempts.push(("Service-UUID".into(), Some(melody_guid), 0, 500_000));
    for channel in enumerate_rfcomm_channels(address, None) {
        if attempts.iter().any(|(_, g, p, _)| g.is_none() && *p == channel) {
            continue;
        }
        attempts.push((format!("SDP-all-{channel}"), None, channel, 500_000));
    }
    if allow_bare {
        attempts.push(("Channel-1".into(), None, 1, 500_000));
        attempts.push(("Channel-15".into(), None, 15, 500_000));
    }
    let mut last_err = 0i32;
    let mut tried = Vec::new();
    for (label, guid, port, timeout) in attempts {
        check_abort()?;
        let timeout = match remaining_us(deadline) {
            Some(rem) => timeout.min(rem.max(1)),
            None => timeout,
        };
        match try_connect(address, guid.as_ref(), port, timeout) {
            Ok(socket) => {
                // 连接刚建立期间可能已被取消/超时：及时关闭，避免泄漏线程与套接字。
                if cancelled() || remaining_us(deadline) == Some(0) {
                    socket.close();
                    return Err("连接已取消".into());
                }
                return Ok(socket);
            }
            Err(ConnectError::Wsa(code)) => {
                last_err = code;
                tried.push(format!("{label}(port={port},WSA={code})"));
            }
        }
    }
    Err(format!(
        "RFCOMM 连接失败（地址 {address:012X}，最后 WSA={last_err}；尝试：{}）",
        tried.join("、")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_bytes_are_little_endian_header() {
        let g = guid_bytes(MELODY_SERVICE_UUID).unwrap();
        assert_eq!(&g[0..4], &[0x9A, 0x07, 0x00, 0x00]);
        assert_eq!(&g[4..6], &[0x02, 0xD1]);
        assert_eq!(&g[6..8], &[0xE1, 0x11]);
        assert_eq!(&g[8..16], &[0x9B, 0x23, 0x00, 0x02, 0x5B, 0x00, 0xA5, 0xA5]);
        assert!(guid_bytes("bad").is_none());
    }

    #[test]
    fn melody_service_and_family_matching() {
        assert!(is_melody_service_id("0000079a-d102-11e1-9b23-00025b00a5a5"));
        assert!(is_melody_service_id("{0000079A-D102-11E1-9B23-00025B00A5A5}"));
        assert!(is_melody_service_id("9a07000002d1e1119b2300025b00a5a5"));
        assert!(!is_melody_service_id("00001101-0000-1000-8000-00805f9b34fb"));
        assert!(is_oppo_family_name("OnePlus Buds Pro 2"));
        assert!(is_oppo_family_name("OPPO Enco X2"));
        assert!(is_oppo_family_name("realme Buds Air 5"));
        assert!(is_oppo_family_name("一加 Buds Pro 2"));
        assert!(!is_oppo_family_name("AirPods Pro"));
    }

    #[test]
    fn struct_sizes_match_native_layout() {
        assert_eq!(std::mem::size_of::<BluetoothDeviceInfo>(), 560);
        assert_eq!(std::mem::size_of::<BluetoothDeviceSearchParams>(), 40);
        assert_eq!(std::mem::size_of::<WsaQuerySet>(), 112);
        assert_eq!(std::mem::size_of::<FdSet>(), 520);
        assert_eq!(std::mem::size_of::<CsAddrInfo>(), 40);
    }
}
