//! Verified serial protocol for the Lumasync 428×140 secondary display.
//!
//! Frame format: `A5 tag 20 00 cmd lenLE16 payload crc16LE` (CRC-16/MODBUS).

use serde::Serialize;
use serialport::{SerialPort, SerialPortType};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

pub const SCREEN_WIDTH: usize = 428;
pub const SCREEN_HEIGHT: usize = 140;
pub const RGB565_BYTES: usize = SCREEN_WIDTH * SCREEN_HEIGHT * 2; // 119_840
pub const CHUNK_COUNT: usize = 20;
pub const CHUNK_BYTES: usize = RGB565_BYTES / CHUNK_COUNT; // 5_992

pub const USB_VID: u16 = 0x1A86;
pub const USB_PID: u16 = 0xFE0C;
pub const DEFAULT_BAUD: u32 = 1_000_000;
pub const DEFAULT_TAG: u8 = 0x01;

#[allow(dead_code)]
pub const CMD_CLOCK: u8 = 0x03;
pub const CMD_IMAGE_CHUNK: u8 = 0x04;
pub const CMD_HANDSHAKE: u8 = 0x0B;
pub const CMD_CLEAR: u8 = 0x0F;
pub const CMD_BRIGHTNESS: u8 = 0x10;

#[derive(Debug, Clone, Serialize)]
pub struct PortInfo {
    pub name: String,
    pub is_lumasync: bool,
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct Response {
    pub command: u8,
    pub payload: Vec<u8>,
}

/// Standard CRC-16/MODBUS (reflected poly 0xA001, init 0xFFFF).
pub fn crc16_modbus(data: &[u8]) -> u16 {
    // One byte lookup per serial payload byte. Build the standard table at compile time.
    const TABLE: [u16; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut v = i as u16;
            let mut n = 0;
            while n < 8 {
                v = if v & 1 != 0 { (v >> 1) ^ 0xA001 } else { v >> 1 };
                n += 1;
            }
            table[i] = v;
            i += 1;
        }
        table
    };
    data.iter().fold(0xFFFF, |crc, &byte| {
        (crc >> 8) ^ TABLE[((crc as u8) ^ byte) as usize]
    })
}

pub fn build_frame(command: u8, payload: &[u8], tag: u8) -> Vec<u8> {
    let mut buf = Vec::with_capacity(9 + payload.len());
    append_frame(&mut buf, command, tag, None, payload);
    buf
}

// Image chunks have a one-byte prefix. Append directly to the bulk transfer so
// each new chunk does not require a temporary payload and a second packet.
fn append_frame(buf: &mut Vec<u8>, command: u8, tag: u8, index: Option<u8>, payload: &[u8]) {
    let start = buf.len();
    buf.push(0xA5);
    buf.push(tag);
    buf.push(0x20);
    buf.push(0x00);
    buf.push(command);
    let size = payload.len() + usize::from(index.is_some());
    buf.extend_from_slice(&(size as u16).to_le_bytes());
    if let Some(i) = index { buf.push(i); }
    buf.extend_from_slice(payload);
    let crc = crc16_modbus(&buf[start..]);
    buf.extend_from_slice(&crc.to_le_bytes());
}

/// Convert packed 428×140 RGB888 bytes into big-endian RGB565 bytes.
pub fn encode_rgb_to_rgb565(rgb: &[u8]) -> Vec<u8> {
    let pixels = SCREEN_WIDTH * SCREEN_HEIGHT;
    debug_assert_eq!(rgb.len(), pixels * 3);
    let mut out = Vec::with_capacity(RGB565_BYTES);
    for chunk in rgb.chunks_exact(3) {
        let r = (chunk[0] as u16) >> 3;
        let g = (chunk[1] as u16) >> 2;
        let b = (chunk[2] as u16) >> 3;
        let v = (r << 11) | (g << 5) | b;
        out.extend_from_slice(&v.to_be_bytes());
    }
    out
}

/// Return sorted chunk indices (0..19) whose bytes changed from `prev` to `next`.
pub fn changed_chunks(prev: Option<&[u8]>, next: &[u8]) -> Vec<u8> {
    if next.len() != RGB565_BYTES {
        return Vec::new();
    }
    let Some(old) = prev else {
        return (0..CHUNK_COUNT as u8).collect();
    };
    if old.len() != RGB565_BYTES {
        return (0..CHUNK_COUNT as u8).collect();
    }
    let mut changed = Vec::new();
    for i in 0..CHUNK_COUNT {
        let start = i * CHUNK_BYTES;
        let end = start + CHUNK_BYTES;
        if old[start..end] != next[start..end] {
            changed.push(i as u8);
        }
    }
    changed
}

pub fn list_ports() -> Vec<PortInfo> {
    let mut out = Vec::new();
    if let Ok(ports) = serialport::available_ports() {
        for p in ports {
            let (is_lumasync, description) = match p.port_type {
                SerialPortType::UsbPort(info) => {
                    let matched = info.vid == USB_VID && info.pid == USB_PID;
                    let desc = info
                        .product
                        .or(info.manufacturer)
                        .unwrap_or_else(|| format!("USB {:04X}:{:04X}", info.vid, info.pid));
                    (matched, desc)
                }
                _ => (false, "串口设备".to_string()),
            };
            out.push(PortInfo {
                name: p.port_name,
                is_lumasync,
                description,
            });
        }
    }
    out.sort_by(|a, b| b.is_lumasync.cmp(&a.is_lumasync).then(a.name.cmp(&b.name)));
    out
}

pub fn detect_port(explicit: Option<&str>) -> Result<String, String> {
    if let Some(p) = explicit.map(str::trim).filter(|s| !s.is_empty() && *s != "自动") {
        return Ok(p.to_string());
    }
    let ports = list_ports();
    let matches: Vec<_> = ports.into_iter().filter(|p| p.is_lumasync).collect();
    match matches.len() {
        1 => Ok(matches[0].name.clone()),
        0 => Err("未找到 VID=1A86、PID=FE0C 的小屏串口设备；请检查连接或手动指定 COM 口。".to_string()),
        _ => Err(format!(
            "找到多个候选串口 {:?}，请手动指定 COM 口。",
            matches.iter().map(|m| &m.name).collect::<Vec<_>>()
        )),
    }
}

pub struct LumasyncScreen {
    pub port_name: String,
    tag: u8,
    port: Box<dyn SerialPort>,
    last_frame: Option<Vec<u8>>,
}

impl LumasyncScreen {
    pub fn open(explicit_port: Option<&str>) -> Result<Self, String> {
        let port_name = detect_port(explicit_port)?;
        let port = serialport::new(&port_name, DEFAULT_BAUD)
            .timeout(Duration::from_millis(50))
            .open()
            .map_err(|e| format!("打开串口 {port_name} 失败: {e}"))?;
        let _ = port.clear(serialport::ClearBuffer::Input);
        Ok(Self {
            port_name,
            tag: DEFAULT_TAG,
            port,
            last_frame: None,
        })
    }

    pub fn invalidate_cache(&mut self) {
        self.last_frame = None;
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        self.port
            .write_all(data)
            .map_err(|e| format!("串口写入失败: {e}"))?;
        self.port.flush().map_err(|e| format!("串口刷新失败: {e}"))?;
        Ok(())
    }

    fn read_packet(&mut self, timeout: Duration) -> Option<Response> {
        let deadline = Instant::now() + timeout;
        let mut buf: Vec<u8> = Vec::with_capacity(64);
        let mut tmp = [0u8; 256];
        loop {
            match self.port.read(&mut tmp) {
                Ok(n) if n > 0 => buf.extend_from_slice(&tmp[..n]),
                Ok(_) => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    continue;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    continue;
                }
                Err(_) => return None,
            }

            while !buf.is_empty() {
                let Some(start) = buf.iter().position(|&b| b == 0xA5) else {
                    buf.clear();
                    break;
                };
                if start > 0 {
                    buf.drain(..start);
                }
                if buf.len() < 5 {
                    break;
                }
                if buf[2] != 0x20 || buf[3] != 0x00 {
                    buf.remove(0);
                    continue;
                }
                if buf.len() < 7 {
                    break;
                }
                // Handle short ACK (5-byte header + CRC16)
                let short_crc = crc16_modbus(&buf[..5]).to_le_bytes();
                if buf[5..7] == short_crc {
                    let cmd = buf[4];
                    buf.drain(..7);
                    return Some(Response {
                        command: cmd,
                        payload: Vec::new(),
                    });
                }
                let length = u16::from_le_bytes([buf[5], buf[6]]) as usize;
                if length > 0x10000 {
                    buf.remove(0);
                    continue;
                }
                let total = 9 + length;
                if buf.len() < total {
                    break;
                }
                let expected = crc16_modbus(&buf[..total - 2]).to_le_bytes();
                if buf[total - 2..total] == expected {
                    let cmd = buf[4];
                    let payload = buf[7..total - 2].to_vec();
                    buf.drain(..total);
                    return Some(Response {
                        command: cmd,
                        payload,
                    });
                }
                buf.remove(0);
            }
        }
    }

    pub fn transact(&mut self, command: u8, payload: &[u8], timeout: Duration) -> Result<Response, String> {
        let _ = self.port.clear(serialport::ClearBuffer::Input);
        let frame = build_frame(command, payload, self.tag);
        self.write_all(&frame)?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            let Some(resp) = self.read_packet(rem.max(Duration::from_millis(10))) else {
                break;
            };
            if resp.command == command {
                return Ok(resp);
            }
        }
        Err(format!("设备未在 {:.1}s 内响应命令 0x{command:02X}", timeout.as_secs_f32()))
    }

    pub fn handshake(&mut self) -> Result<String, String> {
        let resp = self.transact(CMD_HANDSHAKE, &[], Duration::from_millis(1200))?;
        Ok(String::from_utf8_lossy(&resp.payload).trim().to_string())
    }

    pub fn set_brightness(&mut self, level: u8) -> Result<(), String> {
        let clamped = level.min(100);
        let resp = self.transact(CMD_BRIGHTNESS, &[clamped], Duration::from_millis(1000))?;
        if resp.payload != [0x01] {
            return Err(format!("亮度命令返回异常载荷: {:02X?}", resp.payload));
        }
        Ok(())
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.last_frame = None;
        let _ = self.port.clear(serialport::ClearBuffer::Input);
        let frame = build_frame(CMD_CLEAR, &[0x00], self.tag);
        self.write_all(&frame)?;
        std::thread::sleep(Duration::from_millis(320));
        Ok(())
    }

    pub fn push_rgb565_frame(&mut self, frame: &[u8]) -> Result<usize, String> {
        if frame.len() != RGB565_BYTES {
            return Err(format!("RGB565 帧长度必须为 {RGB565_BYTES}，当前 {}", frame.len()));
        }
        let changed = changed_chunks(self.last_frame.as_deref(), frame);
        if changed.is_empty() {
            return Ok(0);
        }
        let mut bulk = Vec::with_capacity(changed.len() * (CHUNK_BYTES + 10));
        for &idx in &changed {
            let start = idx as usize * CHUNK_BYTES;
            append_frame(&mut bulk, CMD_IMAGE_CHUNK, self.tag, Some(idx), &frame[start..start + CHUNK_BYTES]);
        }
        self.write_all(&bulk)?;
        if let Some(last) = &mut self.last_frame {
            for &idx in &changed {
                let start = idx as usize * CHUNK_BYTES;
                last[start..start + CHUNK_BYTES].copy_from_slice(&frame[start..start + CHUNK_BYTES]);
            }
        } else {
            self.last_frame = Some(frame.to_vec());
        }
        Ok(changed.len())
    }

    pub fn push_rgb888(&mut self, rgb: &[u8]) -> Result<usize, String> {
        let frame = encode_rgb_to_rgb565(rgb);
        self.push_rgb565_frame(&frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_wire_packets_match_bitwise_reference() {
        let mut actual = vec![];
        let mut reference = vec![];
        for i in 0..CHUNK_COUNT as u8 {
            let data = (0..CHUNK_BYTES).map(|j| (j as u8).wrapping_add(i)).collect::<Vec<_>>();
            append_frame(&mut actual, CMD_IMAGE_CHUNK, DEFAULT_TAG, Some(i), &data);
            let mut packet = vec![0xa5, DEFAULT_TAG, 0x20, 0, CMD_IMAGE_CHUNK];
            packet.extend_from_slice(&((CHUNK_BYTES + 1) as u16).to_le_bytes());
            packet.push(i);
            packet.extend_from_slice(&data);
            let mut crc = 0xffffu16;
            for &v in &packet {
                crc ^= v as u16;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 { (crc >> 1) ^ 0xa001 } else { crc >> 1 };
                }
            }
            packet.extend_from_slice(&crc.to_le_bytes());
            reference.extend_from_slice(&packet);
        }
        assert!(actual == reference);
    }

    #[test]
    fn handshake_frame_matches_hardware_capture() {
        let frame = build_frame(CMD_HANDSHAKE, &[], DEFAULT_TAG);
        let hex: String = frame.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a50120000b00001fde");
    }

    #[test]
    fn rgb565_and_chunk_diff() {
        let mut img_a = vec![0u8; SCREEN_WIDTH * SCREEN_HEIGHT * 3];
        for px in img_a.chunks_exact_mut(3) {
            px[2] = 255; // blue
        }
        let frame_a = encode_rgb_to_rgb565(&img_a);
        assert_eq!(frame_a.len(), RGB565_BYTES);

        let mut img_b = img_a.clone();
        for y in 70..77 {
            for x in 0..SCREEN_WIDTH {
                let i = (y * SCREEN_WIDTH + x) * 3;
                img_b[i] = 255;
                img_b[i + 2] = 255;
            }
        }
        let frame_b = encode_rgb_to_rgb565(&img_b);
        assert_eq!(changed_chunks(Some(&frame_a), &frame_b), vec![10]);
        assert!(changed_chunks(Some(&frame_a), &frame_a).is_empty());
    }
}
