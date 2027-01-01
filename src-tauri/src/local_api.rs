//! Loopback-only (`127.0.0.1`) HTTP push API supporting JSON notices and PNG/WebP frames.

use crate::broadcaster::BroadcastStatus;
use image::RgbaImage;
use serde_json::{json, Value};
use std::io::Cursor;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Header, Response, Server};

const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_FRAME_DIMENSION: u32 = 2048;
const MAX_FRAME_DECODE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 64 * 1024;

fn decode_frame(bytes: &[u8]) -> image::ImageResult<RgbaImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes));
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_FRAME_DIMENSION);
    limits.max_image_height = Some(MAX_FRAME_DIMENSION);
    limits.max_alloc = Some(MAX_FRAME_DECODE_BYTES);
    reader.limits(limits);
    reader.with_guessed_format()?.decode().map(|img| img.to_rgba8())
}

#[derive(Debug, Clone)]
pub enum ApiCommand {
    Notify {
        title: String,
        body: String,
        badge: String,
        accent: String,
        duration: f64,
    },
    PushImage {
        image: RgbaImage,
        duration: f64,
    },
    SetBrightness(u8),
    Page {
        action: String,
        index: Option<usize>,
    },
    Broadcast(String),
}

pub struct ApiServerHandle {
    stop: Arc<AtomicBool>,
    pub bound_port: u16,
    join: Option<std::thread::JoinHandle<()>>,
}

impl ApiServerHandle {
    pub fn listening_on(&self, port: u16) -> bool {
        self.bound_port == port && self.join.as_ref().is_some_and(|j| !j.is_finished())
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn json_resp(code: u16, val: Value) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_vec(&val).unwrap_or_else(|_| b"{}".to_vec());
    let header = Header::from_bytes("Content-Type", "application/json; charset=utf-8").unwrap();
    Response::from_data(body).with_status_code(code).with_header(header)
}

fn parse_query_duration(url: &str, default_val: f64) -> f64 {
    if let Some((_, qs)) = url.split_once('?') {
        for kv in qs.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                if k == "duration" {
                    if let Ok(d) = v.parse::<f64>() {
                        return d.clamp(1.0, 120.0);
                    }
                }
            }
        }
    }
    default_val
}

pub fn start_api_server<F>(
    port: u16,
    status: Arc<Mutex<BroadcastStatus>>,
    on_cmd: F,
) -> Result<ApiServerHandle, String>
where
    F: Fn(ApiCommand) + Send + Sync + 'static,
{
    let addr = format!("127.0.0.1:{port}");
    let server = Server::http(&addr).map_err(|e| format!("端口 {port} 启动失败: {e}"))?;
    let bound_port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(port);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let on_cmd = Arc::new(on_cmd);

    let join = std::thread::Builder::new()
        .name("lumasync-api".into())
        .spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(250)) else {
                    continue;
                };
                let full_url = req.url().to_string();
                let path = full_url.split('?').next().unwrap_or("/");
                let method = req.method().as_str().to_string();

                if method == "GET" && (path == "/api/status" || path == "/health") {
                    let st = status.lock().map(|g| g.clone()).unwrap_or_default();
                    let _ = req.respond(json_resp(200, json!({ "ok": true, "status": st })));
                    continue;
                }

                if method == "POST" && path == "/api/frame" {
                    let mut buf = Vec::new();
                    if req
                        .as_reader()
                        .take((MAX_FRAME_BYTES + 1) as u64)
                        .read_to_end(&mut buf)
                        .is_err()
                    {
                        let _ = req.respond(json_resp(400, json!({ "ok": false, "error": "读取图片失败" })));
                        continue;
                    }
                    if buf.len() > MAX_FRAME_BYTES {
                        let _ = req.respond(json_resp(
                            413,
                            json!({ "ok": false, "error": "图片文件不能超过 4 MiB" }),
                        ));
                        continue;
                    }
                    match decode_frame(&buf) {
                        Ok(img) => {
                            let duration = parse_query_duration(&full_url, 6.0);
                            on_cmd(ApiCommand::PushImage {
                                image: img,
                                duration,
                            });
                            let _ = req.respond(json_resp(200, json!({ "ok": true, "duration": duration })));
                        }
                        Err(e) => {
                            let _ = req.respond(json_resp(400, json!({ "ok": false, "error": format!("图片解码失败: {e}") })));
                        }
                    }
                    continue;
                }

                if method == "POST" {
                    let mut body = String::new();
                    if req
                        .as_reader()
                        .take((MAX_JSON_BYTES + 1) as u64)
                        .read_to_string(&mut body)
                        .is_err()
                    {
                        let _ = req.respond(json_resp(
                            400,
                            json!({ "ok": false, "error": "读取请求失败" }),
                        ));
                        continue;
                    }
                    if body.len() > MAX_JSON_BYTES {
                        let _ = req.respond(json_resp(
                            413,
                            json!({ "ok": false, "error": "JSON 请求不能超过 64 KiB" }),
                        ));
                        continue;
                    }
                    let v: Value = if body.trim().is_empty() {
                        json!({})
                    } else {
                        match serde_json::from_str(&body) {
                            Ok(val) => val,
                            Err(e) => {
                                let _ = req.respond(json_resp(400, json!({ "ok": false, "error": format!("JSON 无效: {e}") })));
                                continue;
                            }
                        }
                    };
                    match path {
                        "/api/notify" => {
                            let title = v.get("title").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                            if title.is_empty() {
                                let _ = req.respond(json_resp(400, json!({ "ok": false, "error": "缺少 title" })));
                                continue;
                            }
                            let body_txt = v.get("body").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                            let badge = v.get("badge").and_then(|x| x.as_str()).unwrap_or("NOTIFY").trim().to_string();
                            let accent = v.get("accent").and_then(|x| x.as_str()).unwrap_or("#38d9ff").trim().to_string();
                            let duration = v.get("duration").and_then(|x| x.as_f64()).unwrap_or(6.0).clamp(1.0, 120.0);
                            on_cmd(ApiCommand::Notify { title, body: body_txt, badge, accent, duration });
                            let _ = req.respond(json_resp(200, json!({ "ok": true, "duration": duration })));
                        }
                        "/api/brightness" => {
                            let Some(val) = v.get("value").and_then(|x| x.as_f64()) else {
                                let _ = req.respond(json_resp(400, json!({ "ok": false, "error": "需要 value (0..100)" })));
                                continue;
                            };
                            let b = val.clamp(0.0, 100.0).round() as u8;
                            on_cmd(ApiCommand::SetBrightness(b));
                            let _ = req.respond(json_resp(200, json!({ "ok": true, "value": b })));
                        }
                        "/api/page" => {
                            let action = v.get("action").and_then(|x| x.as_str()).unwrap_or("").to_lowercase();
                            let index = v.get("index").and_then(|x| x.as_u64()).map(|n| n as usize);
                            if !["next", "prev", "lock", "unlock", "toggle_lock", "select"].contains(&action.as_str()) {
                                let _ = req.respond(json_resp(400, json!({ "ok": false, "error": "无效 action" })));
                                continue;
                            }
                            on_cmd(ApiCommand::Page { action: action.clone(), index });
                            let _ = req.respond(json_resp(200, json!({ "ok": true, "action": action })));
                        }
                        "/api/broadcast" => {
                            let action = v.get("action").and_then(|x| x.as_str()).unwrap_or("").to_lowercase();
                            if !["start", "stop", "toggle"].contains(&action.as_str()) {
                                let _ = req.respond(json_resp(400, json!({ "ok": false, "error": "无效 action" })));
                                continue;
                            }
                            on_cmd(ApiCommand::Broadcast(action.clone()));
                            let _ = req.respond(json_resp(200, json!({ "ok": true, "action": action })));
                        }
                        _ => {
                            let _ = req.respond(json_resp(404, json!({ "ok": false, "error": "未知端点" })));
                        }
                    }
                    continue;
                }

                let _ = req.respond(json_resp(404, json!({ "ok": false, "error": "未知端点" })));
            }
        })
        .map_err(|e| e.to_string())?;

    Ok(ApiServerHandle {
        stop,
        bound_port,
        join: Some(join),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_port_can_be_retried_after_release() {
        let holder = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = holder.local_addr().unwrap().port();
        let start = || start_api_server(port, Arc::new(Mutex::new(BroadcastStatus::default())), |_| {});
        assert!(start().is_err());
        drop(holder);
        let api = start().unwrap();
        assert!(api.listening_on(port));
        assert!(!api.listening_on(0));
        api.stop();
    }

    #[test]
    fn api_status_and_notify() {
        let st = Arc::new(Mutex::new(BroadcastStatus {
            brightness: 77,
            ..Default::default()
        }));
        let got = Arc::new(Mutex::new(Vec::<ApiCommand>::new()));
        let got_cb = Arc::clone(&got);
        let srv = start_api_server(0, st, move |cmd| {
            got_cb.lock().unwrap().push(cmd);
        })
        .expect("start api");
        let base = format!("http://127.0.0.1:{}", srv.bound_port);
        let client = reqwest::blocking::Client::new();
        let res: Value = client.get(format!("{base}/api/status")).send().unwrap().json().unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["status"]["brightness"], 77);
        let res2: Value = client
            .post(format!("{base}/api/notify"))
            .json(&json!({"title": "你好", "body": "Rust API", "duration": 4}))
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(res2["ok"], true);
        assert_eq!(got.lock().unwrap().len(), 1);
        srv.stop();
    }

    #[test]
    fn frame_decode_rejects_excessive_dimensions() {
        let img = image::RgbaImage::new(MAX_FRAME_DIMENSION + 1, 1);
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        assert!(decode_frame(bytes.get_ref()).is_err());
    }

    #[test]
    fn api_rejects_oversized_json_without_dispatching() {
        let got = Arc::new(Mutex::new(Vec::<ApiCommand>::new()));
        let got_cb = Arc::clone(&got);
        let srv = start_api_server(0, Arc::new(Mutex::new(BroadcastStatus::default())), move |cmd| {
            got_cb.lock().unwrap().push(cmd);
        })
        .expect("start api");
        let base = format!("http://127.0.0.1:{}", srv.bound_port);
        let body = format!("{{\"action\":\"start\"}}{}", " ".repeat(MAX_JSON_BYTES));
        let response = reqwest::blocking::Client::new()
            .post(format!("{base}/api/broadcast"))
            .body(body)
            .send()
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
        assert!(got.lock().unwrap().is_empty());
        srv.stop();
    }
}
