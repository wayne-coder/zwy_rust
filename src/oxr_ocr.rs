//! 在线识别：把剪贴板截图上传到 `free-oxr.somark.cn`（SoMark OXR 文档解析）
//! 取文字。
//!
//! 这个通道**默认开启**：每次「识别图片」会先上传截图；失败再走本地 OCR。
//! 如需关闭，在 `<exe>/XZG_Data/ocr.txt` 写 `online=0`，程序即保持完全离线。
//! 开启后截图会离开本机，注单内容属于敏感数据。
//!
//! 接口是异步的：
//! - `POST /api/v1/parse/async`       multipart 上传图片 → `data.task_id`
//! - `POST /api/v1/parse/async_check` 轮询任务 → `data.status` /
//!   `data.result.outputs.json.pages[].blocks[].content`
//!
//! 结果按块（block）顺序拼成纯文本；JSON 布局缺失时退回 `outputs.markdown`。
//! 拼出的文本最后交给 [`crate::ocr_post`] 做二次处理（标记替换 /
//! 属性词与数字过滤），只保留注单解析需要的词法内容。

use std::ffi::c_void;
use std::io::Cursor;
use std::ptr;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::ocr::Bitmap;

const HOST: &str = "free-oxr.somark.cn";
const SUBMIT_PATH: &str = "/api/v1/parse/async";
const CHECK_PATH: &str = "/api/v1/parse/async_check";
const BOUNDARY: &str = "----XZGFormBoundary7MA4YWxkTrZu0gW";
/// 参考演示页：每 650ms 查一次任务状态。
const POLL_INTERVAL: Duration = Duration::from_millis(700);
/// 上传 + 排队 + 解析的总等待上限。演示服务排队时也可能要等几十秒。
const POLL_TIMEOUT: Duration = Duration::from_secs(60);
const HTTP_TIMEOUT_MS: u32 = 60_000;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

/// 识别一张剪贴板位图。阻塞，必须在后台线程调用。
pub fn recognize(bitmap: &Bitmap) -> Result<String, String> {
    let png = encode_png(bitmap)?;
    let task_id = submit(&png)?;
    let result = poll(&task_id)?;
    let text = extract_text(&result).ok_or_else(|| "在线识别没有返回文字".to_string())?;
    // 只处理联网结果：把整段文档文字收敛成注单词法序列。
    Ok(crate::ocr_post::postprocess(&text))
}

fn encode_png(bitmap: &Bitmap) -> Result<Vec<u8>, String> {
    let img = image::RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.rgba.clone())
        .ok_or_else(|| "位图尺寸与像素数据不一致".to_string())?;
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| format!("编码截图失败：{e}"))?;
    Ok(out)
}

// ── multipart ────────────────────────────────────────────────────────────

fn push_text_part(body: &mut Vec<u8>, name: &str, value: &str) {
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .as_bytes(),
    );
}

fn finish_body(body: &mut Vec<u8>) {
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
}

/// 与演示页 `parseForm` 的字段保持一致。
fn submit_body(png: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(png.len() + 1024);
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"screenshot.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(png);
    body.extend_from_slice(b"\r\n");
    push_text_part(&mut body, "output_formats", "markdown");
    push_text_part(&mut body, "output_formats", "json");
    push_text_part(
        &mut body,
        "extra",
        &json!({
            "temperature": 0.0,
            "top_p": 1.0,
            "repetition_penalty": 1.0,
        })
        .to_string(),
    );
    push_text_part(
        &mut body,
        "feature_config",
        &json!({ "keep_header_footer": false }).to_string(),
    );
    finish_body(&mut body);
    body
}

fn check_body(task_id: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(256);
    push_text_part(&mut body, "task_id", task_id);
    finish_body(&mut body);
    body
}

fn content_type() -> String {
    format!("multipart/form-data; boundary={BOUNDARY}")
}

// ── HTTP（WinHTTP） ──────────────────────────────────────────────────────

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

struct Response {
    status: u16,
    value: Option<Value>,
}

/// POST 一段 multipart 到固定主机。`Err` 只表示网络层失败。
fn post(path: &str, body: &[u8]) -> Result<Response, String> {
    let agent = wide("WechatViewer/1.0");
    let host = wide(HOST);
    let path = wide(path);
    let verb = wide("POST");
    let headers = wide(&format!(
        "Content-Type: {}\r\nAccept: application/json\r\n",
        content_type()
    ));

    unsafe {
        let session = Handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            ptr::null(),
            ptr::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("打开网络会话失败".to_string());
        }
        let t = HTTP_TIMEOUT_MS as i32;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, t, t);

        let connect = Handle(WinHttpConnect(
            session.0,
            host.as_ptr(),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if connect.0.is_null() {
            return Err(format!("连接 {HOST} 失败"));
        }

        let request = Handle(WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path.as_ptr(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err("创建 HTTP 请求失败".to_string());
        }

        if WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            u32::MAX,
            body.as_ptr() as *const c_void,
            body.len() as u32,
            body.len() as u32,
            0,
        ) == 0
        {
            return Err(format!("上传到 {HOST} 失败"));
        }
        if WinHttpReceiveResponse(request.0, ptr::null_mut()) == 0 {
            return Err(format!("{HOST} 没有响应"));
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

        let mut data = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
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
            if data.len() > MAX_RESPONSE {
                return Err("在线识别返回的数据过大".to_string());
            }
        }

        Ok(Response {
            status: status as u16,
            value: serde_json::from_slice(&data).ok(),
        })
    }
}

// ── 提交 / 轮询 ───────────────────────────────────────────────────────────

fn api_error(v: &Value, fallback: &str) -> String {
    for key in ["detail", "message", "error"] {
        match &v[key] {
            Value::String(s) if !s.trim().is_empty() => return s.clone(),
            Value::Object(o) => {
                if let Some(s) = o.get("message").and_then(Value::as_str) {
                    return s.to_string();
                }
            }
            _ => {}
        }
    }
    fallback.to_string()
}

fn submit(png: &[u8]) -> Result<String, String> {
    let resp = post(SUBMIT_PATH, &submit_body(png))?;
    let v = resp
        .value
        .ok_or_else(|| format!("在线识别返回了无效数据（HTTP {}）", resp.status))?;
    if resp.status != 200 || v["code"].as_i64() != Some(0) {
        return Err(format!(
            "提交识别任务失败：{}",
            api_error(&v, &format!("HTTP {}", resp.status))
        ));
    }
    v["data"]["task_id"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "提交识别任务失败：返回里没有 task_id".to_string())
}

fn poll(task_id: &str) -> Result<Value, String> {
    let deadline = Instant::now() + POLL_TIMEOUT;
    let mut last_error = String::new();
    while Instant::now() < deadline {
        std::thread::sleep(POLL_INTERVAL);
        let resp = match post(CHECK_PATH, &check_body(task_id)) {
            Ok(resp) => resp,
            Err(e) => {
                // 网络抖一下不终止：继续查到超时，错误留给最后展示。
                last_error = e;
                continue;
            }
        };
        let Some(v) = resp.value else {
            last_error = format!("查询识别结果失败：HTTP {}", resp.status);
            continue;
        };
        if resp.status != 200 || v["code"].as_i64() != Some(0) {
            return Err(format!(
                "查询识别结果失败：{}",
                api_error(&v, &format!("HTTP {}", resp.status))
            ));
        }
        let data = &v["data"];
        match data["status"].as_str() {
            Some("SUCCESS") => return Ok(data["result"].clone()),
            Some("FAILED") => {
                return Err(format!(
                    "在线识别失败：{}",
                    api_error(data, "服务端未给出原因")
                ));
            }
            _ => {}
        }
    }
    if last_error.is_empty() {
        Err("在线识别超时（60 秒）".to_string())
    } else {
        Err(format!("在线识别超时（60 秒）：{last_error}"))
    }
}

// ── 取文字 ───────────────────────────────────────────────────────────────

/// 按页 / 块顺序拼出纯文本。块顺序以 API 返回的 `idx` 为准。
fn extract_text(result: &Value) -> Option<String> {
    if let Some(pages) = result["outputs"]["json"]["pages"].as_array() {
        let mut out: Vec<String> = Vec::new();
        for page in pages {
            let Some(blocks) = page["blocks"].as_array() else {
                continue;
            };
            let mut ordered: Vec<&Value> = blocks.iter().collect();
            ordered.sort_by_key(|b| b["idx"].as_i64().unwrap_or(0));
            for block in ordered {
                if let Some(text) = block["content"].as_str() {
                    let text = text.trim();
                    if !text.is_empty() {
                        out.push(text.to_string());
                    }
                }
            }
        }
        if !out.is_empty() {
            return Some(out.join("\n"));
        }
    }
    let markdown = result["outputs"]["markdown"].as_str()?.trim();
    (!markdown.is_empty()).then(|| markdown.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit_body_has_expected_fields() {
        let body = submit_body(b"\x89PNG");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"file\"; filename=\"screenshot.png\""));
        assert!(text.contains("name=\"output_formats\"\r\n\r\nmarkdown"));
        assert!(text.contains("name=\"output_formats\"\r\n\r\njson"));
        assert!(text.contains("\"temperature\":0.0"));
        assert!(text.ends_with(&format!("--{BOUNDARY}--\r\n")));
        // 图片字节原样嵌在 multipart 里。
        assert!(body.windows(4).any(|w| w == b"\x89PNG"));
    }

    #[test]
    fn extracts_blocks_in_idx_order() {
        let result = json!({
            "outputs": {
                "json": {
                    "pages": [{
                        "page_num": 0,
                        "blocks": [
                            {"idx": 1, "content": "特码各200元", "type": "Text"},
                            {"idx": 0, "content": "168 三中三各150元", "type": "Text"},
                            {"idx": 2, "content": "  ", "type": "Text"},
                        ]
                    }]
                },
                "markdown": "不会用到"
            }
        });
        assert_eq!(
            extract_text(&result).unwrap(),
            "168 三中三各150元\n特码各200元"
        );
    }

    #[test]
    fn falls_back_to_markdown() {
        let result = json!({ "outputs": { "markdown": "  三中三各100  \n" } });
        assert_eq!(extract_text(&result).unwrap(), "三中三各100");
        assert!(extract_text(&json!({ "outputs": {} })).is_none());
    }

    #[test]
    fn api_error_prefers_detail() {
        assert_eq!(
            api_error(&json!({"message": "任务已提交", "detail": "限额"}), "x"),
            "限额"
        );
        assert_eq!(api_error(&json!({"error": {"message": "忙"}}), "x"), "忙");
        assert_eq!(api_error(&json!({}), "x"), "x");
    }
}
