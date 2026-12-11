//! 在线自动更新：从自建 HTTP 服务器下载新版本 exe 并替换当前程序。
//!
//! 因为本项目用精简的 GNU 工具链（无 gcc），`self_update` 这类带 TLS 的库编不过，
//! 所以这里**手写**一套零依赖的更新流程，复用 Windows 自带的 WinHTTP：
//!
//! 1. 下载 `<服务器>/update/manifest.json`，格式：
//!    `{"version": "3.0.5", "url": "小掌柜v3.0.5.exe", "sha256": "..."}`
//!    `url` 可相对（相对 manifest 所在目录）或绝对 http(s) 地址。
//! 2. 与当前版本（`CARGO_PKG_VERSION`）比较，无新版则结束。
//! 3. 下载 exe 到临时文件，校验 sha256。
//! 4. 写一个替换脚本，由它等本进程退出后删除旧 exe、放入新 exe 并重启。
//!
//! 配置：更新地址从 `<exe>/XZG_Data/server.json` 的 `updateManifest` 字段读取，
//! 缺省回退到内置默认（与鉴权服务器同一台机器）。

use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;
use std::ptr;

use serde_json::Value;
use sha2::{Digest, Sha256};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    INTERNET_DEFAULT_HTTP_PORT, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

/// 内置默认更新清单地址。
const DEFAULT_MANIFEST_URL: &str = "http://111.228.41.20:8085/update/manifest.json";
/// 网络超时（毫秒）。
const TIMEOUT_MS: i32 = 60_000;

/// 一次更新的完整信息（用于弹窗展示）。
#[derive(Debug, Clone)]
pub struct UpdateInfo {
    /// 新版本号，如 "2.1.3"。
    pub version: String,
    /// 更新精华条目（弹窗主体，3~5 条）：(分类, 内容)。
    pub highlights: Vec<(String, String)>,
    /// 完整更新日志（折叠区展示）。
    pub full: Vec<String>,
}

/// 回传给 UI 的结果。
#[derive(Debug, Clone)]
pub enum UpdateOutcome {
    /// 已是最新版本（携带当前版本号）。
    UpToDate(String),
    /// 发现新版本（携带新版本信息，等待用户确认后安装）。
    Available(UpdateInfo),
    /// 下载进度（携带已下载字节数、总字节数）。
    ///
    /// 总字节数为 0 表示「未知大小」（服务器没给 Content-Length）。
    Progress(u64, u64),
    /// 已下载并准备就绪，重启后生效（携带新版本号）。
    ///
    /// 当前实现里 `install_update` 成功后直接退出进程、不会返回该变体；
    /// 保留它以便将来改成「先下载、提示后再重启」的流程。
    #[allow(dead_code)]
    Updated(String),
    /// 检查 / 更新失败（携带可读错误信息）。
    Failed(String),
}

/// 解析更新清单地址：`server.json` 的 `updateManifest` → 内置默认。
fn resolve_manifest_url() -> String {
    let path = crate::app_data::dir().join("server.json");
    if let Some(raw) = crate::app_data::read_text(&path) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(url) = v.get("updateManifest").and_then(Value::as_str) {
                let url = url.trim();
                if !url.is_empty() {
                    return url.to_string();
                }
            }
        }
    }
    DEFAULT_MANIFEST_URL.to_string()
}

/// 当前 exe 所在目录。
fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

// ── WinHTTP（与 auth.rs 同款封装，但读二进制、支持大文件） ──────────────

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// `(是否 https, 主机, 端口, 路径)`。
fn parse_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return None;
    }
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (
            host_port,
            if secure {
                INTERNET_DEFAULT_HTTPS_PORT
            } else {
                INTERNET_DEFAULT_HTTP_PORT
            },
        ),
    };
    if host.is_empty() {
        return None;
    }
    Some((secure, host.to_string(), port, path.to_string()))
}

/// GET 请求，返回 `(状态码, 响应体字节, 内容总长度)`。失败返回 `Err`。
///
/// `on_progress` 每读一块数据回调一次 `(已下载字节, 总字节)`，用于 UI 展示进度。
/// 总字节来自 `Content-Length` 头，取不到时为 0（表示未知大小）。
fn http_get_with_progress(
    url: &str,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(u16, Vec<u8>, u64), ()> {
    let (secure, host, port, path) = parse_url(url).ok_or(())?;
    let agent = wide("WechatViewer-Updater/1.0");
    let host_w = wide(&host);
    let path_w = wide(&path);
    let verb = wide("GET");

    unsafe {
        let session = Handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            ptr::null(),
            ptr::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(());
        }
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS);

        let connect = Handle(WinHttpConnect(session.0, host_w.as_ptr(), port, 0));
        if connect.0.is_null() {
            return Err(());
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path_w.as_ptr(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            if secure { WINHTTP_FLAG_SECURE } else { 0 },
        ));
        if request.0.is_null() {
            return Err(());
        }
        if WinHttpSendRequest(request.0, ptr::null(), 0, ptr::null(), 0, 0, 0) == 0 {
            return Err(());
        }
        if WinHttpReceiveResponse(request.0, ptr::null_mut()) == 0 {
            return Err(());
        }
        let mut status: u32 = 0;
        let mut len: u32 = 4;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            ptr::null(),
            &mut status as *mut u32 as *mut c_void,
            &mut len,
            ptr::null_mut(),
        );
        // 读取 Content-Length（总字节数），拿不到则记为 0。
        let total = {
            let mut buf = [0u16; 32];
            let mut buf_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
            let ok = WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_LENGTH,
                ptr::null(),
                buf.as_mut_ptr() as *mut c_void,
                &mut buf_len,
                ptr::null_mut(),
            );
            if ok == 0 {
                0u64
            } else {
                let n_chars = buf_len as usize / std::mem::size_of::<u16>();
                let s = String::from_utf16_lossy(&buf[..n_chars]);
                s.trim().parse::<u64>().unwrap_or(0)
            }
        };
        let mut data = Vec::new();
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let mut read: u32 = 0;
            let ok = WinHttpReadData(
                request.0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut read,
            );
            if ok == 0 || read == 0 {
                break;
            }
            data.extend_from_slice(&buf[..read as usize]);
            on_progress(data.len() as u64, total);
        }
        Ok((status as u16, data, total))
    }
}

/// 无进度的 GET（用于拉 manifest 这类小文件）。
fn http_get(url: &str) -> Result<(u16, Vec<u8>), ()> {
    http_get_with_progress(url, |_, _| {}).map(|(s, b, _)| (s, b))
}

// ── 更新主流程 ───────────────────────────────────────────────────────────

/// 仅检查是否有新版本（不下载、不替换、不退出）。
///
/// 返回：
/// - `UpToDate(当前版本)` 已是最新；
/// - `Available(UpdateInfo)` 有新版本，携带版本号 + 更新说明，等用户确认后再安装；
/// - `Failed(错误)` 检查失败。
pub fn check_only() -> UpdateOutcome {
    let manifest_url = resolve_manifest_url();
    let current = env!("CARGO_PKG_VERSION");

    let (status, body) = match http_get(&manifest_url) {
        Ok(v) => v,
        Err(_) => return UpdateOutcome::Failed("无法访问更新服务器".to_string()),
    };
    if status != 200 {
        return UpdateOutcome::Failed(format!("更新服务器返回状态码 {status}"));
    }
    let manifest: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return UpdateOutcome::Failed("更新清单格式错误".to_string()),
    };
    let latest = match manifest.get("version").and_then(Value::as_str) {
        Some(v) => v,
        None => return UpdateOutcome::Failed("更新清单缺少 version".to_string()),
    };

    if !version_newer(latest, current) {
        return UpdateOutcome::UpToDate(current.to_string());
    }

    // 解析更新说明
    let (highlights, full) = parse_release_notes(&manifest);

    UpdateOutcome::Available(UpdateInfo {
        version: latest.to_string(),
        highlights,
        full,
    })
}

/// 从 manifest 里解析更新说明：返回 (highlights, full)。
fn parse_release_notes(manifest: &Value) -> (Vec<(String, String)>, Vec<String>) {
    let notes = match manifest.get("release_notes") {
        Some(v) => v,
        None => return (Vec::new(), Vec::new()),
    };

    let mut highlights = Vec::new();
    if let Some(arr) = notes.get("highlights").and_then(Value::as_array) {
        for item in arr {
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let text = item.get("text").and_then(Value::as_str).unwrap_or("");
            if !text.is_empty() {
                highlights.push((kind, text.to_string()));
            }
        }
    }

    let mut full = Vec::new();
    if let Some(arr) = notes.get("full").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                full.push(s.to_string());
            }
        }
    }
    // 若没给 full，退而用 highlights 拼接，保证折叠区至少有内容。
    if full.is_empty() {
        for (kind, text) in &highlights {
            if kind.is_empty() {
                full.push(text.clone());
            } else {
                full.push(format!("{kind}：{text}"));
            }
        }
    }

    (highlights, full)
}

/// 用户确认后，下载并安装指定版本。
///
/// **成功后直接退出当前进程**（替换脚本已在后台等待），因此不会返回
/// `Updated`——这里保留该变体仅为了语义完整。失败时返回 `Failed`。
///
/// `on_progress` 在下载过程中持续回调 `(已下载字节, 总字节)`，用于 UI 展示进度。
pub fn install_update(
    _info: &UpdateInfo,
    on_progress: impl FnMut(u64, u64) + Send + 'static,
) -> UpdateOutcome {
    let manifest_url = resolve_manifest_url();
    match download_and_install(&manifest_url, on_progress) {
        Ok(()) => std::process::exit(0),
        Err(e) => UpdateOutcome::Failed(e),
    }
}

/// 下载指定版本的 exe 并落地替换。失败返回错误信息。
fn download_and_install(
    manifest_url: &str,
    mut on_progress: impl FnMut(u64, u64) + Send + 'static,
) -> Result<(), String> {
    // 重新拉一次 manifest 拿 url 和 sha256（check 和 install 之间可能更新过，
    // 直接再读一次最稳妥，也避免把 url/sha 塞进 UpdateInfo）。
    let (status, body) = http_get(manifest_url).map_err(|_| "无法访问更新服务器".to_string())?;
    if status != 200 {
        return Err(format!("更新服务器返回状态码 {status}"));
    }
    let manifest: Value =
        serde_json::from_slice(&body).map_err(|_| "更新清单格式错误".to_string())?;
    let asset_url = manifest
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "更新清单缺少 url".to_string())?;
    let expected_sha = manifest
        .get("sha256")
        .and_then(Value::as_str)
        .unwrap_or("");

    let full_url = if asset_url.starts_with("http://") || asset_url.starts_with("https://") {
        asset_url.to_string()
    } else {
        let base = manifest_url
            .rsplit_once('/')
            .map(|(b, _)| b)
            .unwrap_or(manifest_url);
        format!("{base}/{asset_url}")
    };

    let (status, exe_bytes, _total) = http_get_with_progress(&full_url, &mut on_progress)
        .map_err(|_| "下载更新包失败".to_string())?;
    if status != 200 {
        return Err(format!("下载更新包返回状态码 {status}"));
    }
    if exe_bytes.is_empty() {
        return Err("下载的更新包为空".to_string());
    }

    if !expected_sha.is_empty() {
        let actual = format!("{:x}", Sha256::digest(&exe_bytes));
        if !actual.eq_ignore_ascii_case(expected_sha) {
            return Err("更新包校验失败（sha256 不匹配）".to_string());
        }
    }

    // 本地 exe 名：统一用「小掌柜v<版本>.exe」（带版本号，如「小掌柜v3.0.5.exe」）。
    // 服务器上的文件名可能是 ASCII（规避中文上传乱码），但下载后本地重命名为中文名，
    // 让用户一眼看到版本号。
    let version = manifest
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("");
    let new_name = if version.is_empty() {
        asset_url.rsplit('/').next().unwrap_or(asset_url).to_string()
    } else {
        format!("小掌柜v{version}.exe")
    };
    install(exe_bytes, &new_name)
}

/// 简单语义化版本比较：`a > b` 返回 true。
fn version_newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.split(|c: char| c == '.' || c == '-' || c == '+' || c == 'v' || c == 'V')
            .filter_map(|p| p.parse::<u64>().ok())
            .collect()
    };
    let (va, vb) = (parse(a), parse(b));
    va > vb
}

/// 把下载好的新 exe 写入临时位置 + 写替换脚本。完成这一步后，调用方应立即
/// 退出进程，由脚本等本进程退出后删除旧 exe、放入新 exe 并重启。
///
/// `new_name` 是新 exe 的文件名（如「小掌柜v3.0.5.exe」），直接来自 manifest 的
/// url 最后一段。新 exe 先写到 `XZG_Data/update/`，脚本再把它 move 到程序目录。
fn install(exe_bytes: Vec<u8>, new_name: &str) -> Result<(), String> {
    let exe_dir = exe_dir();
    let temp_dir = exe_dir.join("XZG_Data").join("update");
    fs::create_dir_all(&temp_dir).map_err(|e| format!("建更新目录失败：{e}"))?;

    // 清掉 update 目录里上一次可能残留的旧 exe，保证里面只有一个新 exe。
    if let Ok(entries) = fs::read_dir(&temp_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("exe") {
                let _ = fs::remove_file(p);
            }
        }
    }

    // 新 exe 写到 update 目录（文件名带版本号，如「小掌柜v3.0.5.exe」）。
    let new_exe_path = temp_dir.join(new_name);
    fs::write(&new_exe_path, &exe_bytes).map_err(|e| format!("写新版本文件失败：{e}"))?;

    // 写替换脚本：等当前进程退出后删除旧 exe、放入新 exe 并重启。
    // 脚本含「小掌柜」的 GBK 字节，整体按 GBK 代码页被 cmd 识别。
    let pid = std::process::id();
    let script = build_replace_script(pid);
    let script_path = temp_dir.join("apply_update.bat");
    fs::write(&script_path, &script).map_err(|e| format!("写更新脚本失败：{e}"))?;

    // 启动脚本（后台），脚本内部会先等本进程退出。
    let _ = std::process::Command::new("cmd.exe")
        .arg("/C")
        .arg(&script_path)
        .arg(pid.to_string())
        .spawn();

    Ok(())
}

/// 生成 Windows 批处理：等待主程序退出 → 删旧 exe → 放入新 exe → 重启。
///
/// 脚本内容**除「小掌柜」三个字外全为 ASCII**。因为中文 Windows 的 cmd 默认按
/// 本地代码页（GBK）解析 .bat，所以「小掌柜」这处用它的 **GBK 字节**硬编码写入，
/// 其余 ASCII 部分在 GBK 下字节不变，从而整个脚本能被 cmd 正确识别——
/// 无需引入编码转换库（那些会触发 GNU 工具链缺 dlltool 的问题）。
///
/// 脚本位于 `<exe>\XZG_Data\update\apply_update.bat`，于是：
/// - `%~dp0`        = `<exe>\XZG_Data\update\`（新 exe 就在这个目录里）
/// - `%~dp0..\..\`  = `<exe>\`（程序目录，旧 exe 在这里）
///
/// 逻辑：
/// 1. 等本进程（PID）退出；
/// 2. 找到 update 目录里唯一的新 exe（`%~dp0*.exe`）；
/// 3. 删除程序目录里所有「小掌柜」开头的旧 exe（`小掌柜*.exe`——此时新 exe 还在
///    update 目录，程序目录里的「小掌柜*.exe」都是旧的，无论叫「小掌柜.exe」还是
///    「小掌柜vX.Y.Z.exe」都会被清掉；其他无关 exe 一律保留）；
/// 4. 把新 exe move 到程序目录；
/// 5. 启动新 exe，清理脚本自身。
fn build_replace_script(pid: u32) -> Vec<u8> {
    // 「小掌柜」三个字的 GBK 编码（中文 Windows 默认代码页 936）。
    const APP_GBK: &[u8] = &[0xd0, 0xa1, 0xd5, 0xc6, 0xb9, 0xf1];

    let head = format!(
        "@echo off\r\n\
         setlocal enabledelayedexpansion\r\n\
         set \"PID={pid}\"\r\n\
         \r\n\
         rem wait until the running process exits\r\n\
         :waitloop\r\n\
         tasklist /FI \"PID eq %PID%\" 2>nul | find \"%PID%\" >nul\r\n\
         if not errorlevel 1 (\r\n\
             timeout /T 1 /NOBREAK >nul\r\n\
             goto waitloop\r\n\
         )\r\n\
         \r\n\
         rem find the new exe in the update dir\r\n\
         set \"NEW=\"\r\n\
         for %%F in (\"%~dp0*.exe\") do set \"NEW=%%~nxF\"\r\n\
         if not defined NEW (\r\n\
             echo new exe not found\r\n\
             exit /b 1\r\n\
         )\r\n\
         \r\n\
         rem delete old exe whose name starts with the app name (new exe still in update dir)\r\n\
         for %%F in (\"%~dp0..\\..\\"
    );
    let tail = "*.exe\") do del /Q \"%%F\" >nul 2>&1\r\n\
         \r\n\
         rem move the new exe into the app dir\r\n\
         move /Y \"%~dp0%NEW%\" \"%~dp0..\\..\\\" >nul\r\n\
         \r\n\
         rem start the new exe\r\n\
         start \"\" \"%~dp0..\\..\\%NEW%\"\r\n\
         \r\n\
         rem delete this script\r\n\
         del \"%~f0\"\r\n\
         endlocal\r\n";

    let mut out = head.into_bytes();
    out.extend_from_slice(APP_GBK);
    out.extend_from_slice(tail.as_bytes());
    out
}

/// 后台静默检查更新（启动或点「更新」时调用）。结果通过 `tx` 回传。
///
/// 只检查、不安装：发现新版本会回传 `Available(UpdateInfo)`，由 UI 弹窗
/// 让用户确认后再调用 `install_in_background` 真正下载替换。
pub fn check_in_background(tx: std::sync::mpsc::Sender<UpdateOutcome>) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(3));
        let outcome = check_only();
        let _ = tx.send(outcome);
    });
}

/// 后台下载并安装更新（用户确认「立即更新」后调用）。
/// 下载过程中通过 `tx` 持续回传 `Progress` 供 UI 展示进度；
/// 成功后进程会退出并重启，不会回传 `Updated`；失败则回传 `Failed`。
pub fn install_in_background(tx: std::sync::mpsc::Sender<UpdateOutcome>, info: UpdateInfo) {
    std::thread::spawn(move || {
        let progress_tx = tx.clone();
        let outcome = install_update(&info, move |done, total| {
            let _ = progress_tx.send(UpdateOutcome::Progress(done, total));
        });
        let _ = tx.send(outcome);
    });
}
