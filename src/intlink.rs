//! AGAR2-INTLINK v1.1 binary framing (`[len u32BE][type u8][connID varint][payload]`).

use crate::wire::{read_varint, write_varint};

pub const MAX_FRAME_LEN: usize = 8 * 1024 * 1024; // 8 MB (supports full world checkpoints)
pub const INTLINK_PROTO_VERSION: u8 = 1;

pub const ROLE_GATEWAY: u8 = 1;
pub const ROLE_SIM: u8 = 2;
pub const ROLE_NODE: u8 = 3;

pub const MSG_HELLO: u8 = 0x01;
pub const MSG_HEARTBEAT: u8 = 0x02;
pub const MSG_OPEN: u8 = 0x03;
pub const MSG_DATA: u8 = 0x04;
pub const MSG_CLOSE: u8 = 0x05;
pub const MSG_SHARD_STATE: u8 = 0x06;
pub const MSG_SHARD_ACK: u8 = 0x07;
pub const MSG_CONTROL: u8 = 0x08;
pub const MSG_BOUNDARY_SYNC: u8 = 0x09;
pub const MSG_ENTITY_MIGRATE: u8 = 0x0A;
pub const MSG_SHARD_LOAD: u8 = 0x0B;
pub const MSG_SHARD_MERGE: u8 = 0x0C;

pub const CTRL_REGISTER: u8 = 1;
pub const CTRL_WELCOME: u8 = 2;
pub const CTRL_PING: u8 = 3;
pub const CTRL_ASSIGN: u8 = 4;
pub const CTRL_REVOKE: u8 = 5;
pub const CTRL_HANDOFF_PREPARE: u8 = 6;
pub const CTRL_HANDOFF_COMMIT: u8 = 7;
pub const CTRL_HANDOFF_ABORT: u8 = 8;
pub const CTRL_ROUTE_UPDATE: u8 = 9;
pub const CTRL_METRICS: u8 = 10;
pub const CTRL_WORLD_RESET: u8 = 11;
pub const CTRL_SHARD_MAP: u8 = 12;
pub const CTRL_GLOBAL_LB: u8 = 13;
pub const CTRL_CHAT_BROADCAST: u8 = 14;
pub const CTRL_SESSION_BIND: u8 = 15;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub msg_type: u8,
    pub conn_id: u64,
    pub payload: Vec<u8>,
}

pub fn encode_frame(msg_type: u8, conn_id: u64, payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut body = Vec::with_capacity(1 + 10 + payload.len());
    body.push(msg_type);
    write_varint(&mut body, conn_id);
    body.extend_from_slice(payload);
    if body.len() > MAX_FRAME_LEN {
        return Err(format!("intlink frame too large: {} > {MAX_FRAME_LEN}", body.len()));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

pub fn encode_hello(role: u8, name: &str) -> Result<Vec<u8>, String> {
    let nb = name.as_bytes();
    if nb.len() > 255 {
        return Err("intlink hello name too long".into());
    }
    let mut p = Vec::with_capacity(3 + nb.len());
    p.push(INTLINK_PROTO_VERSION);
    p.push(role);
    p.push(nb.len() as u8);
    p.extend_from_slice(nb);
    encode_frame(MSG_HELLO, 0, &p)
}

pub fn decode_hello(payload: &[u8]) -> Result<(u8, u8, String), String> {
    if payload.len() < 3 {
        return Err("intlink hello truncated".into());
    }
    let ver = payload[0];
    let role = payload[1];
    let nlen = payload[2] as usize;
    if payload.len() < 3 + nlen {
        return Err("intlink hello name truncated".into());
    }
    let name = std::str::from_utf8(&payload[3..3 + nlen])
        .map_err(|_| "intlink hello name invalid utf8".to_string())?
        .to_string();
    Ok((ver, role, name))
}

pub fn encode_open(conn_id: u64, remote_addr: &str) -> Result<Vec<u8>, String> {
    let ab = remote_addr.as_bytes();
    let len = ab.len().min(255);
    let mut p = Vec::with_capacity(1 + len);
    p.push(len as u8);
    p.extend_from_slice(&ab[..len]);
    encode_frame(MSG_OPEN, conn_id, &p)
}

pub fn encode_close(conn_id: u64, reason: u8) -> Result<Vec<u8>, String> {
    encode_frame(MSG_CLOSE, conn_id, &[reason])
}

pub fn encode_control(subtype: u8, json_body: &str) -> Result<Vec<u8>, String> {
    let jb = json_body.as_bytes();
    if jb.len() > u16::MAX as usize {
        return Err("control json too large".into());
    }
    let mut p = Vec::with_capacity(3 + jb.len());
    p.push(subtype);
    p.extend_from_slice(&(jb.len() as u16).to_be_bytes());
    p.extend_from_slice(jb);
    encode_frame(MSG_CONTROL, 0, &p)
}

pub fn encode_control_with_id(conn_id: u64, subtype: u8, json_body: &str) -> Result<Vec<u8>, String> {
    let jb = json_body.as_bytes();
    if jb.len() > u16::MAX as usize {
        return Err("control json too large".into());
    }
    let mut p = Vec::with_capacity(3 + jb.len());
    p.push(subtype);
    p.extend_from_slice(&(jb.len() as u16).to_be_bytes());
    p.extend_from_slice(jb);
    encode_frame(MSG_CONTROL, conn_id, &p)
}

pub fn decode_control(payload: &[u8]) -> Result<(u8, String), String> {
    if payload.len() < 3 {
        return Err("control payload truncated".into());
    }
    let subtype = payload[0];
    let jlen = u16::from_be_bytes([payload[1], payload[2]]) as usize;
    if payload.len() < 3 + jlen {
        return Err("control json truncated".into());
    }
    let body = std::str::from_utf8(&payload[3..3 + jlen])
        .map_err(|_| "control json invalid utf8".to_string())?
        .to_string();
    Ok((subtype, body))
}

#[derive(Default)]
pub struct FrameReader {
    buf: Vec<u8>,
    pos: usize,
}

impl FrameReader {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn next_frame(&mut self) -> Result<Option<Frame>, String> {
        let avail = self.buf.len().saturating_sub(self.pos);
        if avail < 4 {
            return Ok(None);
        }
        let s = &self.buf[self.pos..];
        let body_len = u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize;
        if body_len == 0 || body_len > MAX_FRAME_LEN {
            return Err(format!("invalid intlink frame length: {body_len}"));
        }
        if avail < 4 + body_len {
            return Ok(None);
        }
        let body = &s[4..4 + body_len];
        let msg_type = body[0];
        let (conn_id, used) = read_varint(&body[1..])?;
        let payload = body[1 + used..].to_vec();
        self.pos += 4 + body_len;
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos >= 65536 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        Ok(Some(Frame {
            msg_type,
            conn_id,
            payload,
        }))
    }
}
